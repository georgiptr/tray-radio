//! Windows 11 style palettes. Every colour the settings window draws comes from `Theme`.

use crate::settings_model::ThemeChoice;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Color {
    pub const fn rgb(value: u32) -> Self {
        Self {
            r: (value >> 16) as u8,
            g: (value >> 8) as u8,
            b: value as u8,
        }
    }

    /// Linear mix in sRGB space; `t` of 0 gives `self`, 1 gives `other`.
    pub fn blend(self, other: Self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        let mix = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).round() as u8;
        Self {
            r: mix(self.r, other.r),
            g: mix(self.g, other.g),
            b: mix(self.b, other.b),
        }
    }

    fn relative_luminance(self) -> f32 {
        let channel = |v: u8| {
            let c = v as f32 / 255.0;
            if c <= 0.03928 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(self.r) + 0.7152 * channel(self.g) + 0.0722 * channel(self.b)
    }

    /// WCAG contrast ratio, 1.0 to 21.0.
    pub fn contrast(self, other: Self) -> f32 {
        let (a, b) = (self.relative_luminance(), other.relative_luminance());
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    /// Black or white, whichever reads better on this colour.
    pub fn readable_on(self) -> Self {
        let (black, white) = (Self::rgb(0x000000), Self::rgb(0xffffff));
        if self.contrast(black) >= self.contrast(white) {
            black
        } else {
            white
        }
    }

    /// GDI/DWM `COLORREF` layout (0x00BBGGRR).
    pub fn colorref(self) -> u32 {
        self.r as u32 | (self.g as u32) << 8 | (self.b as u32) << 16
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Theme {
    pub dark: bool,
    pub background: Color,
    pub text: Color,
    pub text_secondary: Color,
    pub text_disabled: Color,
    pub accent: Color,
    pub accent_hover: Color,
    pub accent_text: Color,
    pub control: Color,
    pub control_hover: Color,
    pub control_pressed: Color,
    pub control_border: Color,
    pub control_disabled: Color,
}

pub const DEFAULT_ACCENT_LIGHT: Color = Color::rgb(0x0067c0);
pub const DEFAULT_ACCENT_DARK: Color = Color::rgb(0x4cc2ff);
const DEVELOPMENT_LIGHT: Color = Color::rgb(0xc42b1c);
const DEVELOPMENT_DARK: Color = Color::rgb(0xff6a5c);

impl Theme {
    /// `accent` is the Windows accent colour when known. Development mode uses red
    /// instead so it never looks like the deployed app.
    pub fn new(dark: bool, accent: Option<Color>, development: bool) -> Self {
        let accent = match (development, dark) {
            (true, true) => DEVELOPMENT_DARK,
            (true, false) => DEVELOPMENT_LIGHT,
            (false, true) => accent.unwrap_or(DEFAULT_ACCENT_DARK),
            (false, false) => accent.unwrap_or(DEFAULT_ACCENT_LIGHT),
        };
        let c = Color::rgb;
        let toward = if dark { c(0xffffff) } else { c(0x000000) };
        Self {
            dark,
            background: if dark { c(0x202020) } else { c(0xf3f3f3) },
            text: if dark { c(0xffffff) } else { c(0x1a1a1a) },
            text_secondary: if dark { c(0xc8c8c8) } else { c(0x5c5c5c) },
            text_disabled: if dark { c(0x7a7a7a) } else { c(0xa0a0a0) },
            accent,
            accent_hover: accent.blend(toward, 0.12),
            accent_text: accent.readable_on(),
            control: if dark { c(0x2d2d2d) } else { c(0xfbfbfb) },
            control_hover: if dark { c(0x373737) } else { c(0xf5f5f5) },
            control_pressed: if dark { c(0x272727) } else { c(0xebebeb) },
            control_border: if dark { c(0x454545) } else { c(0xd5d5d5) },
            control_disabled: if dark { c(0x2a2a2a) } else { c(0xf0f0f0) },
        }
    }
}

/// The theme for the user's choice: Auto reads the Windows app theme. The accent
/// colour always comes from Windows.
pub fn detect(development: bool, choice: ThemeChoice) -> Theme {
    let dark = choice.is_dark(!apps_use_light_theme());
    Theme::new(dark, accent_color(), development)
}

fn apps_use_light_theme() -> bool {
    personalize_flag(windows::core::w!("AppsUseLightTheme"), true)
}

/// Whether the taskbar and notification area use the light theme. This is a separate
/// Windows setting from the app theme; when it is missing the taskbar is dark.
pub fn taskbar_uses_light_theme() -> bool {
    personalize_flag(windows::core::w!("SystemUsesLightTheme"), false)
}

/// Reads a DWORD flag under `Themes\Personalize`, or `missing` when it cannot be read.
fn personalize_flag(name: windows::core::PCWSTR, missing: bool) -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows::core::w;
    let mut value = 1u32;
    let mut size = 4u32;
    // SAFETY: `value` and `size` are valid for the DWORD the call writes.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            name,
            RRF_RT_REG_DWORD,
            None,
            Some((&mut value as *mut u32).cast()),
            Some(&mut size),
        )
    };
    if status.is_err() { missing } else { value != 0 }
}

fn accent_color() -> Option<Color> {
    let mut argb = 0u32;
    let mut opaque = windows::core::BOOL(0);
    // SAFETY: both out-pointers are valid locals.
    unsafe { windows::Win32::Graphics::Dwm::DwmGetColorizationColor(&mut argb, &mut opaque) }
        .ok()?;
    Some(Color::rgb(argb & 0x00ff_ffff))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palettes_keep_text_readable_and_development_is_red() {
        for dark in [false, true] {
            let th = Theme::new(dark, None, false);
            assert_eq!(th.dark, dark);
            assert!(th.text.contrast(th.background) >= 7.0);
            assert!(th.text_secondary.contrast(th.background) >= 4.5);
            assert!(th.accent_text.contrast(th.accent) >= 3.0);
            let dev = Theme::new(dark, Some(Color::rgb(0x00ff00)), true);
            assert!(dev.accent.r > dev.accent.g && dev.accent.r > dev.accent.b);
        }
        let custom = Theme::new(false, Some(Color::rgb(0x7a6a3a)), false);
        assert_eq!(custom.accent, Color::rgb(0x7a6a3a));
        assert_ne!(custom.accent_hover, custom.accent);
    }

    #[test]
    fn color_helpers() {
        let a = Color::rgb(0x102030);
        assert_eq!(a.colorref(), 0x302010);
        assert_eq!(a.blend(Color::rgb(0xffffff), 0.0), a);
        assert_eq!(a.blend(Color::rgb(0xffffff), 2.0), Color::rgb(0xffffff));
        assert_eq!(Color::rgb(0xffffff).readable_on(), Color::rgb(0));
        assert_eq!(Color::rgb(0).readable_on(), Color::rgb(0xffffff));
        assert!((Color::rgb(0).contrast(Color::rgb(0xffffff)) - 21.0).abs() < 0.01);
    }

    #[test]
    fn detect_reads_windows_without_failing() {
        let th = detect(false, ThemeChoice::Auto);
        assert!(detect(false, ThemeChoice::Dark).dark);
        assert!(!detect(false, ThemeChoice::Light).dark);
        assert!(th.text.contrast(th.background) >= 7.0);
    }
}
