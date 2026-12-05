//! The Settings window: one native top-level window drawn with Direct2D.
//!
//! It owns only its view (`SINGLE_OWNER`). A click is posted to the tray window as
//! `WM_SETTINGS_COMMAND`; the tray runtime applies it and pushes a fresh view back
//! with `update`. Win32 calls that can re-enter the window procedure (SetWindowPos,
//! capture, DestroyWindow) run after the window state borrow is released.

use std::cell::RefCell;
use std::sync::OnceLock;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, GetMonitorInfoW, InvalidateRect, MONITOR_DEFAULTTONEAREST, MONITORINFO,
    MonitorFromPoint, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, GetDpiForWindow, GetSystemMetricsForDpi,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_ESCAPE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, HCURSOR,
    ICON_BIG, ICON_SMALL, IDC_ARROW, IsIconic, LoadCursorW, PostMessageW, RegisterClassW,
    SM_CXICON, SM_CXSMICON, SW_RESTORE, SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW,
    SetForegroundWindow, SetWindowPos, ShowWindow, WINDOW_EX_STYLE, WM_APP, WM_CLOSE, WM_DESTROY,
    WM_DPICHANGED, WM_DWMCOLORIZATIONCOLORCHANGED, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_SETICON, WM_SETTINGCHANGE, WM_SIZE, WM_THEMECHANGED,
    WNDCLASSW, WS_CAPTION, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU,
};
use windows::core::{BOOL, PCWSTR, w};

use crate::gfx::render::{Renderer, TextStyle};
use crate::gfx::theme::{self, Theme};
use crate::gfx::widgets::{self, Visual};
use crate::icon::OwnedIcon;
use crate::settings_model::{ControlKind, Layout, SettingsControl, SettingsView, layout};
use crate::version::display_title;

/// Posted to the tray window; `WPARAM` carries `SettingsControl::code()`.
pub const WM_SETTINGS_COMMAND: u32 = WM_APP + 3;

const CLASS_NAME: PCWSTR = w!("TrayRadioSettingsWindow");
const STYLE: windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE =
    windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
        WS_OVERLAPPED.0 | WS_CAPTION.0 | WS_SYSMENU.0 | WS_MINIMIZEBOX.0,
    );

struct SettingsWindow {
    hwnd: HWND,
    owner: HWND,
    development: bool,
    renderer: Renderer,
    theme: Theme,
    view: SettingsView,
    layout: Layout,
    dpi: u32,
    hover: Option<SettingsControl>,
    pressed: Option<SettingsControl>,
    tracking_leave: bool,
    /// Kept alive while set on the window; replaced when the theme changes.
    icons: Vec<OwnedIcon>,
}

thread_local! {
    static WINDOW: RefCell<Option<SettingsWindow>> = const { RefCell::new(None) };
}

/// Runs `f` on the window state unless it is absent or already borrowed by an
/// outer call on this thread (re-entrant messages then fall back to defaults).
fn with_window<R>(f: impl FnOnce(&mut SettingsWindow) -> R) -> Option<R> {
    WINDOW.with(|cell| cell.try_borrow_mut().ok()?.as_mut().map(f))
}

pub fn hwnd() -> Option<HWND> {
    with_window(|w| w.hwnd)
}

/// Opens the window, or brings the open one to the front with the new view.
pub fn open(owner: HWND, view: SettingsView, development: bool) -> Result<(), String> {
    if let Some(hwnd) = hwnd() {
        update(view);
        // SAFETY: `hwnd` is the live settings window owned by this thread.
        unsafe {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(hwnd);
        }
        return Ok(());
    }
    let hwnd = create(development)?;
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    let renderer = match Renderer::new(hwnd, dpi) {
        Ok(r) => r,
        Err(e) => {
            // SAFETY: the window was created above and holds no state yet.
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            return Err(format!("Direct2D setup failed: {e}"));
        }
    };
    let page = layout(|text| renderer.text_width(text, TextStyle::Body));
    let theme = theme::detect(development, view.theme);
    let window = SettingsWindow {
        hwnd,
        owner,
        development,
        renderer,
        theme,
        view,
        layout: page,
        dpi,
        hover: None,
        pressed: None,
        tracking_leave: false,
        icons: Vec::new(),
    };
    let client = (window.layout.width, window.layout.height);
    WINDOW.with(|cell| *cell.borrow_mut() = Some(window));
    with_window(|w| w.apply_theme());
    place(hwnd, dpi, client, None);
    // SAFETY: `hwnd` is the live settings window.
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        let _ = SetForegroundWindow(hwnd);
    }
    Ok(())
}

/// Shows a new view if the window is open.
pub fn update(view: SettingsView) {
    let changed = with_window(|w| {
        let changed = w.view != view;
        let theme_changed = w.view.theme != view.theme;
        w.view = view;
        if theme_changed {
            w.apply_theme();
        }
        changed.then_some(w.hwnd)
    })
    .flatten();
    if let Some(hwnd) = changed {
        invalidate(hwnd);
    }
}

/// Closes the window if it is open (used when the app exits).
pub fn close() {
    if let Some(hwnd) = hwnd() {
        // SAFETY: `hwnd` is the live settings window; no state borrow is held.
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}

fn create(development: bool) -> Result<HWND, String> {
    let hinstance =
        unsafe { GetModuleHandleW(None) }.map_err(|e| format!("GetModuleHandleW failed: {e}"))?;
    // Window classes belong to the process, so register once for all threads.
    static CLASS: OnceLock<Result<(), String>> = OnceLock::new();
    CLASS
        .get_or_init(|| {
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(wnd_proc),
                hInstance: hinstance.into(),
                hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or(HCURSOR::default()),
                lpszClassName: CLASS_NAME,
                ..Default::default()
            };
            // SAFETY: `wc` and its static strings outlive the call.
            if unsafe { RegisterClassW(&wc) } == 0 {
                Err("RegisterClassW failed for the settings window".to_string())
            } else {
                Ok(())
            }
        })
        .clone()?;
    // Create on the monitor under the pointer so the window starts with that DPI.
    let mut cursor = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut cursor);
    }
    let work = work_area(cursor);
    let title: Vec<u16> = format!("{} — Settings", display_title(development))
        .encode_utf16()
        .chain(Some(0))
        .collect();
    // SAFETY: class registered above; `title` outlives the call.
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            CLASS_NAME,
            PCWSTR(title.as_ptr()),
            STYLE,
            (work.left + work.right) / 2,
            (work.top + work.bottom) / 2,
            1,
            1,
            None,
            None,
            Some(hinstance.into()),
            None,
        )
    }
    .map_err(|e| format!("CreateWindowExW failed for the settings window: {e}"))
}

fn work_area(point: POINT) -> RECT {
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `info` is a correctly sized out-structure.
    unsafe {
        let monitor = MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST);
        let _ = GetMonitorInfoW(monitor, &mut info);
    }
    info.rcWork
}

fn scale(dip: f32, dpi: u32) -> i32 {
    (dip * dpi as f32 / 96.0).round() as i32
}

/// Sizes the window for `client` DIPs at `dpi`, centred in its monitor's work area,
/// or at `suggested` (from WM_DPICHANGED) keeping its top-left corner.
fn place(hwnd: HWND, dpi: u32, client: (f32, f32), suggested: Option<RECT>) {
    let mut frame = RECT {
        left: 0,
        top: 0,
        right: scale(client.0, dpi),
        bottom: scale(client.1, dpi),
    };
    // SAFETY: plain geometry calls on the live window.
    unsafe {
        let _ = AdjustWindowRectExForDpi(&mut frame, STYLE, false, WINDOW_EX_STYLE::default(), dpi);
        let (w, h) = (frame.right - frame.left, frame.bottom - frame.top);
        let (x, y) = match suggested {
            Some(r) => (r.left, r.top),
            None => {
                let mut rect = RECT::default();
                let _ = windows::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut rect);
                let work = work_area(POINT {
                    x: rect.left,
                    y: rect.top,
                });
                (
                    work.left + ((work.right - work.left) - w).max(0) / 2,
                    work.top + ((work.bottom - work.top) - h).max(0) / 2,
                )
            }
        };
        let _ = SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

fn invalidate(hwnd: HWND) {
    // SAFETY: InvalidateRect only queues WM_PAINT.
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

impl SettingsWindow {
    fn visual(&self, control: SettingsControl) -> Visual {
        if !self.view.enabled(control) {
            Visual::Disabled
        } else if self.pressed == Some(control) && self.hover == Some(control) {
            Visual::Pressed
        } else if self.hover == Some(control) && self.pressed.is_none_or(|p| p == control) {
            Visual::Hover
        } else {
            Visual::Normal
        }
    }

    fn paint(&self) {
        let _ = self.renderer.paint(self.theme.background, |p| self.draw(p));
    }

    fn draw(&self, p: &crate::gfx::render::Painter) {
        let th = self.theme;
        {
            widgets::page_title(p, &th, self.layout.title, "Settings");
            for (rect, name) in &self.layout.sections {
                widgets::section_title(p, &th, *rect, name);
            }
            widgets::segment_group(p, &th, self.layout.segment_group);
            for (control, rect) in &self.layout.controls {
                let visual = self.visual(*control);
                match control.kind() {
                    ControlKind::Button => widgets::button(p, &th, *rect, control.label(), visual),
                    ControlKind::Toggle => widgets::toggle(
                        p,
                        &th,
                        *rect,
                        control.label(),
                        self.view.is_on(*control).unwrap_or(false),
                        visual,
                    ),
                    ControlKind::Segment => widgets::segment(
                        p,
                        &th,
                        *rect,
                        control.label(),
                        self.view.is_on(*control).unwrap_or(false),
                        visual,
                    ),
                }
            }
        }
    }

    fn apply_theme(&mut self) {
        self.theme = theme::detect(self.development, self.view.theme);
        let th = self.theme;
        // SAFETY: attribute values are valid locals of the documented sizes.
        unsafe {
            let dark = BOOL(th.dark as i32);
            let _ = DwmSetWindowAttribute(
                self.hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                (&dark as *const BOOL).cast(),
                4,
            );
            for (attribute, color) in [
                (DWMWA_CAPTION_COLOR, th.background),
                (DWMWA_TEXT_COLOR, th.text),
            ] {
                let value = COLORREF(color.colorref());
                let _ = DwmSetWindowAttribute(
                    self.hwnd,
                    attribute,
                    (&value as *const COLORREF).cast(),
                    4,
                );
            }
        }
        let tint = (th.text.r, th.text.g, th.text.b);
        let mut icons = Vec::new();
        for (which, metric) in [(ICON_SMALL, SM_CXSMICON), (ICON_BIG, SM_CXICON)] {
            let size = unsafe { GetSystemMetricsForDpi(metric, self.dpi) };
            if let Ok(icon) = OwnedIcon::create_tinted_radio_icon(size, tint) {
                // SAFETY: WM_SETICON only stores the handle; `icons` keeps it alive.
                unsafe {
                    SendMessageW(
                        self.hwnd,
                        WM_SETICON,
                        Some(WPARAM(which as usize)),
                        Some(LPARAM(icon.raw().0 as isize)),
                    );
                }
                icons.push(icon);
            }
        }
        // Old icons drop only after the window holds the new ones.
        self.icons = icons;
    }

    fn to_dip(&self, lparam: LPARAM) -> (f32, f32) {
        let x = (lparam.0 & 0xffff) as i16 as f32;
        let y = ((lparam.0 >> 16) & 0xffff) as i16 as f32;
        let k = 96.0 / self.dpi as f32;
        (x * k, y * k)
    }

    fn hit_enabled(&self, lparam: LPARAM) -> Option<SettingsControl> {
        let (x, y) = self.to_dip(lparam);
        self.layout.hit(x, y).filter(|c| self.view.enabled(*c))
    }
}

/// What a mouse-up decided, applied once the state borrow is released.
struct Release {
    hwnd: HWND,
    owner: HWND,
    command: Option<SettingsControl>,
}

extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            // SAFETY: BeginPaint/EndPaint pair on this window.
            unsafe {
                BeginPaint(hwnd, &mut ps);
            }
            with_window(|w| w.paint());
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
            with_window(|w| w.renderer.resize(width, height));
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let dpi = (wparam.0 & 0xffff) as u32;
            let client = with_window(|w| {
                w.dpi = dpi.max(96);
                w.renderer.set_dpi(w.dpi);
                (w.layout.width, w.layout.height)
            });
            // SAFETY: lParam of WM_DPICHANGED points at the suggested window RECT.
            let suggested = unsafe { *(lparam.0 as *const RECT) };
            if let Some(client) = client {
                place(hwnd, dpi.max(96), client, Some(suggested));
                with_window(|w| w.apply_theme());
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let track = with_window(|w| {
                let hover = w.hit_enabled(lparam);
                let changed = hover != w.hover;
                w.hover = hover;
                let start_tracking = !w.tracking_leave;
                w.tracking_leave = true;
                (changed, start_tracking)
            });
            if let Some((changed, start_tracking)) = track {
                if start_tracking {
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
                    invalidate(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            with_window(|w| {
                w.tracking_leave = false;
                w.hover = None;
            });
            invalidate(hwnd);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let pressed = with_window(|w| {
                w.pressed = w.hit_enabled(lparam);
                w.hover = w.pressed;
                w.pressed.is_some()
            });
            if pressed == Some(true) {
                // SAFETY: capture keeps the release on this window.
                unsafe {
                    SetCapture(hwnd);
                }
                invalidate(hwnd);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let release = with_window(|w| {
                let hit = w.hit_enabled(lparam);
                let command = w.pressed.take().filter(|p| Some(*p) == hit);
                w.hover = hit;
                Release {
                    hwnd: w.hwnd,
                    owner: w.owner,
                    command,
                }
            });
            if let Some(release) = release {
                // SAFETY: plain calls; the state borrow is released.
                unsafe {
                    let _ = ReleaseCapture();
                    if let Some(command) = release.command {
                        let _ = PostMessageW(
                            Some(release.owner),
                            WM_SETTINGS_COMMAND,
                            WPARAM(command.code()),
                            LPARAM(0),
                        );
                    }
                }
                invalidate(release.hwnd);
            }
            LRESULT(0)
        }
        WM_KEYDOWN if wparam.0 == VK_ESCAPE.0 as usize => {
            // SAFETY: no state borrow is held.
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_SETTINGCHANGE | WM_THEMECHANGED | WM_DWMCOLORIZATIONCOLORCHANGED => {
            with_window(|w| w.apply_theme());
            invalidate(hwnd);
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_CLOSE => {
            // SAFETY: no state borrow is held.
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            // Drop the renderer and icons now; a later open builds fresh ones.
            let state = WINDOW.with(|cell| cell.try_borrow_mut().ok().and_then(|mut s| s.take()));
            drop(state);
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings_model::ThemeChoice;
    use crate::ui::testing::hidden_desktop;
    use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW};

    fn lparam_at(x: f32, y: f32, dpi: u32) -> LPARAM {
        let k = dpi as f32 / 96.0;
        let (x, y) = ((x * k) as i32, (y * k) as i32);
        LPARAM(((y as isize) << 16) | (x as isize & 0xffff))
    }

    fn posted_commands(owner: HWND) -> Vec<SettingsControl> {
        let mut out = Vec::new();
        let mut msg = MSG::default();
        // SAFETY: draining this thread's queue for the test window.
        unsafe {
            while PeekMessageW(&mut msg, Some(owner), 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_SETTINGS_COMMAND {
                    out.extend(SettingsControl::from_code(msg.wParam.0));
                } else {
                    DispatchMessageW(&msg);
                }
            }
        }
        out
    }

    fn click(hwnd: HWND, control: SettingsControl) {
        let (rect, dpi) = with_window(|w| (w.layout.rect(control).unwrap(), w.dpi)).unwrap();
        let at = lparam_at(rect.x + 4.0, rect.y + rect.h / 2.0, dpi);
        // SAFETY: synthetic messages to our own window (QUIET_UI_TESTS).
        unsafe {
            SendMessageW(hwnd, WM_MOUSEMOVE, Some(WPARAM(0)), Some(at));
            SendMessageW(hwnd, WM_LBUTTONDOWN, Some(WPARAM(1)), Some(at));
            SendMessageW(hwnd, WM_LBUTTONUP, Some(WPARAM(0)), Some(at));
        }
    }

    #[test]
    fn native_ui_settings_window_posts_commands_and_ignores_disabled_startup() {
        hidden_desktop();
        let owner = crate::ui::testing::message_window();
        let view = SettingsView {
            start_with_windows: None,
            close_menu_on_station: true,
            fast_switching: false,
            theme: ThemeChoice::Auto,
        };
        open(owner, view, true).expect("settings window opens");
        let hwnd = hwnd().expect("window is open");

        for control in [
            SettingsControl::OpenStations,
            SettingsControl::ReloadStations,
            SettingsControl::CloseMenuOnStation,
            SettingsControl::Theme(ThemeChoice::Light),
            SettingsControl::OpenLog,
        ] {
            click(hwnd, control);
            assert_eq!(posted_commands(owner), vec![control]);
        }
        click(hwnd, SettingsControl::StartWithWindows);
        assert!(posted_commands(owner).is_empty(), "disabled toggle ignored");

        // Press on one control and release on another: nothing happens.
        let (open_rect, log_rect, dpi) = with_window(|w| {
            (
                w.layout.rect(SettingsControl::OpenStations).unwrap(),
                w.layout.rect(SettingsControl::OpenLog).unwrap(),
                w.dpi,
            )
        })
        .unwrap();
        unsafe {
            SendMessageW(
                hwnd,
                WM_LBUTTONDOWN,
                Some(WPARAM(1)),
                Some(lparam_at(open_rect.x + 2.0, open_rect.y + 2.0, dpi)),
            );
            SendMessageW(
                hwnd,
                WM_LBUTTONUP,
                Some(WPARAM(0)),
                Some(lparam_at(log_rect.x + 2.0, log_rect.y + 2.0, dpi)),
            );
            SendMessageW(hwnd, WM_MOUSELEAVE, None, None);
        }
        assert!(posted_commands(owner).is_empty());

        // A pushed view is shown; reopening keeps one window.
        let enabled = SettingsView {
            start_with_windows: Some(false),
            close_menu_on_station: false,
            fast_switching: false,
            theme: ThemeChoice::Auto,
        };
        update(SettingsView {
            theme: ThemeChoice::Dark,
            ..enabled
        });
        assert_eq!(
            with_window(|w| w.theme.dark),
            Some(true),
            "theme applies at once"
        );
        update(enabled);
        assert_eq!(with_window(|w| w.view), Some(enabled));
        open(owner, enabled, true).unwrap();
        assert_eq!(super::hwnd(), Some(hwnd));
        click(hwnd, SettingsControl::StartWithWindows);
        assert_eq!(
            posted_commands(owner),
            vec![SettingsControl::StartWithWindows]
        );

        // Theme refresh, a DPI change and a paint run without failing.
        unsafe {
            SendMessageW(hwnd, WM_SETTINGCHANGE, None, None);
            let mut suggested = RECT {
                left: 0,
                top: 0,
                right: 800,
                bottom: 600,
            };
            SendMessageW(
                hwnd,
                WM_DPICHANGED,
                Some(WPARAM(144 | (144 << 16))),
                Some(LPARAM(&mut suggested as *mut RECT as isize)),
            );
            SendMessageW(hwnd, WM_PAINT, None, None);
        }
        assert_eq!(with_window(|w| w.dpi), Some(144));

        // Escape closes and frees the window state.
        unsafe {
            SendMessageW(hwnd, WM_KEYDOWN, Some(WPARAM(VK_ESCAPE.0 as usize)), None);
        }
        assert_eq!(super::hwnd(), None);
        close();
        unsafe {
            let _ = DestroyWindow(owner);
        }
    }

    #[test]
    fn scale_rounds_to_device_pixels() {
        assert_eq!(scale(10.0, 144), 15);
        assert_eq!(scale(460.0, 96), 460);
    }
    #[test]
    #[ignore = "run by scripts/capture-screenshots.ps1"]
    fn readme_screenshot_settings() {
        use crate::gfx::render::{Align, offscreen};
        use crate::settings_model::Rect;
        let Some(dir) = offscreen::output_dir() else {
            return;
        };
        hidden_desktop();
        let owner = crate::ui::testing::message_window();
        let view = SettingsView {
            start_with_windows: Some(false),
            close_menu_on_station: true,
            fast_switching: false,
            theme: ThemeChoice::Auto,
        };
        open(owner, view, false).unwrap();
        for (dark, name) in [(false, "settings-light"), (true, "settings-dark")] {
            let image = with_window(|w| {
                w.theme = Theme::new(dark, None, false);
                w.hover = None;
                let th = w.theme;
                let (width, height) = (w.layout.width, w.layout.height);
                let caption_h = 32.0;
                let title = format!("{} — Settings", display_title(false));
                // The title bar Windows draws, imitated: background, title and
                // the minimize and close glyphs.
                let caption = offscreen::render(&w.renderer, (width, caption_h), 192.0, |p| {
                    let shape = Rect::new(0.0, 0.0, width, caption_h + 16.0);
                    p.fill_round(shape, 8.0, th.background);
                    p.stroke_round(shape, 8.0, th.control_border, 1.0);
                    let text = Rect::new(16.0, 0.0, width - 120.0, caption_h);
                    p.text(text, &title, TextStyle::Body, th.text, Align::Start);
                    for (i, glyph) in ["\u{E921}", "\u{E8BB}"].into_iter().enumerate() {
                        let cell = Rect::new(width - 92.0 + i as f32 * 46.0, 0.0, 46.0, caption_h);
                        p.text(cell, glyph, TextStyle::IconSmall, th.text, Align::Center);
                    }
                });
                let page = offscreen::render(&w.renderer, (width, height), 192.0, |p| {
                    let shape = Rect::new(0.0, -16.0, width, height + 16.0);
                    p.fill_round(shape, 8.0, th.background);
                    p.stroke_round(shape, 8.0, th.control_border, 1.0);
                    w.draw(p);
                });
                offscreen::stack(&[caption, page])
            })
            .unwrap();
            offscreen::save(&image, &dir, name);
        }
        close();
        unsafe {
            let _ = DestroyWindow(owner);
        }
    }
}
