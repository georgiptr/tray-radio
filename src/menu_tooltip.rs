//! The full song title over the tray menu when its line cuts the title off.
//!
//! A small drawn popup owned by the menu window, so it closes with it. It never
//! takes focus or the mouse (`WS_EX_NOACTIVATE`, `WS_EX_TRANSPARENT`): the menu
//! closes when it loses focus, and the pointer stays over the menu's title line.
//! Sizes and placement come from `tray_menu`; this module is only the window.

use std::cell::RefCell;
use std::sync::OnceLock;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUNDSMALL,
    DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, PAINTSTRUCT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, HTTRANSPARENT, MA_NOACTIVATE, RegisterClassW,
    SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos, ShowWindow, WM_DESTROY,
    WM_ERASEBKGND, WM_MOUSEACTIVATE, WM_NCHITTEST, WM_PAINT, WNDCLASSW, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{BOOL, PCWSTR, w};

use crate::gfx::render::{Renderer, TextStyle};
use crate::gfx::theme::{Color, Theme};
use crate::settings_model::Rect;
use crate::tray_menu::{
    PxRect, TIP_GAP, TIP_PAD_X, TIP_PAD_Y, place_tip, tip_size, tip_text_width,
};

const CLASS_NAME: PCWSTR = w!("TrayRadioMenuTip");
const RADIUS: f32 = 4.0;

struct Tip {
    hwnd: HWND,
    renderer: Renderer,
    text: String,
    theme: Theme,
    background: Color,
    size: (f32, f32),
}

thread_local! {
    static TIP: RefCell<Option<Tip>> = const { RefCell::new(None) };
}

/// What to show and where: `line` is the title line in screen pixels.
pub struct TipRequest<'a> {
    pub owner: HWND,
    pub text: &'a str,
    pub line: PxRect,
    pub work: PxRect,
    pub dpi: u32,
    pub theme: Theme,
    pub background: Color,
}

pub fn is_shown() -> bool {
    TIP.with(|cell| cell.try_borrow().is_ok_and(|t| t.is_some()))
}

/// Shows the tooltip with `request.text`, replacing one already shown.
pub fn show(request: &TipRequest) -> Result<(), String> {
    hide();
    let hwnd = create(request.owner)?;
    let renderer = Renderer::new(hwnd, request.dpi).map_err(|e| {
        // SAFETY: the window was created above and holds no state yet.
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        format!("Direct2D setup failed for the title tooltip: {e}")
    })?;
    let text_w = tip_text_width(renderer.text_width(request.text, TextStyle::Body));
    let text_h = renderer.wrapped_height(request.text, text_w);
    let line_h = renderer.wrapped_height("A", f32::MAX);
    let size = tip_size(text_w, text_h, line_h);
    let k = request.dpi as f32 / 96.0;
    let px = |dip: f32| (dip * k).round() as i32;
    let (w, h) = (px(size.0), px(size.1));
    let (x, y) = place_tip(
        request.line,
        (w, h),
        px(TIP_PAD_X),
        px(TIP_GAP),
        request.work,
    );

    let set = |attribute, value: i32| {
        // SAFETY: a 4-byte value for an attribute documented as DWORD/BOOL/enum.
        unsafe {
            let _ = DwmSetWindowAttribute(hwnd, attribute, (&value as *const i32).cast(), 4);
        }
    };
    set(
        DWMWA_USE_IMMERSIVE_DARK_MODE,
        BOOL(request.theme.dark as i32).0,
    );
    set(DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUNDSMALL.0);

    TIP.with(|cell| {
        *cell.borrow_mut() = Some(Tip {
            hwnd,
            renderer,
            text: request.text.to_string(),
            theme: request.theme,
            background: request.background,
            size,
        });
    });
    // SAFETY: `hwnd` is the live tooltip; no state borrow is held.
    unsafe {
        let _ = SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    Ok(())
}

/// Hides the tooltip if it is shown.
pub fn hide() {
    let hwnd = TIP.with(|cell| {
        cell.try_borrow()
            .ok()
            .and_then(|t| t.as_ref().map(|t| t.hwnd))
    });
    if let Some(hwnd) = hwnd {
        // SAFETY: `hwnd` is the live tooltip; no state borrow is held.
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}

fn create(owner: HWND) -> Result<HWND, String> {
    let hinstance =
        unsafe { GetModuleHandleW(None) }.map_err(|e| format!("GetModuleHandleW failed: {e}"))?;
    static CLASS: OnceLock<Result<(), String>> = OnceLock::new();
    CLASS
        .get_or_init(|| {
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wnd_proc),
                hInstance: hinstance.into(),
                lpszClassName: CLASS_NAME,
                ..Default::default()
            };
            // SAFETY: `wc` and its static strings outlive the call.
            if unsafe { RegisterClassW(&wc) } == 0 {
                Err("RegisterClassW failed for the title tooltip".to_string())
            } else {
                Ok(())
            }
        })
        .clone()?;
    // SAFETY: class registered above; the owner is the live menu window.
    unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
            CLASS_NAME,
            w!("TrayRadio"),
            WS_POPUP,
            0,
            0,
            1,
            1,
            Some(owner),
            None,
            Some(hinstance.into()),
            None,
        )
    }
    .map_err(|e| format!("CreateWindowExW failed for the title tooltip: {e}"))
}

impl Tip {
    fn paint(&self) {
        let th = self.theme;
        let all = Rect::new(0.0, 0.0, self.size.0, self.size.1);
        let text = Rect::new(
            TIP_PAD_X,
            TIP_PAD_Y,
            self.size.0 - 2.0 * TIP_PAD_X,
            self.size.1 - 2.0 * TIP_PAD_Y,
        );
        let _ = self.renderer.paint(self.background, |p| {
            p.stroke_round(all, RADIUS, th.control_border, 1.0);
            p.text_wrapped(text, &self.text, th.text);
        });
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
            TIP.with(|cell| {
                if let Ok(tip) = cell.try_borrow()
                    && let Some(tip) = tip.as_ref()
                {
                    tip.paint();
                }
            });
            unsafe {
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        // The pointer and clicks pass through to whatever is underneath.
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_DESTROY => {
            let state = TIP.with(|cell| {
                cell.try_borrow_mut().ok().and_then(|mut t| {
                    t.as_ref()
                        .is_some_and(|tip| tip.hwnd == hwnd)
                        .then(|| t.take())
                        .flatten()
                })
            });
            drop(state);
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
