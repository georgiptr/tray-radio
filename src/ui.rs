use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
    NOTIFYICONIDENTIFIER, Shell_NotifyIconGetRect, Shell_NotifyIconW, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos,
    GetMessageW, GetSystemMetrics, KillTimer, MSG, PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND,
    PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SM_CXSMICON,
    SW_SHOWNORMAL, SetTimer, TranslateMessage, WM_APP, WM_CLOSE, WM_DESTROY, WM_LBUTTONUP,
    WM_POWERBROADCAST, WM_RBUTTONUP, WM_SETTINGCHANGE, WM_TIMER, WNDCLASSW, WS_OVERLAPPED,
};
use windows::core::PCWSTR;

use crate::audio::{AudioEvent, AudioWorker};
use crate::gfx::theme;
use crate::icon::OwnedIcon;
use crate::log::AppLogger;
use crate::m3u::{Station, default_sample_m3u, parse_m3u};
use crate::menu_popup::{self, WM_MENU_CLOSED, WM_MENU_COMMAND};
use crate::paths::AppPaths;
use crate::prefetch::{Direction, PrefetchPlan};
use crate::settings_model::{SettingsControl, SettingsView};
use crate::settings_window::{self, WM_SETTINGS_COMMAND};
use crate::state::{RadioController, StateAction};
use crate::state_file::{PersistedState, StateSource, resolve_startup_state};
use crate::tray_menu::{MenuCommand, MenuModel, PxRect, TransportButton, keeps_menu_open};
use crate::version::display_title;
use crate::windows_startup::WindowsStartup;

const WM_TRAY: u32 = WM_APP + 1;
const WM_WORKER_EVENT: u32 = WM_APP + 2;

const TIMER_WATCH_CONFIG: usize = 1;
const TIMER_RECONNECT: usize = 2;
const TIMER_SMOKE: usize = 3;
const TIMER_PREFETCH_EXPIRY: usize = 4;

/// What happens to the tray menu after a command, decided while the runtime is
/// borrowed and carried out after the borrow ends (`NATIVE_LIFETIMES`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MenuOutcome {
    Close,
    KeepOpen,
    OpenSettings(SettingsView),
    Exit,
}

enum WorkerMessage {
    Audio(AudioEvent),
}

struct FileStamp {
    modified: Option<SystemTime>,
    len: u64,
}

impl FileStamp {
    fn of(path: &Path) -> Option<Self> {
        let meta = fs::metadata(path).ok()?;
        Some(Self {
            modified: meta.modified().ok(),
            len: meta.len(),
        })
    }

    fn differs(&self, other: &Self) -> bool {
        self.len != other.len || self.modified != other.modified
    }
}

struct AppRuntime {
    hwnd: HWND,
    dev_mode: bool,
    paths: AppPaths,
    logger: Arc<AppLogger>,
    startup: Option<WindowsStartup>,
    icon: OwnedIcon,
    /// The taskbar theme `icon` was drawn for.
    light_taskbar: bool,
    controller: RadioController,
    persisted: PersistedState,
    audio: AudioWorker,
    queue: Arc<Mutex<VecDeque<WorkerMessage>>>,
    pending_reconnect_gen: Option<u64>,
    last_stations_stamp: Option<FileStamp>,
    tray_added: bool,
    /// Stations kept streaming for fast switching; empty while the setting is off.
    prefetch: PrefetchPlan,
    /// The clock `prefetch` runs on.
    started: Instant,
}

thread_local! {
    static APP_STATE: RefCell<Option<AppRuntime>> = const { RefCell::new(None) };
    /// Kept apart from APP_STATE so every message can read it without a borrow.
    static TASKBAR_CREATED_MSG: Cell<u32> = const { Cell::new(0) };
}

/// The tray icon at the small-icon size, drawn for the taskbar theme.
fn create_tray_icon(dev_mode: bool, light_taskbar: bool) -> Result<OwnedIcon, String> {
    let icon_size = unsafe { GetSystemMetrics(SM_CXSMICON) }.max(16);
    OwnedIcon::create_tray_icon(icon_size, dev_mode, light_taskbar)
}

fn wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn run_tray_app(
    paths: AppPaths,
    logger: Arc<AppLogger>,
    startup: Option<WindowsStartup>,
    dev_mode: bool,
    live_audio: bool,
    smoke_seconds: Option<u64>,
) -> Result<(), String> {
    ensure_stations_file(&paths.stations_file, &logger);
    let stations = load_stations(&paths.stations_file, &logger);
    let persisted = load_persisted_state(&paths, &logger);
    let controller = RadioController::new(stations, persisted.last_station_url.clone());

    let hinstance =
        unsafe { GetModuleHandleW(None) }.map_err(|e| format!("GetModuleHandleW failed: {e}"))?;
    let class_name = wide_null(if dev_mode {
        "TrayRadioHiddenWindowDev"
    } else {
        "TrayRadioHiddenWindow"
    });
    let title_w = wide_null(&display_title(dev_mode));

    let wc = WNDCLASSW {
        lpfnWndProc: Some(wnd_proc),
        hInstance: hinstance.into(),
        lpszClassName: PCWSTR(class_name.as_ptr()),
        ..Default::default()
    };
    unsafe {
        RegisterClassW(&wc);
    }

    // Hidden top-level window for tray messages, timers, and WM_POWERBROADCAST.
    let hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(class_name.as_ptr()),
            PCWSTR(title_w.as_ptr()),
            WS_OVERLAPPED,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            0,
            0,
            None,
            None,
            Some(hinstance.into()),
            None,
        )
    }
    .map_err(|e| format!("CreateWindowExW failed: {e}"))?;

    let light_taskbar = theme::taskbar_uses_light_theme();
    let icon = create_tray_icon(dev_mode, light_taskbar)?;

    let queue = Arc::new(Mutex::new(VecDeque::<WorkerMessage>::new()));
    let hwnd_bits = hwnd.0 as isize;

    let audio_q = Arc::clone(&queue);
    let audio = AudioWorker::spawn(!live_audio, move |event| {
        if let Ok(mut q) = audio_q.lock() {
            q.push_back(WorkerMessage::Audio(event));
        }
        unsafe {
            let _ = PostMessageW(
                Some(HWND(hwnd_bits as *mut _)),
                WM_WORKER_EVENT,
                WPARAM(0),
                LPARAM(0),
            );
        }
    });

    let taskbar_msg_name = wide_null("TaskbarCreated");
    let taskbar_created_msg = unsafe { RegisterWindowMessageW(PCWSTR(taskbar_msg_name.as_ptr())) };
    TASKBAR_CREATED_MSG.set(taskbar_created_msg);
    let last_stations_stamp = FileStamp::of(&paths.stations_file);

    let mut runtime = AppRuntime {
        hwnd,
        dev_mode,
        paths,
        logger: Arc::clone(&logger),
        startup,
        icon,
        light_taskbar,
        controller,
        persisted,
        audio,
        queue,
        pending_reconnect_gen: None,
        last_stations_stamp,
        tray_added: false,
        prefetch: PrefetchPlan::new(),
        started: Instant::now(),
    };
    runtime.add_tray_icon()?;

    unsafe {
        SetTimer(Some(hwnd), TIMER_WATCH_CONFIG, 1500, None);
        if let Some(secs) = smoke_seconds {
            let ms = (secs.saturating_mul(1000)).min(u32::MAX as u64) as u32;
            SetTimer(Some(hwnd), TIMER_SMOKE, ms, None);
        }
    }

    logger.info(&format!(
        "Started {} (dev={}, live_audio={}, stations={})",
        display_title(dev_mode),
        dev_mode,
        live_audio,
        runtime.controller.stations().len()
    ));

    APP_STATE.with(|cell| {
        *cell.borrow_mut() = Some(runtime);
    });

    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    APP_STATE.with(|cell| {
        if let Some(mut rt) = cell.borrow_mut().take() {
            rt.remove_tray_icon();
            rt.audio.stop();
        }
    });
    logger.info("Exited cleanly");
    Ok(())
}

impl AppRuntime {
    fn notify_icon_data(&self) -> NOTIFYICONDATAW {
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: WM_TRAY,
            hIcon: self.icon.raw(),
            ..Default::default()
        };
        let tip = self.controller.tooltip_text(self.dev_mode);
        let tip_u16: Vec<u16> = tip.encode_utf16().collect();
        let copy_len = tip_u16.len().min(nid.szTip.len() - 1);
        nid.szTip[..copy_len].copy_from_slice(&tip_u16[..copy_len]);
        nid.szTip[copy_len] = 0;
        nid
    }

    fn add_tray_icon(&mut self) -> Result<(), String> {
        let nid = self.notify_icon_data();
        let ok = unsafe { Shell_NotifyIconW(NIM_ADD, &nid) }.as_bool();
        if !ok {
            return Err("Shell_NotifyIconW(NIM_ADD) failed".to_string());
        }
        self.tray_added = true;
        Ok(())
    }

    fn update_tray_tooltip(&self) {
        if !self.tray_added {
            return;
        }
        let nid = self.notify_icon_data();
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    /// Redraws the tray icon when the taskbar switched between light and dark.
    fn follow_taskbar_theme(&mut self) {
        let light_taskbar = theme::taskbar_uses_light_theme();
        if light_taskbar == self.light_taskbar {
            return;
        }
        match create_tray_icon(self.dev_mode, light_taskbar) {
            Ok(icon) => {
                self.icon = icon;
                self.light_taskbar = light_taskbar;
                self.update_tray_tooltip();
            }
            Err(e) => self
                .logger
                .warn(&format!("Failed to redraw the tray icon: {e}")),
        }
    }

    fn remove_tray_icon(&mut self) {
        if !self.tray_added {
            return;
        }
        let nid = self.notify_icon_data();
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
        }
        self.tray_added = false;
    }

    fn apply_actions(&mut self, actions: Vec<StateAction>) {
        for action in actions {
            match action {
                StateAction::StartStream {
                    station,
                    generation,
                } => {
                    self.logger.info(&format!(
                        "Connecting to '{}' ({})",
                        station.name, station.url
                    ));
                    self.audio
                        .play(generation, station.url, self.prefetch.urls().to_vec());
                }
                StateAction::StopStream => {
                    self.audio.stop();
                }
                StateAction::ScheduleReconnect {
                    delay_secs,
                    generation,
                } => {
                    self.pending_reconnect_gen = Some(generation);
                    let ms = (delay_secs.saturating_mul(1000)).min(u32::MAX as u64) as u32;
                    unsafe {
                        SetTimer(Some(self.hwnd), TIMER_RECONNECT, ms, None);
                    }
                    self.logger
                        .warn(&format!("Scheduled reconnect in {delay_secs}s"));
                }
                StateAction::CancelReconnect => {
                    self.pending_reconnect_gen = None;
                    unsafe {
                        let _ = KillTimer(Some(self.hwnd), TIMER_RECONNECT);
                    }
                }
                StateAction::PersistSelectedUrl(url) => {
                    self.persisted.last_station_url = url;
                    self.save_state();
                }
            }
        }
        self.update_tray_tooltip();
    }

    fn now_ms(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// Sends the prefetch set to the audio worker and re-arms the expiry timer.
    fn sync_prefetch(&mut self) {
        self.audio.prefetch(self.prefetch.urls().to_vec());
        self.arm_prefetch_timer();
    }

    fn arm_prefetch_timer(&self) {
        // SAFETY: timers on the tray window, which this runtime owns.
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_PREFETCH_EXPIRY);
            if let Some(deadline) = self.prefetch.deadline() {
                let ms = deadline
                    .saturating_sub(self.now_ms())
                    .clamp(1, u32::MAX as u64);
                SetTimer(Some(self.hwnd), TIMER_PREFETCH_EXPIRY, ms as u32, None);
            }
        }
    }

    /// Drops every prefetched stream (setting off, sleep, station list reloaded).
    fn clear_prefetch(&mut self) {
        if !self.prefetch.urls().is_empty() {
            self.logger
                .info("Fast switching: dropped prefetched stations");
        }
        self.prefetch.clear();
        self.sync_prefetch();
    }

    fn on_prefetch_timer(&mut self) {
        if self.prefetch.on_tick(self.now_ms()) {
            self.logger
                .info("Fast switching: prefetched stations unused, dropped");
            self.sync_prefetch();
        } else {
            self.arm_prefetch_timer();
        }
    }

    fn on_menu_opened(&mut self) {
        if !self.persisted.fast_switching {
            return;
        }
        let stations = self.controller.stations();
        let selected = self.selected_index();
        self.prefetch
            .on_menu_open(stations, selected, self.controller.is_active());
        self.sync_prefetch();
    }

    fn on_menu_closed(&mut self) {
        if self.persisted.fast_switching {
            self.prefetch.on_menu_close(self.now_ms());
            self.arm_prefetch_timer();
        }
    }

    fn selected_index(&self) -> Option<usize> {
        let selected = self.controller.selected_url()?;
        self.controller
            .stations()
            .iter()
            .position(|s| s.url == selected)
    }

    fn reload_stations_from_disk(&mut self) {
        self.clear_prefetch();
        self.last_stations_stamp = FileStamp::of(&self.paths.stations_file);
        let stations = load_stations(&self.paths.stations_file, &self.logger);
        let count = stations.len();
        let actions = self.controller.reload_stations(stations);
        self.apply_actions(actions);
        self.logger
            .info(&format!("Reloaded stations.m3u ({count} stations)"));
    }

    fn check_stations_changed(&mut self) {
        let current = FileStamp::of(&self.paths.stations_file);
        let changed = match (&self.last_stations_stamp, &current) {
            (Some(old), Some(new)) => old.differs(new),
            (None, Some(_)) => true,
            _ => false,
        };
        if changed {
            self.reload_stations_from_disk();
        }
    }

    fn drain_worker_messages(&mut self) {
        let messages: Vec<WorkerMessage> = match self.queue.lock() {
            Ok(mut q) => q.drain(..).collect(),
            Err(_) => return,
        };
        for msg in messages {
            match msg {
                WorkerMessage::Audio(AudioEvent::Playing { generation }) => {
                    if self.controller.on_stream_playing(generation) {
                        if let Some(st) = self.controller.active_station() {
                            self.logger.info(&format!("Playing '{}'", st.name));
                        }
                        self.update_tray_tooltip();
                    }
                }
                WorkerMessage::Audio(AudioEvent::Error { generation, reason }) => {
                    self.logger.warn(&format!("Stream error: {reason}"));
                    let actions = self.controller.on_stream_error(generation, reason);
                    self.apply_actions(actions);
                }
                WorkerMessage::Audio(AudioEvent::IcyTitle { generation, title }) => {
                    if self.controller.on_icy_title(generation, title) {
                        self.update_tray_tooltip();
                    }
                }
                WorkerMessage::Audio(AudioEvent::PrefetchFailed {
                    url,
                    reason,
                    retrying,
                }) => {
                    let then = if retrying { "retrying once" } else { "gave up" };
                    self.logger
                        .warn(&format!("Prefetch of {url} failed ({reason}); {then}"));
                }
            }
        }
    }

    fn save_state(&self) {
        if let Err(e) = fs::write(&self.paths.state_file, self.persisted.to_json()) {
            self.logger
                .warn(&format!("Failed to write state.json: {e}"));
        }
    }

    fn settings_view(&self) -> SettingsView {
        let start_with_windows = self.startup.as_ref().map(|s| match s.is_enabled() {
            Ok(enabled) => enabled,
            Err(e) => {
                self.logger.warn(&format!("Startup state read failed: {e}"));
                false
            }
        });
        SettingsView {
            start_with_windows,
            close_menu_on_station: self.persisted.close_menu_on_station,
            fast_switching: self.persisted.fast_switching,
            theme: self.persisted.theme,
        }
    }

    fn menu_model(&self) -> MenuModel {
        let stations = self.controller.stations();
        let selected_url = self.controller.selected_url();
        MenuModel {
            now_playing: self.controller.now_playing().map(str::to_string),
            stations: stations.iter().map(|s| s.name.clone()).collect(),
            selected: stations
                .iter()
                .position(|s| Some(s.url.as_str()) == selected_url),
            playing: self.controller.is_active(),
            theme: self.persisted.theme,
        }
    }

    fn handle_menu_command(&mut self, command: MenuCommand) -> MenuOutcome {
        let old_index = self.selected_index();
        let left = self
            .controller
            .is_active()
            .then(|| self.controller.active_station().map(|s| s.url.clone()))
            .flatten();
        let (actions, direction) = match command {
            MenuCommand::Station(index) => (
                self.controller.play_index(index),
                Direction::of_click(old_index, index),
            ),
            MenuCommand::Transport(TransportButton::Previous) => {
                (self.controller.play_previous(), Direction::Backward)
            }
            MenuCommand::Transport(TransportButton::PlayStop) => {
                (self.controller.toggle_play_stop(), Direction::Forward)
            }
            MenuCommand::Transport(TransportButton::Next) => {
                (self.controller.play_next(), Direction::Forward)
            }
            MenuCommand::Settings => return MenuOutcome::OpenSettings(self.settings_view()),
            MenuCommand::Exit => return MenuOutcome::Exit,
        };
        let starts = actions
            .iter()
            .any(|a| matches!(a, StateAction::StartStream { .. }));
        if self.persisted.fast_switching
            && starts
            && let Some(center) = self.selected_index()
        {
            let now = self.now_ms();
            self.prefetch.on_switch(
                self.controller.stations(),
                center,
                direction,
                left.as_deref(),
                now,
            );
        }
        // StartStream hands the prefetch set to the worker with the switch itself.
        self.apply_actions(actions);
        if starts {
            self.arm_prefetch_timer();
        }
        if keeps_menu_open(command, self.persisted.close_menu_on_station) {
            MenuOutcome::KeepOpen
        } else {
            MenuOutcome::Close
        }
    }

    fn handle_settings_command(&mut self, control: SettingsControl) -> SettingsView {
        match control {
            SettingsControl::OpenStations => {
                ensure_stations_file(&self.paths.stations_file, &self.logger);
                open_with_shell(&self.paths.stations_file);
            }
            SettingsControl::ReloadStations => self.reload_stations_from_disk(),
            SettingsControl::CloseMenuOnStation => {
                self.persisted.close_menu_on_station = !self.persisted.close_menu_on_station;
                self.logger.info(&format!(
                    "Close menu after choosing a station: {}",
                    self.persisted.close_menu_on_station
                ));
                self.save_state();
            }
            SettingsControl::FastSwitching => {
                self.persisted.fast_switching = !self.persisted.fast_switching;
                self.logger.info(&format!(
                    "Fast station switching: {}",
                    self.persisted.fast_switching
                ));
                self.save_state();
                if !self.persisted.fast_switching {
                    self.clear_prefetch();
                }
            }
            SettingsControl::Theme(theme) => {
                if self.persisted.theme != theme {
                    self.persisted.theme = theme;
                    self.logger.info(&format!("Theme: {}", theme.as_str()));
                    self.save_state();
                }
            }
            SettingsControl::StartWithWindows => self.toggle_start_with_windows(),
            SettingsControl::OpenLog => {
                self.logger.info("Opening log file");
                open_with_shell(self.logger.path());
            }
        }
        self.settings_view()
    }

    fn toggle_start_with_windows(&self) {
        let Some(startup) = &self.startup else {
            return;
        };
        match startup.is_enabled() {
            Ok(true) => match startup.disable() {
                Ok(_) => self.logger.info(&format!(
                    "Start with Windows disabled ({})",
                    startup.command()
                )),
                Err(e) => self
                    .logger
                    .error(&format!("Failed to disable Start with Windows: {e}")),
            },
            Ok(false) => match startup.enable() {
                Ok(replaced) => {
                    if let Some(prev) = replaced {
                        self.logger.info(&format!(
                            "Replaced previous Start with Windows command: {prev}"
                        ));
                    }
                    self.logger.info(&format!(
                        "Start with Windows enabled ({})",
                        startup.command()
                    ));
                }
                Err(e) => self
                    .logger
                    .error(&format!("Failed to enable Start with Windows: {e}")),
            },
            Err(e) => self
                .logger
                .error(&format!("Failed to read Start with Windows state: {e}")),
        }
    }
}

/// Opens the tray menu at the pointer, or closes it when it is already open.
fn toggle_tray_menu(hwnd: HWND) {
    if menu_popup::is_open() {
        menu_popup::close();
        return;
    }
    if menu_popup::take_recent_dismissal() {
        // This click on the tray icon is what just closed the menu.
        return;
    }
    let Some((model, dev_mode)) = APP_STATE.with(|cell| {
        cell.borrow()
            .as_ref()
            .map(|rt| (rt.menu_model(), rt.dev_mode))
    }) else {
        return;
    };
    let anchor = tray_icon_rect(hwnd).unwrap_or_else(|| {
        let mut pointer = POINT::default();
        // SAFETY: `pointer` is a valid out-parameter.
        unsafe {
            let _ = GetCursorPos(&mut pointer);
        }
        PxRect::at(pointer.x, pointer.y)
    });
    match menu_popup::open(hwnd, model, dev_mode, anchor) {
        Ok(()) => APP_STATE.with(|cell| {
            if let Some(rt) = cell.borrow_mut().as_mut() {
                rt.on_menu_opened();
            }
        }),
        Err(e) => log_error(&format!("Could not open the tray menu: {e}")),
    }
}

/// The tray icon's rectangle on screen, so the menu opens at the same place
/// wherever on the icon the click landed.
fn tray_icon_rect(hwnd: HWND) -> Option<PxRect> {
    let id = NOTIFYICONIDENTIFIER {
        cbSize: std::mem::size_of::<NOTIFYICONIDENTIFIER>() as u32,
        hWnd: hwnd,
        uID: 1,
        ..Default::default()
    };
    // SAFETY: `id` names the icon this window added; the result is a plain RECT.
    let r = unsafe { Shell_NotifyIconGetRect(&id) }.ok()?;
    (r.right > r.left && r.bottom > r.top).then_some(PxRect {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    })
}

/// Pushes the current state to the open menu, so it updates in place.
fn refresh_tray_menu() {
    if !menu_popup::is_open() {
        return;
    }
    let model = APP_STATE.with(|cell| cell.borrow().as_ref().map(AppRuntime::menu_model));
    if let Some(model) = model {
        menu_popup::update(model);
    }
}

fn log_error(message: &str) {
    APP_STATE.with(|cell| {
        if let Some(rt) = cell.borrow().as_ref() {
            rt.logger.error(message);
        }
    });
}

/// Applies a command chosen in the tray menu.
fn run_menu_command(hwnd: HWND, command: MenuCommand) {
    let outcome = APP_STATE.with(|cell| {
        cell.borrow_mut()
            .as_mut()
            .map_or(MenuOutcome::Close, |rt| rt.handle_menu_command(command))
    });
    match outcome {
        MenuOutcome::KeepOpen => refresh_tray_menu(),
        MenuOutcome::Close => menu_popup::close(),
        MenuOutcome::OpenSettings(view) => {
            menu_popup::close();
            let dev_mode =
                APP_STATE.with(|cell| cell.borrow().as_ref().is_some_and(|rt| rt.dev_mode));
            if let Err(e) = settings_window::open(hwnd, view, dev_mode) {
                log_error(&format!("Could not open Settings: {e}"));
            }
        }
        MenuOutcome::Exit => {
            menu_popup::close();
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
    }
}

extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let taskbar_msg = TASKBAR_CREATED_MSG.get();
    if taskbar_msg != 0 && msg == taskbar_msg {
        APP_STATE.with(|cell| {
            if let Some(rt) = cell.borrow_mut().as_mut() {
                rt.follow_taskbar_theme();
                let _ = rt.add_tray_icon();
            }
        });
        return LRESULT(0);
    }

    match msg {
        WM_TRAY => {
            let mouse_msg = (lparam.0 as u32) & 0xFFFF;
            if mouse_msg == WM_LBUTTONUP || mouse_msg == WM_RBUTTONUP {
                toggle_tray_menu(hwnd);
            }
            LRESULT(0)
        }
        WM_MENU_COMMAND => {
            if let Some(command) = MenuCommand::from_code(wparam.0) {
                run_menu_command(hwnd, command);
            }
            LRESULT(0)
        }
        WM_MENU_CLOSED => {
            APP_STATE.with(|cell| {
                if let Some(rt) = cell.borrow_mut().as_mut() {
                    rt.on_menu_closed();
                }
            });
            LRESULT(0)
        }
        WM_SETTINGS_COMMAND => {
            if let Some(control) = SettingsControl::from_code(wparam.0) {
                let view = APP_STATE.with(|cell| {
                    cell.borrow_mut()
                        .as_mut()
                        .map(|rt| rt.handle_settings_command(control))
                });
                if let Some(view) = view {
                    settings_window::update(view);
                }
                refresh_tray_menu();
            }
            LRESULT(0)
        }
        WM_WORKER_EVENT => {
            APP_STATE.with(|cell| {
                if let Some(rt) = cell.borrow_mut().as_mut() {
                    rt.drain_worker_messages();
                }
            });
            refresh_tray_menu();
            LRESULT(0)
        }
        WM_TIMER => {
            match wparam.0 {
                TIMER_WATCH_CONFIG => {
                    APP_STATE.with(|cell| {
                        if let Some(rt) = cell.borrow_mut().as_mut() {
                            rt.check_stations_changed();
                        }
                    });
                }
                TIMER_RECONNECT => {
                    unsafe {
                        let _ = KillTimer(Some(hwnd), TIMER_RECONNECT);
                    }
                    APP_STATE.with(|cell| {
                        if let Some(rt) = cell.borrow_mut().as_mut()
                            && let Some(gen_id) = rt.pending_reconnect_gen.take()
                        {
                            let actions = rt.controller.on_reconnect_timer(gen_id);
                            rt.apply_actions(actions);
                        }
                    });
                }
                TIMER_PREFETCH_EXPIRY => {
                    APP_STATE.with(|cell| {
                        if let Some(rt) = cell.borrow_mut().as_mut() {
                            rt.on_prefetch_timer();
                        }
                    });
                }
                TIMER_SMOKE => unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_SMOKE);
                    let _ = DestroyWindow(hwnd);
                },
                _ => {}
            }
            refresh_tray_menu();
            LRESULT(0)
        }
        WM_POWERBROADCAST => {
            let event = wparam.0 as u32;
            if event == PBT_APMRESUMEAUTOMATIC || event == PBT_APMRESUMESUSPEND {
                APP_STATE.with(|cell| {
                    if let Some(rt) = cell.borrow_mut().as_mut() {
                        rt.clear_prefetch();
                        let actions = rt.controller.on_system_resume();
                        rt.apply_actions(actions);
                    }
                });
                refresh_tray_menu();
            }
            LRESULT(1)
        }
        WM_SETTINGCHANGE => {
            // Sent with "ImmersiveColorSet" when the Windows light/dark mode changes.
            APP_STATE.with(|cell| {
                if let Some(rt) = cell.borrow_mut().as_mut() {
                    rt.follow_taskbar_theme();
                }
            });
            LRESULT(0)
        }
        WM_CLOSE => {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            menu_popup::close();
            settings_window::close();
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_WATCH_CONFIG);
                let _ = KillTimer(Some(hwnd), TIMER_RECONNECT);
                let _ = KillTimer(Some(hwnd), TIMER_SMOKE);
                let _ = KillTimer(Some(hwnd), TIMER_PREFETCH_EXPIRY);
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn ensure_stations_file(path: &Path, logger: &AppLogger) {
    if path.exists() {
        return;
    }
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Err(e) = fs::write(path, default_sample_m3u()) {
        logger.warn(&format!("Failed to create default stations.m3u: {e}"));
    }
}

fn load_stations(path: &Path, logger: &AppLogger) -> Vec<Station> {
    match fs::read_to_string(path) {
        Ok(text) => parse_m3u(&text),
        Err(e) => {
            logger.warn(&format!("Failed to read {}: {e}", path.display()));
            Vec::new()
        }
    }
}

/// Reads `state.json`, migrating the old `state.txt` once (it is removed after the
/// JSON file is written). Problems are logged and fall back to defaults.
fn load_persisted_state(paths: &AppPaths, logger: &AppLogger) -> PersistedState {
    let read = |path: &Path| match fs::read_to_string(path) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            logger.warn(&format!("Failed to read {}: {e}", path.display()));
            None
        }
    };
    let json = read(&paths.state_file);
    let legacy = if json.is_none() {
        read(&paths.legacy_state_file)
    } else {
        None
    };
    let (state, source) = resolve_startup_state(json.as_deref(), legacy.as_deref());
    match source {
        StateSource::Json | StateSource::Fresh => {}
        StateSource::Invalid(e) => logger.warn(&format!("Ignoring invalid state.json: {e}")),
        StateSource::MigratedLegacy => match fs::write(&paths.state_file, state.to_json()) {
            Ok(()) => {
                if let Err(e) = fs::remove_file(&paths.legacy_state_file) {
                    logger.warn(&format!("Migrated state.txt but could not remove it: {e}"));
                }
                logger.info("Migrated state.txt to state.json");
            }
            Err(e) => logger.warn(&format!("Failed to write state.json: {e}")),
        },
    }
    state
}

fn open_with_shell(path: &Path) {
    let verb = wide_null("open");
    let target = wide_null(&path.to_string_lossy());
    unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(target.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

#[cfg(test)]
pub mod testing {
    use crate::settings_model::ThemeChoice;
    use std::sync::OnceLock;
    use windows::Win32::System::StationsAndDesktops::{
        CreateDesktopW, DESKTOP_ACCESS_FLAGS, GetThreadDesktop, HDESK, SetThreadDesktop,
    };
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::core::PCWSTR;

    use super::*;

    struct TestDesktop(isize);
    static HIDDEN_DESKTOP: OnceLock<TestDesktop> = OnceLock::new();

    /// Moves the calling test thread onto a private hidden desktop (`QUIET_UI_TESTS`).
    /// Must be called before the thread creates any Win32 windows or menus.
    pub fn hidden_desktop() {
        let hdesk_bits = HIDDEN_DESKTOP
            .get_or_init(|| {
                let name = wide_null(&format!("TrayRadioTestDesktop_{}", std::process::id()));
                let access = DESKTOP_ACCESS_FLAGS(0x000F_01FF); // GENERIC_ALL / DESKTOP_ALL_ACCESS
                let hdesk = unsafe {
                    CreateDesktopW(
                        PCWSTR(name.as_ptr()),
                        PCWSTR::null(),
                        None,
                        Default::default(),
                        access.0,
                        None,
                    )
                }
                .expect("CreateDesktopW failed for private test desktop");
                TestDesktop(hdesk.0 as isize)
            })
            .0;

        let target = HDESK(hdesk_bits as *mut _);
        let current =
            unsafe { GetThreadDesktop(GetCurrentThreadId()) }.expect("GetThreadDesktop failed");
        if current != target {
            unsafe { SetThreadDesktop(target) }
                .expect("SetThreadDesktop failed (thread must not already own windows)");
        }
    }

    /// A message-only window that receives posted test messages on this thread.
    pub fn message_window() -> HWND {
        use windows::Win32::UI::WindowsAndMessaging::{
            HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
        };
        // SAFETY: plain creation of a STATIC control as a message-only window.
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                windows::core::w!("STATIC"),
                PCWSTR::null(),
                WINDOW_STYLE::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
        }
        .expect("message-only test window")
    }

    fn test_runtime(dir_name: &str, stations: Vec<Station>) -> (AppRuntime, std::path::PathBuf) {
        let temp_dir =
            std::env::temp_dir().join(format!("tray-radio-{dir_name}-{}", std::process::id()));
        let _ = fs::create_dir_all(&temp_dir);
        let exe = temp_dir.join("tray-radio.exe");
        let paths = AppPaths::from_exe_path(&exe, true).unwrap();
        let _ = fs::create_dir_all(&paths.data_dir);
        let logger = Arc::new(AppLogger::new(paths.log_file.clone()));
        let icon = OwnedIcon::create_tray_icon(16, true, false).unwrap();
        let controller = RadioController::new(stations, None);
        let rt = AppRuntime {
            hwnd: HWND::default(),
            dev_mode: true,
            paths,
            logger,
            startup: None,
            icon,
            light_taskbar: false,
            controller,
            persisted: PersistedState::default(),
            audio: AudioWorker::spawn(true, |_| {}),
            queue: Arc::new(Mutex::new(VecDeque::new())),
            pending_reconnect_gen: None,
            last_stations_stamp: None,
            tray_added: false,
            prefetch: PrefetchPlan::new(),
            started: Instant::now(),
        };
        (rt, temp_dir)
    }

    fn two_stations() -> Vec<Station> {
        vec![
            Station {
                name: "Jazz & Blues".into(),
                url: "https://example.com/jazz".into(),
            },
            Station {
                name: "Rock".into(),
                url: "http://example.com/rock".into(),
            },
        ]
    }

    #[test]
    fn menu_model_lists_stations_selection_and_playback() {
        let (mut rt, temp_dir) = test_runtime("menu", two_stations());
        let model = rt.menu_model();
        assert_eq!(
            model.stations,
            vec!["Jazz & Blues", "Rock"],
            "names are shown as-is"
        );
        assert_eq!(model.selected, Some(0), "the first station is preselected");
        assert!(!model.playing);
        assert_eq!(model.now_playing, None);

        rt.handle_menu_command(MenuCommand::Station(1));
        let model = rt.menu_model();
        assert_eq!(model.selected, Some(1));
        assert!(
            model.playing,
            "connecting counts as playing for the Stop button"
        );

        let (empty, empty_dir) = test_runtime("menu-empty", Vec::new());
        assert!(!empty.menu_model().transport_enabled());
        let _ = fs::remove_dir_all(&temp_dir);
        let _ = fs::remove_dir_all(&empty_dir);
    }

    #[test]
    fn menu_commands_play_and_keep_the_menu_open_only_when_close_setting_is_off() {
        let (mut rt, temp_dir) = test_runtime("commands", two_stations());

        assert_eq!(
            rt.handle_menu_command(MenuCommand::Station(1)),
            MenuOutcome::Close
        );
        assert_eq!(
            rt.controller.selected_url(),
            Some("http://example.com/rock")
        );

        // Turning the setting off from Settings persists it and keeps the menu open.
        let view = rt.handle_settings_command(SettingsControl::CloseMenuOnStation);
        assert!(!view.close_menu_on_station);
        assert_eq!(view.start_with_windows, None, "development has no startup");
        let view = rt.handle_settings_command(SettingsControl::Theme(ThemeChoice::Dark));
        assert_eq!(view.theme, ThemeChoice::Dark);
        assert_eq!(rt.menu_model().theme, ThemeChoice::Dark, "the menu follows");
        let saved = fs::read_to_string(&rt.paths.state_file).unwrap();
        let saved = PersistedState::from_json(&saved).unwrap();
        assert!(!saved.close_menu_on_station);
        assert_eq!(saved.theme, ThemeChoice::Dark);
        assert_eq!(
            saved.last_station_url.as_deref(),
            Some("http://example.com/rock")
        );

        assert_eq!(
            rt.handle_menu_command(MenuCommand::Transport(TransportButton::Next)),
            MenuOutcome::KeepOpen
        );
        assert_eq!(
            rt.controller.selected_url(),
            Some("https://example.com/jazz")
        );
        assert_eq!(
            rt.handle_menu_command(MenuCommand::Transport(TransportButton::Previous)),
            MenuOutcome::KeepOpen
        );
        assert_eq!(
            rt.controller.selected_url(),
            Some("http://example.com/rock")
        );
        assert!(rt.controller.is_active());
        assert_eq!(
            rt.handle_menu_command(MenuCommand::Transport(TransportButton::PlayStop)),
            MenuOutcome::KeepOpen
        );
        assert!(!rt.controller.is_active());

        assert!(matches!(
            rt.handle_menu_command(MenuCommand::Settings),
            MenuOutcome::OpenSettings(_)
        ));
        assert_eq!(rt.handle_menu_command(MenuCommand::Exit), MenuOutcome::Exit);

        // Startup toggling is unavailable in development and changes nothing.
        let view = rt.handle_settings_command(SettingsControl::StartWithWindows);
        assert_eq!(view.start_with_windows, None);
        let _ = fs::remove_dir_all(&temp_dir);
    }

    fn stations(n: usize) -> Vec<Station> {
        (0..n)
            .map(|i| Station {
                name: format!("S{i}"),
                url: format!("http://example.com/{i}"),
            })
            .collect()
    }

    fn prefetched(rt: &AppRuntime) -> Vec<String> {
        rt.prefetch
            .urls()
            .iter()
            .map(|u| u.trim_start_matches("http://example.com/").to_string())
            .collect()
    }

    #[test]
    fn fast_switching_prefetches_around_switches_and_menu_and_drops_them() {
        let (mut rt, temp_dir) = test_runtime("fast", stations(10));

        // Off by default: switching prefetches nothing.
        rt.on_menu_opened();
        rt.handle_menu_command(MenuCommand::Station(4));
        assert!(rt.prefetch.urls().is_empty());

        let view = rt.handle_settings_command(SettingsControl::FastSwitching);
        assert!(view.fast_switching);
        let saved = fs::read_to_string(&rt.paths.state_file).unwrap();
        assert!(PersistedState::from_json(&saved).unwrap().fast_switching);

        // Clicking a station lower in the list: 3 below, 2 above, and the one left.
        rt.handle_menu_command(MenuCommand::Station(8));
        assert_eq!(prefetched(&rt), vec!["9", "0", "1", "7", "6", "4"]);
        assert!(rt.prefetch.deadline().is_some());

        // Previous moves up; choosing the live station again changes nothing.
        rt.handle_menu_command(MenuCommand::Transport(TransportButton::Previous));
        assert_eq!(prefetched(&rt), vec!["6", "5", "4", "8", "9"]);
        rt.handle_menu_command(MenuCommand::Station(7));
        assert_eq!(prefetched(&rt), vec!["6", "5", "4", "8", "9"]);

        // The menu holds the set; closing it starts the clock; expiry drops it.
        rt.on_menu_opened();
        assert_eq!(rt.prefetch.deadline(), None);
        rt.on_menu_closed();
        let deadline = rt.prefetch.deadline().expect("clock started on close");
        rt.on_prefetch_timer();
        assert!(!rt.prefetch.urls().is_empty(), "not yet due");
        rt.started -= std::time::Duration::from_millis(deadline + 1);
        rt.on_prefetch_timer();
        assert!(rt.prefetch.urls().is_empty());

        // Stopped: opening the menu also prefetches the selected station.
        rt.handle_menu_command(MenuCommand::Transport(TransportButton::PlayStop));
        assert!(!rt.controller.is_active());
        rt.on_menu_opened();
        assert_eq!(prefetched(&rt), vec!["7", "8", "6", "9", "5"]);

        // Play from Stopped counts as a forward switch.
        rt.handle_menu_command(MenuCommand::Transport(TransportButton::PlayStop));
        assert_eq!(prefetched(&rt), vec!["8", "9", "0", "6", "5"]);

        // Turning the setting off drops the set and stops prefetching.
        let view = rt.handle_settings_command(SettingsControl::FastSwitching);
        assert!(!view.fast_switching);
        assert!(rt.prefetch.urls().is_empty());
        rt.on_menu_opened();
        rt.on_menu_closed();
        assert!(rt.prefetch.urls().is_empty());

        // A reload of stations.m3u drops the set as well.
        rt.handle_settings_command(SettingsControl::FastSwitching);
        rt.handle_menu_command(MenuCommand::Transport(TransportButton::Next));
        assert!(!rt.prefetch.urls().is_empty());
        rt.reload_stations_from_disk();
        assert!(rt.prefetch.urls().is_empty());
        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn state_txt_is_migrated_to_json_once_and_invalid_json_falls_back() {
        let (rt, temp_dir) = test_runtime("migrate", Vec::new());
        let paths = rt.paths.clone();
        fs::write(&paths.legacy_state_file, "last_station_url=https://old\n").unwrap();
        let state = load_persisted_state(&paths, &rt.logger);
        assert_eq!(state.last_station_url.as_deref(), Some("https://old"));
        assert!(!paths.legacy_state_file.exists(), "state.txt removed");
        let json = fs::read_to_string(&paths.state_file).unwrap();
        assert_eq!(PersistedState::from_json(&json).unwrap(), state);

        // Restart: state.json is read as-is.
        assert_eq!(load_persisted_state(&paths, &rt.logger), state);

        fs::write(&paths.state_file, "{ broken").unwrap();
        assert_eq!(
            load_persisted_state(&paths, &rt.logger),
            PersistedState::default()
        );
        let _ = fs::remove_dir_all(&temp_dir);
    }
}
