//! The tray menu: a borderless popup drawn with Direct2D over a Windows 11
//! acrylic backdrop (solid colour where the backdrop is unavailable).
//!
//! Unlike a native menu it stays open after a click and redraws in place, so
//! switching stations does not flash. It owns only its view (`SINGLE_OWNER`): a
//! chosen command is posted to the tray window as `WM_MENU_COMMAND`, and the tray
//! runtime pushes fresh snapshots with `update`. Win32 calls that re-enter the
//! window procedure (SetWindowPos, DestroyWindow) run after the state borrow ends.

use std::cell::{Cell, RefCell};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMSBT_TRANSIENTWINDOW, DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmExtendFrameIntoClientArea,
    DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, GetMonitorInfoW, InvalidateRect, MONITOR_DEFAULTTONEAREST, MONITORINFO,
    MonitorFromPoint, PAINTSTRUCT, UpdateWindow,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{MARGINS, WM_MOUSELEAVE};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT,
    VK_RETURN, VK_RIGHT, VK_SPACE, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, HCURSOR, IDC_ARROW, KillTimer, LoadCursorW,
    PostMessageW, RegisterClassW, SW_SHOW, SWP_NOACTIVATE, SWP_NOZORDER, SetForegroundWindow,
    SetTimer, SetWindowPos, ShowWindow, WA_INACTIVE, WM_ACTIVATE, WM_APP, WM_CLOSE, WM_DESTROY,
    WM_DWMCOLORIZATIONCOLORCHANGED, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETTINGCHANGE, WM_SIZE,
    WM_THEMECHANGED, WM_TIMER, WNDCLASSW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{BOOL, PCWSTR, w};

use crate::gfx::render::{Align, Painter, Renderer, TextStyle};
use crate::gfx::theme::{self, Color, Theme};
use crate::menu_tooltip::{self, TipRequest};
use crate::settings_model::Rect;
use crate::tray_menu::{
    HOVER_FADE_MS, MenuCommand, MenuLayout, MenuModel, NO_STATIONS_TEXT, NavKey, PxRect, Row,
    STATE_FADE_MS, TEXT_LEFT, TEXT_RIGHT, TIP_DELAY_MS, Transition, TransportButton, layout,
    navigate, place, title_truncated, transport_cells,
};

/// Posted to the tray window; `WPARAM` carries `MenuCommand::code()`.
pub const WM_MENU_COMMAND: u32 = WM_APP + 4;
/// Posted to the tray window when the menu closes, however it closed.
pub const WM_MENU_CLOSED: u32 = WM_APP + 6;

const CLASS_NAME: PCWSTR = w!("TrayRadioMenu");
const TIMER_ANIMATE: usize = 1;
/// Fires when the pointer has rested on a cut-off song title.
const TIMER_TIP: usize = 2;
/// A tray click this soon after the menu closed by losing focus was the click
/// that closed it, so it must not reopen the menu.
const REOPEN_GUARD: Duration = Duration::from_millis(500);
const RADIUS: f32 = 4.0;
/// Opacity of the white veil over the light acrylic backdrop.
const LIGHT_VEIL: f32 = 0.7;

const GLYPH_NOW_PLAYING: &str = "\u{E8D6}";
const GLYPH_CHECK: &str = "\u{E73E}";
const GLYPH_PREVIOUS: &str = "\u{E892}";
const GLYPH_PLAY: &str = "\u{E768}";
const GLYPH_STOP: &str = "\u{E71A}";
const GLYPH_NEXT: &str = "\u{E893}";
const GLYPH_SETTINGS: &str = "\u{E713}";
const GLYPH_POWER: &str = "\u{E7E8}";

struct MenuPopup {
    hwnd: HWND,
    owner: HWND,
    development: bool,
    renderer: Renderer,
    theme: Theme,
    /// The acrylic backdrop is on, so the surface is cleared to transparent.
    backdrop: bool,
    model: MenuModel,
    layout: MenuLayout,
    dpi: u32,
    /// The tray icon's rectangle (or the pointer) the menu opens from.
    anchor: PxRect,
    work: PxRect,
    opened: Instant,
    /// Fades on the clock `now_ms` (time since opening).
    highlight: Transition<Option<MenuCommand>>,
    selection: Transition<Option<usize>>,
    title: Transition<Option<String>>,
    playing: Transition<bool>,
    pressed: Option<MenuCommand>,
    tracking_leave: bool,
    /// The title tooltip timer is running or the tooltip is shown.
    tip_armed: bool,
    /// Set by `close`, so the deactivation during destruction is not a dismissal.
    closing: bool,
}

thread_local! {
    static WINDOW: RefCell<Option<MenuPopup>> = const { RefCell::new(None) };
    static DISMISSED_AT: Cell<Option<Instant>> = const { Cell::new(None) };
}

fn with_window<R>(f: impl FnOnce(&mut MenuPopup) -> R) -> Option<R> {
    WINDOW.with(|cell| cell.try_borrow_mut().ok()?.as_mut().map(f))
}

pub fn is_open() -> bool {
    with_window(|_| ()).is_some()
}

/// True once if the menu closed by losing focus within the last moment: the
/// tray click that caused it should not open the menu again.
pub fn take_recent_dismissal() -> bool {
    DISMISSED_AT
        .take()
        .is_some_and(|at| at.elapsed() < REOPEN_GUARD)
}

/// Opens the menu at `anchor` (the pointer, in screen pixels).
/// Opens the menu for the tray icon at `anchor` (screen pixels).
pub fn open(
    owner: HWND,
    model: MenuModel,
    development: bool,
    anchor: PxRect,
) -> Result<(), String> {
    close();
    DISMISSED_AT.set(None);
    let (cx, cy) = anchor.center();
    let center = POINT { x: cx, y: cy };
    let work = work_area(center);
    let hwnd = create(center)?;
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    let theme = theme::detect(development, model.theme);
    let backdrop = enable_backdrop(hwnd, theme.dark);
    let renderer = if backdrop {
        Renderer::new_transparent(hwnd, dpi)
    } else {
        Renderer::new(hwnd, dpi)
    };
    let renderer = match renderer {
        Ok(r) => r,
        Err(e) => {
            // SAFETY: the window was created above and holds no state yet.
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            return Err(format!("Direct2D setup failed: {e}"));
        }
    };
    let (selected, playing) = (model.selected, model.playing);
    let title = model.now_playing.clone();
    let mut popup = MenuPopup {
        hwnd,
        owner,
        development,
        renderer,
        theme,
        backdrop,
        model,
        layout: layout(&MenuModel::default(), |_| 0.0, 0.0, 0.0),
        dpi,
        anchor,
        work,
        opened: Instant::now(),
        highlight: Transition::new(None, HOVER_FADE_MS),
        selection: Transition::new(selected, STATE_FADE_MS),
        title: Transition::new(title, STATE_FADE_MS),
        playing: Transition::new(playing, STATE_FADE_MS),
        pressed: None,
        tracking_leave: false,
        tip_armed: false,
        closing: false,
    };
    popup.relayout(0.0);
    if let Some(selected) = popup.model.selected {
        let scroll = popup.layout.scroll_to_show(selected);
        popup.relayout(scroll);
    }
    let (x, y, w, h) = popup.placement();
    WINDOW.with(|cell| *cell.borrow_mut() = Some(popup));
    // SAFETY: `hwnd` is the live popup; no state borrow is held.
    unsafe {
        let _ = SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
        let _ = ShowWindow(hwnd, SW_SHOW);
        // Paint now so the menu appears complete at once.
        let _ = UpdateWindow(hwnd);
        let _ = SetForegroundWindow(hwnd);
    }
    Ok(())
}

/// Shows a new snapshot if the menu is open, resizing it when rows change.
pub fn update(model: MenuModel) {
    let changed = with_window(|p| {
        if p.model == model {
            return None;
        }
        let now = p.now_ms();
        if p.model.theme != model.theme {
            p.theme = theme::detect(p.development, model.theme);
            let _ = enable_backdrop(p.hwnd, p.theme.dark);
        }
        p.selection.set(model.selected, now);
        p.playing.set(model.playing, now);
        let title_changed = p.model.now_playing != model.now_playing;
        p.title.set(model.now_playing.clone(), now);
        p.model = model;
        if title_changed {
            // The next pointer move over the line decides again.
            p.tip_armed = false;
        }
        if p.highlight.current().is_some_and(|c| !p.model.enabled(c)) {
            p.highlight.set(None, now);
        }
        let scroll = p.layout.scroll;
        p.relayout(scroll);
        let (x, y, w, h) = p.placement();
        Some((p.hwnd, x, y, w, h))
    })
    .flatten();
    if let Some((hwnd, x, y, w, h)) = changed {
        if with_window(|p| p.tip_armed) == Some(false) {
            disarm_tip(hwnd);
        }
        // SAFETY: plain geometry call on the live popup; no state borrow is held.
        unsafe {
            let _ = SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
        }
        start_animation(hwnd);
    }
}

/// Closes the menu if it is open.
pub fn close() {
    menu_tooltip::hide();
    if let Some(hwnd) = with_window(|p| {
        p.closing = true;
        p.hwnd
    }) {
        // SAFETY: `hwnd` is the live popup; no state borrow is held.
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}

fn create(anchor: POINT) -> Result<HWND, String> {
    let hinstance =
        unsafe { GetModuleHandleW(None) }.map_err(|e| format!("GetModuleHandleW failed: {e}"))?;
    // Window classes belong to the process, so register once for all threads.
    static CLASS: OnceLock<Result<(), String>> = OnceLock::new();
    CLASS
        .get_or_init(|| {
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wnd_proc),
                hInstance: hinstance.into(),
                hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or(HCURSOR::default()),
                lpszClassName: CLASS_NAME,
                ..Default::default()
            };
            // SAFETY: `wc` and its static strings outlive the call.
            if unsafe { RegisterClassW(&wc) } == 0 {
                Err("RegisterClassW failed for the tray menu".to_string())
            } else {
                Ok(())
            }
        })
        .clone()?;
    // Created at the pointer so it starts with that monitor's DPI; sized later.
    // SAFETY: class registered above.
    unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            CLASS_NAME,
            w!("TrayRadio"),
            WS_POPUP,
            anchor.x,
            anchor.y,
            1,
            1,
            None,
            None,
            Some(hinstance.into()),
            None,
        )
    }
    .map_err(|e| format!("CreateWindowExW failed for the tray menu: {e}"))
}

/// Rounded corners, the system shadow and the acrylic backdrop. Returns whether
/// the backdrop is available (Windows 11 22H2 and later).
fn enable_backdrop(hwnd: HWND, dark: bool) -> bool {
    let set = |attribute, value: i32| {
        // SAFETY: a 4-byte value for an attribute documented as DWORD/BOOL/enum.
        unsafe { DwmSetWindowAttribute(hwnd, attribute, (&value as *const i32).cast(), 4).is_ok() }
    };
    set(DWMWA_USE_IMMERSIVE_DARK_MODE, BOOL(dark as i32).0);
    set(DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND.0);
    let margins = MARGINS {
        cxLeftWidth: -1,
        cxRightWidth: -1,
        cyTopHeight: -1,
        cyBottomHeight: -1,
    };
    // SAFETY: `margins` is a valid local.
    let extended = unsafe { DwmExtendFrameIntoClientArea(hwnd, &margins) }.is_ok();
    extended && set(DWMWA_SYSTEMBACKDROP_TYPE, DWMSBT_TRANSIENTWINDOW.0)
}

fn work_area(point: POINT) -> PxRect {
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `info` is a correctly sized out-structure.
    unsafe {
        let monitor = MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST);
        let _ = GetMonitorInfoW(monitor, &mut info);
    }
    let r = info.rcWork;
    PxRect {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    }
}

/// Repaints and keeps the animation timer running while anything fades.
fn start_animation(hwnd: HWND) {
    if with_window(|p| p.animating()) == Some(true) {
        // SAFETY: (re)starts this window's own timer; it sends no messages.
        unsafe {
            SetTimer(Some(hwnd), TIMER_ANIMATE, 10, None);
        }
    }
    invalidate(hwnd);
}

/// Stops the title tooltip timer and hides the tooltip.
fn disarm_tip(hwnd: HWND) {
    with_window(|p| p.tip_armed = false);
    // SAFETY: stops this window's own timer.
    unsafe {
        let _ = KillTimer(Some(hwnd), TIMER_TIP);
    }
    menu_tooltip::hide();
}

/// Arms or disarms the title tooltip for a pointer at `lparam`.
fn track_tip(hwnd: HWND, lparam: LPARAM) {
    let Some((over, armed)) = with_window(|p| (p.over_cut_title(lparam), p.tip_armed)) else {
        return;
    };
    if over && !armed {
        with_window(|p| p.tip_armed = true);
        // SAFETY: (re)starts this window's own timer; it sends no messages.
        unsafe {
            SetTimer(Some(hwnd), TIMER_TIP, TIP_DELAY_MS, None);
        }
    } else if !over && (armed || menu_tooltip::is_shown()) {
        disarm_tip(hwnd);
    }
}

/// Shows the full title once the pointer has rested on it.
fn show_tip(hwnd: HWND) {
    // SAFETY: stops this window's own timer.
    unsafe {
        let _ = KillTimer(Some(hwnd), TIMER_TIP);
    }
    let request = with_window(|p| {
        let text = p.model.now_playing.clone()?;
        let line = p.title_line()?;
        let (x, y, _, _) = p.placement();
        let screen = PxRect {
            left: x + p.px(line.x),
            top: y + p.px(line.y),
            right: x + p.px(line.right()),
            bottom: y + p.px(line.bottom()),
        };
        Some((text, screen, p.work, p.dpi, p.theme, p.backdrop_fill()))
    })
    .flatten();
    if let Some((text, line, work, dpi, theme, background)) = request {
        let shown = menu_tooltip::show(&TipRequest {
            owner: hwnd,
            text: &text,
            line,
            work,
            dpi,
            theme,
            background,
        });
        if shown.is_err() {
            with_window(|p| p.tip_armed = false);
        }
    }
}

fn invalidate(hwnd: HWND) {
    // SAFETY: InvalidateRect only queues WM_PAINT.
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

/// Windows 11 menu fills used when the backdrop is unavailable.
fn solid_background(th: &Theme) -> Color {
    if th.dark {
        Color::rgb(0x2c2c2c)
    } else {
        Color::rgb(0xf9f9f9)
    }
}

impl MenuPopup {
    fn px(&self, dip: f32) -> i32 {
        (dip * self.dpi as f32 / 96.0).round() as i32
    }

    fn relayout(&mut self, scroll: f32) {
        let max_height = (self.work.bottom - self.work.top) as f32 * 96.0 / self.dpi as f32;
        let renderer = &self.renderer;
        let page = layout(
            &self.model,
            |text| renderer.text_width(text, TextStyle::Body),
            max_height,
            scroll,
        );
        self.layout = page;
    }

    /// Window position and size for the current layout: (x, y, w, h).
    fn placement(&self) -> (i32, i32, i32, i32) {
        let size = (self.px(self.layout.width), self.px(self.layout.height));
        let at = place(self.anchor, size, self.work);
        (at.x, at.y, size.0, size.1)
    }

    /// Where the song title is drawn, in DIPs.
    fn title_line(&self) -> Option<Rect> {
        let row = self.layout.row_rect(Row::NowPlaying)?;
        Some(Rect::new(
            row.x + TEXT_LEFT,
            row.y,
            (row.w - TEXT_LEFT - TEXT_RIGHT).max(0.0),
            row.h,
        ))
    }

    /// The pointer at `lparam` rests on a song title that is cut off.
    fn over_cut_title(&self, lparam: LPARAM) -> bool {
        let (Some(title), Some(row)) = (
            self.model.now_playing.as_deref(),
            self.layout.row_rect(Row::NowPlaying),
        ) else {
            return false;
        };
        let (x, y) = self.to_dip(lparam);
        let available = (row.w - TEXT_LEFT - TEXT_RIGHT).max(0.0);
        row.contains(x, y)
            && title_truncated(self.renderer.text_width(title, TextStyle::Body), available)
    }

    /// The tooltip's fill: the menu's solid colour, as the tooltip has no backdrop.
    fn backdrop_fill(&self) -> Color {
        solid_background(&self.theme)
    }

    fn to_dip(&self, lparam: LPARAM) -> (f32, f32) {
        let x = (lparam.0 & 0xffff) as i16 as f32;
        let y = ((lparam.0 >> 16) & 0xffff) as i16 as f32;
        let k = 96.0 / self.dpi as f32;
        (x * k, y * k)
    }

    fn hit(&self, lparam: LPARAM) -> Option<MenuCommand> {
        let (x, y) = self.to_dip(lparam);
        self.layout.hit(&self.model, x, y)
    }

    fn now_ms(&self) -> u64 {
        self.opened.elapsed().as_millis() as u64
    }

    fn animating(&self) -> bool {
        let now = self.now_ms();
        self.highlight.active(now)
            || self.title.active(now)
            || self.selection.active(now)
            || self.playing.active(now)
    }

    fn set_highlight(&mut self, command: Option<MenuCommand>) -> bool {
        let now = self.now_ms();
        self.highlight.set(command, now)
    }

    fn paint(&self) {
        let clear = (!self.backdrop).then(|| solid_background(&self.theme));
        let _ = self.renderer.paint_frame(clear, |p| self.draw(p));
    }

    fn highlight_fill(&self, p: &Painter, r: Rect, command: MenuCommand) {
        let weight = self.highlight.weight(&Some(command), self.now_ms());
        if weight <= 0.0 {
            return;
        }
        let th = &self.theme;
        let pressed = self.pressed == Some(command);
        let alpha = match (th.dark, pressed) {
            (true, false) => 0.085,
            (true, true) => 0.055,
            (false, false) => 0.06,
            (false, true) => 0.04,
        };
        p.fill_round_alpha(r, RADIUS, th.text, alpha * weight);
    }

    fn draw(&self, p: &Painter) {
        let th = self.theme;
        let now = self.now_ms();
        if self.backdrop && !th.dark {
            // The light acrylic alone looks grey; a near-white veil keeps its texture
            // while matching the brightness of Windows 11 light menus.
            let all = Rect::new(0.0, 0.0, self.layout.width, self.layout.height);
            p.fill_round_alpha(all, 0.0, Color::rgb(0xfcfcfc), LIGHT_VEIL);
        }
        let page = &self.layout;
        for (row, rect) in &page.rows {
            let rect = *rect;
            let icon = Rect::new(rect.x, rect.y, TEXT_LEFT, rect.h);
            let label = Rect::new(
                rect.x + TEXT_LEFT,
                rect.y,
                (rect.w - TEXT_LEFT - TEXT_RIGHT).max(0.0),
                rect.h,
            );
            match row {
                Row::NowPlaying => {
                    // Blank without a title; titles crossfade as they change.
                    let c = th.text_secondary;
                    let (current, previous) = (self.title.current(), self.title.previous());
                    let fading = (previous != current).then_some(previous).flatten();
                    for text in current.into_iter().chain(fading) {
                        let alpha = self.title.weight(&Some(text.clone()), now);
                        let (s, b) = (TextStyle::IconSmall, TextStyle::Body);
                        p.text_alpha(icon, GLYPH_NOW_PLAYING, s, c, Align::Center, alpha);
                        p.text_alpha(label, &text, b, c, Align::Start, alpha);
                    }
                }
                Row::Separator => {
                    let line = Rect::new(rect.x - 4.0, rect.y + rect.h / 2.0, rect.w + 4.0, 1.0);
                    p.fill_round_alpha(line, 0.0, th.text, if th.dark { 0.1 } else { 0.08 });
                }
                Row::NoStations => {
                    p.text(
                        label,
                        NO_STATIONS_TEXT,
                        TextStyle::Body,
                        th.text_disabled,
                        Align::Start,
                    );
                }
                Row::Station(index) => {
                    if !page.visible(*row, rect) {
                        continue;
                    }
                    p.clip(page.viewport, || {
                        self.highlight_fill(p, rect, MenuCommand::Station(*index));
                        let check = self.selection.weight(&Some(*index), now);
                        p.text_alpha(
                            icon,
                            GLYPH_CHECK,
                            TextStyle::IconSmall,
                            th.accent,
                            Align::Center,
                            check,
                        );
                        let name = self.model.stations.get(*index).map_or("", String::as_str);
                        p.text(label, name, TextStyle::Body, th.text, Align::Start);
                    });
                }
                Row::Transport => {
                    let enabled = self.model.transport_enabled();
                    let color = if enabled { th.text } else { th.text_disabled };
                    for (button, cell) in
                        TransportButton::ALL.into_iter().zip(transport_cells(rect))
                    {
                        self.highlight_fill(p, cell, MenuCommand::Transport(button));
                        let glyphs: &[(&str, f32)] = match button {
                            TransportButton::Previous => &[(GLYPH_PREVIOUS, 1.0)],
                            TransportButton::Next => &[(GLYPH_NEXT, 1.0)],
                            // Play and Stop crossfade when playback starts or stops.
                            TransportButton::PlayStop => &[
                                (GLYPH_STOP, self.playing.weight(&true, now)),
                                (GLYPH_PLAY, self.playing.weight(&false, now)),
                            ],
                        };
                        for (glyph, alpha) in glyphs {
                            p.text_alpha(
                                cell,
                                glyph,
                                TextStyle::Icon,
                                color,
                                Align::Center,
                                *alpha,
                            );
                        }
                    }
                }
            }
        }
        for (command, rect) in page.side {
            self.highlight_fill(p, rect, command);
            let glyph = match command {
                MenuCommand::Settings => GLYPH_SETTINGS,
                _ => GLYPH_POWER,
            };
            p.text(rect, glyph, TextStyle::Icon, th.text, Align::Center);
        }
        if page.max_scroll > 0.0 {
            let view = page.viewport;
            let list_h = view.h + page.max_scroll;
            let thumb_h = (view.h * view.h / list_h).max(16.0);
            let y = view.y + page.scroll / page.max_scroll * (view.h - thumb_h);
            let thumb = Rect::new(view.right() - 4.0, y, 2.0, thumb_h);
            p.fill_round_alpha(thumb, 1.0, th.text, 0.35);
        }
    }

    fn post(&self, command: MenuCommand) {
        // SAFETY: posting only queues the message for the tray window.
        unsafe {
            let _ = PostMessageW(
                Some(self.owner),
                WM_MENU_COMMAND,
                WPARAM(command.code()),
                LPARAM(0),
            );
        }
    }

    /// Handles a key; returns whether the menu should close.
    fn key(&mut self, vk: u16) -> bool {
        let nav = match vk {
            v if v == VK_UP.0 => Some(NavKey::Up),
            v if v == VK_DOWN.0 => Some(NavKey::Down),
            v if v == VK_LEFT.0 => Some(NavKey::Left),
            v if v == VK_RIGHT.0 => Some(NavKey::Right),
            v if v == VK_HOME.0 => Some(NavKey::Home),
            v if v == VK_END.0 => Some(NavKey::End),
            _ => None,
        };
        if let Some(nav) = nav {
            let next = navigate(&self.model, self.highlight.current(), nav);
            self.set_highlight(next);
            if let Some(MenuCommand::Station(index)) = next {
                let scroll = self.layout.scroll_to_show(index);
                self.relayout(scroll);
            }
            return false;
        }
        if vk == VK_RETURN.0 || vk == VK_SPACE.0 {
            if let Some(command) = self.highlight.current().filter(|c| self.model.enabled(*c)) {
                self.post(command);
            }
            return false;
        }
        vk == VK_ESCAPE.0
    }
}

extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            // SAFETY: BeginPaint/EndPaint pair on this window.
            unsafe {
                BeginPaint(hwnd, &mut ps);
            }
            with_window(|p| p.paint());
            unsafe {
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_SIZE => {
            let (width, height) = (
                (lparam.0 & 0xffff) as u32,
                ((lparam.0 >> 16) & 0xffff) as u32,
            );
            with_window(|p| p.renderer.resize(width, height));
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_TIP => {
            show_tip(hwnd);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_ANIMATE => {
            if with_window(|p| p.animating()) != Some(true) {
                // SAFETY: stops this window's own timer.
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_ANIMATE);
                }
            }
            invalidate(hwnd);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let track = with_window(|p| {
                let hover = p.hit(lparam);
                let changed = p.set_highlight(hover);
                let start = !p.tracking_leave;
                p.tracking_leave = true;
                (changed, start)
            });
            track_tip(hwnd, lparam);
            if let Some((changed, start)) = track {
                if start {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    // SAFETY: `tme` is a valid, correctly sized structure.
                    unsafe {
                        let _ = TrackMouseEvent(&mut tme);
                    }
                }
                if changed {
                    start_animation(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            disarm_tip(hwnd);
            with_window(|p| {
                p.tracking_leave = false;
                p.set_highlight(None);
                p.pressed = None;
            });
            start_animation(hwnd);
            LRESULT(0)
        }
        WM_LBUTTONDOWN | WM_RBUTTONDOWN => {
            with_window(|p| {
                p.pressed = p.hit(lparam);
                p.set_highlight(p.pressed);
            });
            start_animation(hwnd);
            LRESULT(0)
        }
        WM_LBUTTONUP | WM_RBUTTONUP => {
            // Like a native menu, releasing a button over an item chooses it.
            with_window(|p| {
                p.pressed = None;
                if let Some(command) = p.hit(lparam) {
                    p.post(command);
                }
            });
            invalidate(hwnd);
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) & 0xffff) as i16 as f32;
            with_window(|p| {
                let scroll = p.layout.wheel(delta / 120.0);
                p.relayout(scroll);
            });
            invalidate(hwnd);
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let close_now = with_window(|p| p.key(wparam.0 as u16));
            if close_now == Some(true) {
                close();
            } else {
                start_animation(hwnd);
            }
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if (wparam.0 & 0xffff) as u32 == WA_INACTIVE
                && with_window(|p| p.closing) == Some(false)
            {
                // Losing focus (a click elsewhere, another app) closes the menu.
                DISMISSED_AT.set(Some(Instant::now()));
                // SAFETY: posting only queues the message.
                unsafe {
                    let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_SETTINGCHANGE | WM_THEMECHANGED | WM_DWMCOLORIZATIONCOLORCHANGED => {
            with_window(|p| {
                p.theme = theme::detect(p.development, p.model.theme);
                let _ = enable_backdrop(p.hwnd, p.theme.dark);
            });
            invalidate(hwnd);
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_CLOSE => {
            close();
            LRESULT(0)
        }
        WM_DESTROY => {
            // Drop the renderer now; the next open builds a fresh one.
            let state = WINDOW.with(|cell| cell.try_borrow_mut().ok().and_then(|mut s| s.take()));
            if let Some(owner) = state.as_ref().map(|p| p.owner) {
                // SAFETY: posting only queues the message for the tray window.
                unsafe {
                    let _ = PostMessageW(Some(owner), WM_MENU_CLOSED, WPARAM(0), LPARAM(0));
                }
            }
            drop(state);
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_ANIMATE);
                let _ = KillTimer(Some(hwnd), TIMER_TIP);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings_model::ThemeChoice;
    use crate::ui::testing::{hidden_desktop, message_window};
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, GetWindowRect, MSG, PM_REMOVE, PeekMessageW, SendMessageW,
    };

    fn lparam_at(x: f32, y: f32, dpi: u32) -> LPARAM {
        let k = dpi as f32 / 96.0;
        let (x, y) = ((x * k) as i32, (y * k) as i32);
        LPARAM(((y as isize) << 16) | (x as isize & 0xffff))
    }

    fn posted(owner: HWND) -> Vec<MenuCommand> {
        let mut out = Vec::new();
        let mut msg = MSG::default();
        // SAFETY: draining this thread's queue for the test window.
        unsafe {
            while PeekMessageW(&mut msg, Some(owner), 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_MENU_COMMAND {
                    out.extend(MenuCommand::from_code(msg.wParam.0));
                } else {
                    DispatchMessageW(&msg);
                }
            }
        }
        out
    }

    fn model(stations: usize, playing: bool) -> MenuModel {
        MenuModel {
            now_playing: playing.then(|| "Artist - Song".to_string()),
            stations: (0..stations).map(|i| format!("Station {i}")).collect(),
            selected: Some(0),
            playing,
            theme: ThemeChoice::Auto,
        }
    }

    fn click(hwnd: HWND, rect: Rect) {
        let dpi = with_window(|p| p.dpi).unwrap();
        let at = lparam_at(rect.x + rect.w / 2.0, rect.y + rect.h / 2.0, dpi);
        // SAFETY: synthetic messages to our own window (QUIET_UI_TESTS).
        unsafe {
            SendMessageW(hwnd, WM_MOUSEMOVE, Some(WPARAM(0)), Some(at));
            SendMessageW(hwnd, WM_LBUTTONDOWN, Some(WPARAM(1)), Some(at));
            SendMessageW(hwnd, WM_LBUTTONUP, Some(WPARAM(0)), Some(at));
        }
    }

    fn key(hwnd: HWND, vk: u16) {
        // SAFETY: synthetic message to our own window.
        unsafe {
            SendMessageW(hwnd, WM_KEYDOWN, Some(WPARAM(vk as usize)), None);
        }
    }

    #[test]
    fn native_ui_menu_posts_clicks_keys_and_updates_in_place() {
        hidden_desktop();
        let owner = message_window();
        open(owner, model(3, true), true, PxRect::at(400, 700)).expect("menu opens");
        assert!(is_open());
        let hwnd = with_window(|p| p.hwnd).unwrap();

        let (station, transport, side) = with_window(|p| {
            (
                p.layout.row_rect(Row::Station(2)).unwrap(),
                p.layout.row_rect(Row::Transport).unwrap(),
                p.layout.side,
            )
        })
        .unwrap();
        click(hwnd, station);
        assert_eq!(posted(owner), vec![MenuCommand::Station(2)]);
        click(hwnd, transport_cells(transport)[1]);
        assert_eq!(
            posted(owner),
            vec![MenuCommand::Transport(TransportButton::PlayStop)]
        );
        click(hwnd, side[0].1);
        click(hwnd, side[1].1);
        assert_eq!(
            posted(owner),
            vec![MenuCommand::Settings, MenuCommand::Exit]
        );
        assert!(is_open(), "the menu itself never closes on a click");

        // Keyboard: Down from nothing highlights the first station, Enter chooses it.
        unsafe {
            SendMessageW(hwnd, WM_MOUSELEAVE, None, None);
        }
        key(hwnd, VK_DOWN.0);
        key(hwnd, VK_DOWN.0);
        key(hwnd, VK_RETURN.0);
        assert_eq!(posted(owner), vec![MenuCommand::Station(1)]);

        // A snapshot with more stations grows the window and keeps it open.
        let mut before = Default::default();
        unsafe {
            let _ = GetWindowRect(hwnd, &mut before);
        }
        update(model(6, false));
        let mut after = Default::default();
        unsafe {
            let _ = GetWindowRect(hwnd, &mut after);
        }
        assert!(after.bottom - after.top > before.bottom - before.top);
        assert_eq!(with_window(|p| p.model.stations.len()), Some(6));

        // Wheel, theme change, animation tick and paint run without failing.
        unsafe {
            SendMessageW(
                hwnd,
                WM_MOUSEWHEEL,
                Some(WPARAM((-120i16 as u16 as usize) << 16)),
                None,
            );
            SendMessageW(hwnd, WM_SETTINGCHANGE, None, None);
            SendMessageW(hwnd, WM_TIMER, Some(WPARAM(TIMER_ANIMATE)), None);
            SendMessageW(hwnd, WM_PAINT, None, None);
        }

        key(hwnd, VK_ESCAPE.0);
        assert!(!is_open(), "Esc closes");
        assert!(
            !take_recent_dismissal(),
            "Esc is not a focus-loss dismissal"
        );
        unsafe {
            let _ = DestroyWindow(owner);
        }
    }

    #[test]
    fn native_ui_cut_off_title_shows_the_full_text_on_hover() {
        hidden_desktop();
        let owner = message_window();
        let mut long = model(2, true);
        long.now_playing = Some(
            "An Unusually Long Artist Name featuring Several Guests -              A Song Title That Goes On and On (Extended Live Version)"
                .to_string(),
        );
        open(owner, long, false, PxRect::at(500, 700)).unwrap();
        let hwnd = with_window(|p| p.hwnd).unwrap();
        let (line, dpi) = with_window(|p| (p.title_line().unwrap(), p.dpi)).unwrap();
        let over_title = lparam_at(line.x + 10.0, line.y + line.h / 2.0, dpi);
        let move_to = |at: LPARAM| unsafe {
            SendMessageW(hwnd, WM_MOUSEMOVE, Some(WPARAM(0)), Some(at));
        };

        move_to(over_title);
        assert_eq!(with_window(|p| p.tip_armed), Some(true), "timer armed");
        assert!(!menu_tooltip::is_shown(), "not before the delay");
        unsafe {
            SendMessageW(hwnd, WM_TIMER, Some(WPARAM(TIMER_TIP)), None);
        }
        assert!(menu_tooltip::is_shown(), "shown after resting on the title");
        assert!(is_open(), "showing the tooltip does not close the menu");

        // Moving off the title hides it; a new title hides it as well.
        let station = with_window(|p| p.layout.row_rect(Row::Station(0)).unwrap()).unwrap();
        move_to(lparam_at(station.x + 10.0, station.y + 10.0, dpi));
        assert!(!menu_tooltip::is_shown());
        move_to(over_title);
        unsafe {
            SendMessageW(hwnd, WM_TIMER, Some(WPARAM(TIMER_TIP)), None);
        }
        assert!(menu_tooltip::is_shown());
        update(model(2, true));
        assert!(!menu_tooltip::is_shown(), "title changed");

        // A title that fits never arms the tooltip.
        move_to(over_title);
        assert_eq!(with_window(|p| p.tip_armed), Some(false));
        unsafe {
            SendMessageW(hwnd, WM_MOUSELEAVE, None, None);
        }
        close();
        assert!(!menu_tooltip::is_shown());
        unsafe {
            let _ = DestroyWindow(owner);
        }
    }

    #[test]
    fn native_ui_focus_loss_closes_and_guards_the_closing_tray_click() {
        hidden_desktop();
        let owner = message_window();
        open(owner, model(2, false), false, PxRect::at(300, 300)).unwrap();
        let hwnd = with_window(|p| p.hwnd).unwrap();
        unsafe {
            SendMessageW(hwnd, WM_ACTIVATE, Some(WPARAM(WA_INACTIVE as usize)), None);
        }
        let _ = posted(hwnd);
        let mut msg = MSG::default();
        unsafe {
            while PeekMessageW(&mut msg, Some(hwnd), 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
        }
        assert!(!is_open(), "focus loss closes the menu");
        assert!(take_recent_dismissal());
        assert!(!take_recent_dismissal(), "the guard is used once");
        close();
        unsafe {
            let _ = DestroyWindow(owner);
        }
    }
    /// Fake stations for the README screenshot (synthetic data only).
    fn screenshot_model() -> MenuModel {
        let stations = [
            "Morning Coffee Jazz",
            "Synthwave Drive",
            "Lo-Fi Study Beats",
            "Classic Rock Highway",
            "Deep House Lounge",
            "Ambient Rain",
            "80s Pop Hits",
            "Indie Folk Corner",
        ];
        MenuModel {
            now_playing: Some("Example Band - Daydream".to_string()),
            stations: stations.iter().map(|s| s.to_string()).collect(),
            selected: Some(4),
            playing: true,
            theme: ThemeChoice::Auto,
        }
    }

    #[test]
    #[ignore = "run by scripts/capture-screenshots.ps1"]
    fn readme_screenshot_tray_menu() {
        use crate::gfx::render::offscreen;
        let Some(dir) = offscreen::output_dir() else {
            return;
        };
        hidden_desktop();
        let owner = message_window();
        for (dark, name) in [(false, "tray-menu-light"), (true, "tray-menu-dark")] {
            open(owner, screenshot_model(), false, PxRect::at(600, 900)).unwrap();
            let image = with_window(|p| {
                p.theme = Theme::new(dark, None, false);
                let size = (p.layout.width, p.layout.height);
                let window = Rect::new(0.0, 0.0, size.0, size.1);
                offscreen::render(&p.renderer, size, 192.0, |painter| {
                    painter.fill_round(window, 8.0, solid_background(&p.theme));
                    painter.stroke_round(window, 8.0, p.theme.control_border, 1.0);
                    p.draw(painter);
                })
            })
            .unwrap();
            offscreen::save(&image, &dir, name);
            close();
        }
        unsafe {
            let _ = DestroyWindow(owner);
        }
    }
}
