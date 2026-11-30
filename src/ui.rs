use std::cell::RefCell;
use std::collections::VecDeque;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
    Shell_NotifyIconW, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CW_USEDEFAULT, CheckMenuRadioItem, CreatePopupMenu, CreateWindowExW,
    DefWindowProcW, DestroyMenu, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW,
    GetSystemMetrics, HMENU, KillTimer, MF_CHECKED, MF_GRAYED, MF_SEPARATOR, MF_STRING,
    MF_UNCHECKED, MSG, PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND, PostMessageW, PostQuitMessage,
    RegisterClassW, RegisterWindowMessageW, SM_CXSMICON, SW_SHOWNORMAL, SetForegroundWindow,
    SetTimer, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage,
    WM_APP, WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_LBUTTONUP, WM_NULL, WM_POWERBROADCAST,
    WM_RBUTTONUP, WM_TIMER, WNDCLASSW, WS_OVERLAPPED,
};
use windows::core::PCWSTR;

use crate::audio::{AudioEvent, AudioWorker};
use crate::icon::OwnedIcon;
use crate::log::AppLogger;
use crate::m3u::{Station, default_sample_m3u, parse_m3u};
use crate::paths::{AppPaths, PersistedState};
use crate::state::{RadioController, StateAction};
use crate::version::display_title;
use crate::windows_startup::WindowsStartup;

const WM_TRAY: u32 = WM_APP + 1;
const WM_WORKER_EVENT: u32 = WM_APP + 2;

const TIMER_WATCH_CONFIG: usize = 1;
const TIMER_RECONNECT: usize = 2;
const TIMER_SMOKE: usize = 3;

const ID_PLAY_STOP: usize = 1001;
const ID_OPEN_STATIONS: usize = 1002;
const ID_RELOAD_STATIONS: usize = 1003;
const ID_START_WITH_WINDOWS: usize = 1004;
const ID_OPEN_LOG: usize = 1005;
const ID_EXIT: usize = 1006;
const ID_STATION_BASE: usize = 2000;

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
    controller: RadioController,
    audio: AudioWorker,
    queue: Arc<Mutex<VecDeque<WorkerMessage>>>,
    taskbar_created_msg: u32,
    pending_reconnect_gen: Option<u64>,
    last_stations_stamp: Option<FileStamp>,
    tray_added: bool,
}

thread_local! {
    static APP_STATE: RefCell<Option<AppRuntime>> = const { RefCell::new(None) };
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
    let saved_state = load_persisted_state(&paths.state_file);
    let controller = RadioController::new(stations, saved_state.last_station_url);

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

    let icon_size = unsafe { GetSystemMetrics(SM_CXSMICON) }.max(16);
    let icon = OwnedIcon::create_radio_icon(icon_size, dev_mode)?;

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
    let last_stations_stamp = FileStamp::of(&paths.stations_file);

    let mut runtime = AppRuntime {
        hwnd,
        dev_mode,
        paths,
        logger: Arc::clone(&logger),
        startup,
        icon,
        controller,
        audio,
        queue,
        taskbar_created_msg,
        pending_reconnect_gen: None,
        last_stations_stamp,
        tray_added: false,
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
                    self.audio.play(generation, station.url);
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
                    let state = PersistedState {
                        last_station_url: url,
                    };
                    if let Err(e) = fs::write(&self.paths.state_file, state.serialize()) {
                        self.logger.warn(&format!("Failed to write state.txt: {e}"));
                    }
                }
            }
        }
        self.update_tray_tooltip();
    }

    fn reload_stations_from_disk(&mut self) {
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
            }
        }
    }

    fn build_tray_menu(&self) -> Result<HMENU, String> {
        let menu =
            unsafe { CreatePopupMenu() }.map_err(|e| format!("CreatePopupMenu failed: {e}"))?;

        let header = wide_null(&self.controller.menu_status_header(self.dev_mode));
        unsafe {
            let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, PCWSTR(header.as_ptr()));
        }

        if let Some(title) = self.controller.now_playing() {
            let line = wide_null(&format!("♪ {title}"));
            unsafe {
                let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, PCWSTR(line.as_ptr()));
            }
        }

        unsafe {
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        }

        let play_stop_label = if self.controller.is_active() {
            "Stop"
        } else {
            "Play"
        };
        let play_stop_flags =
            if self.controller.is_active() || !self.controller.stations().is_empty() {
                MF_STRING
            } else {
                MF_STRING | MF_GRAYED
            };
        let play_stop_w = wide_null(play_stop_label);
        unsafe {
            let _ = AppendMenuW(
                menu,
                play_stop_flags,
                ID_PLAY_STOP,
                PCWSTR(play_stop_w.as_ptr()),
            );
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        }

        let stations = self.controller.stations();
        if stations.is_empty() {
            let empty_w = wide_null("(No stations in stations.m3u)");
            unsafe {
                let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, PCWSTR(empty_w.as_ptr()));
            }
        } else {
            let selected_url = self.controller.selected_url();
            let mut checked_id: Option<u32> = None;
            for (idx, station) in stations.iter().enumerate() {
                let cmd_id = ID_STATION_BASE + idx;
                let escaped = station.name.replace('&', "&&");
                let label_w = wide_null(&escaped);
                unsafe {
                    let _ = AppendMenuW(menu, MF_STRING, cmd_id, PCWSTR(label_w.as_ptr()));
                }
                if selected_url == Some(station.url.as_str()) {
                    checked_id = Some(cmd_id as u32);
                }
            }
            if let Some(id) = checked_id {
                let first = ID_STATION_BASE as u32;
                let last = (ID_STATION_BASE + stations.len() - 1) as u32;
                unsafe {
                    let _ = CheckMenuRadioItem(menu, first, last, id, 0);
                }
            }
        }

        unsafe {
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        }

        let open_w = wide_null("Open stations.m3u");
        let reload_w = wide_null("Reload stations");
        unsafe {
            let _ = AppendMenuW(menu, MF_STRING, ID_OPEN_STATIONS, PCWSTR(open_w.as_ptr()));
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                ID_RELOAD_STATIONS,
                PCWSTR(reload_w.as_ptr()),
            );
        }

        let startup_flags = match &self.startup {
            Some(s) => match s.is_enabled() {
                Ok(true) => MF_STRING | MF_CHECKED,
                Ok(false) => MF_STRING | MF_UNCHECKED,
                Err(e) => {
                    self.logger.warn(&format!("Startup state read failed: {e}"));
                    MF_STRING | MF_UNCHECKED
                }
            },
            None => MF_STRING | MF_GRAYED | MF_UNCHECKED,
        };
        let startup_w = wide_null("Start with Windows");
        let log_w = wide_null("Log");
        let exit_w = wide_null("Exit");
        unsafe {
            let _ = AppendMenuW(
                menu,
                startup_flags,
                ID_START_WITH_WINDOWS,
                PCWSTR(startup_w.as_ptr()),
            );
            let _ = AppendMenuW(menu, MF_STRING, ID_OPEN_LOG, PCWSTR(log_w.as_ptr()));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, ID_EXIT, PCWSTR(exit_w.as_ptr()));
        }

        Ok(menu)
    }

    fn handle_command(&mut self, cmd_id: usize) {
        match cmd_id {
            ID_PLAY_STOP => {
                let actions = self.controller.toggle_play_stop();
                self.apply_actions(actions);
            }
            ID_OPEN_STATIONS => {
                ensure_stations_file(&self.paths.stations_file, &self.logger);
                open_with_shell(&self.paths.stations_file);
            }
            ID_RELOAD_STATIONS => {
                self.reload_stations_from_disk();
            }
            ID_START_WITH_WINDOWS => {
                if let Some(startup) = &self.startup {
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
                    // Re-read fresh state on next menu open; log if unreadable.
                    let _ = startup.is_enabled();
                }
            }
            ID_OPEN_LOG => {
                self.logger.info("Opening log file");
                open_with_shell(self.logger.path());
            }
            ID_EXIT => unsafe {
                let _ = DestroyWindow(self.hwnd);
            },
            id if id >= ID_STATION_BASE => {
                let index = id - ID_STATION_BASE;
                let actions = self.controller.play_index(index);
                self.apply_actions(actions);
            }
            _ => {}
        }
    }
}

fn show_tray_menu(hwnd: HWND) {
    // Build the menu while borrowing APP_STATE, then release the borrow BEFORE TrackPopupMenu
    // so reentrant Win32 messages during menu tracking never collide with RefCell (NATIVE_LIFETIMES).
    let menu = APP_STATE.with(|cell| {
        let guard = cell.borrow();
        guard.as_ref().and_then(|rt| rt.build_tray_menu().ok())
    });
    let Some(menu) = menu else {
        return;
    };

    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let _ = TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            None,
            hwnd,
            None,
        );
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
    }
}

extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let taskbar_msg = APP_STATE.with(|cell| {
        cell.borrow()
            .as_ref()
            .map(|rt| rt.taskbar_created_msg)
            .unwrap_or(0)
    });

    if taskbar_msg != 0 && msg == taskbar_msg {
        APP_STATE.with(|cell| {
            if let Some(rt) = cell.borrow_mut().as_mut() {
                let _ = rt.add_tray_icon();
            }
        });
        return LRESULT(0);
    }

    match msg {
        WM_TRAY => {
            let mouse_msg = (lparam.0 as u32) & 0xFFFF;
            if mouse_msg == WM_LBUTTONUP || mouse_msg == WM_RBUTTONUP {
                show_tray_menu(hwnd);
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let cmd_id = wparam.0 & 0xFFFF;
            APP_STATE.with(|cell| {
                if let Some(rt) = cell.borrow_mut().as_mut() {
                    rt.handle_command(cmd_id);
                }
            });
            LRESULT(0)
        }
        WM_WORKER_EVENT => {
            APP_STATE.with(|cell| {
                if let Some(rt) = cell.borrow_mut().as_mut() {
                    rt.drain_worker_messages();
                }
            });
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
                TIMER_SMOKE => unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_SMOKE);
                    let _ = DestroyWindow(hwnd);
                },
                _ => {}
            }
            LRESULT(0)
        }
        WM_POWERBROADCAST => {
            let event = wparam.0 as u32;
            if event == PBT_APMRESUMEAUTOMATIC || event == PBT_APMRESUMESUSPEND {
                APP_STATE.with(|cell| {
                    if let Some(rt) = cell.borrow_mut().as_mut() {
                        let actions = rt.controller.on_system_resume();
                        rt.apply_actions(actions);
                    }
                });
            }
            LRESULT(1)
        }
        WM_CLOSE => {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_WATCH_CONFIG);
                let _ = KillTimer(Some(hwnd), TIMER_RECONNECT);
                let _ = KillTimer(Some(hwnd), TIMER_SMOKE);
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

fn load_persisted_state(path: &Path) -> PersistedState {
    fs::read_to_string(path)
        .map(|s| PersistedState::parse(&s))
        .unwrap_or_default()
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
    use std::sync::OnceLock;
    use windows::Win32::System::StationsAndDesktops::{
        CreateDesktopW, DESKTOP_ACCESS_FLAGS, GetThreadDesktop, HDESK, SetThreadDesktop,
    };
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetMenuItemCount, GetMenuState, MF_BYCOMMAND, MF_GRAYED,
    };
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

    #[test]
    fn native_ui_tray_menu_builds_quietly_on_private_desktop_with_dev_startup_grayed() {
        hidden_desktop();

        let temp_dir =
            std::env::temp_dir().join(format!("tray-radio-ui-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&temp_dir);
        let exe = temp_dir.join("tray-radio.exe");
        let paths = AppPaths::from_exe_path(&exe, true).unwrap();
        let logger = Arc::new(AppLogger::new(paths.log_file.clone()));
        let icon = OwnedIcon::create_radio_icon(16, true).unwrap();
        let stations = vec![
            Station {
                name: "Jazz Station".into(),
                url: "https://example.com/jazz".into(),
            },
            Station {
                name: "Rock".into(),
                url: "http://example.com/rock".into(),
            },
        ];
        let controller = RadioController::new(stations, None);
        let queue = Arc::new(Mutex::new(VecDeque::new()));
        let audio = AudioWorker::spawn(true, |_| {});

        let rt = AppRuntime {
            hwnd: HWND::default(),
            dev_mode: true,
            paths,
            logger,
            startup: None,
            icon,
            controller,
            audio,
            queue,
            taskbar_created_msg: 0,
            pending_reconnect_gen: None,
            last_stations_stamp: None,
            tray_added: false,
        };

        let menu = rt.build_tray_menu().expect("menu should build");
        let count = unsafe { GetMenuItemCount(Some(menu)) };
        assert!(count >= 10, "expected full tray menu items, got {count}");

        let startup_state =
            unsafe { GetMenuState(menu, ID_START_WITH_WINDOWS as u32, MF_BYCOMMAND) };
        assert_ne!(
            startup_state & MF_GRAYED.0,
            0,
            "Start with Windows must be grayed in development mode"
        );

        unsafe {
            let _ = DestroyMenu(menu);
        }
        let _ = fs::remove_dir_all(&temp_dir);
    }
}
