use std::ffi::c_void;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
    DeleteObject, HBITMAP,
};
use windows::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, DestroyIcon, HICON, ICONINFO};

use crate::icon_art::render_radio_rgba;

/// RAII owner for a Win32 `HICON` (`NATIVE_LIFETIMES`).
pub struct OwnedIcon {
    hicon: HICON,
}

/// Glyph colour on a light taskbar, close to Windows' own dark tray glyphs.
const LIGHT_TASKBAR_GLYPH: (u8, u8, u8) = (0x1a, 0x1a, 0x1a);

impl OwnedIcon {
    /// The tray icon: white on a dark taskbar, near-black on a light one, so it
    /// stays readable like the Windows tray glyphs. The development marker keeps
    /// its colour.
    pub fn create_tray_icon(
        size: i32,
        dev_marker: bool,
        light_taskbar: bool,
    ) -> Result<Self, String> {
        let dim = size.clamp(16, 256) as u32;
        let mut rgba = render_radio_rgba(dim, dev_marker);
        if light_taskbar {
            tint_gray_pixels(&mut rgba, LIGHT_TASKBAR_GLYPH);
        }
        let hicon = create_hicon_from_rgba(dim, &rgba)?;
        Ok(Self { hicon })
    }

    /// The same artwork with its white (gray) pixels recoloured to `tint`, for window
    /// title bars where white would vanish on a light background. Coloured marker
    /// pixels keep their colour.
    pub fn create_tinted_radio_icon(size: i32, tint: (u8, u8, u8)) -> Result<Self, String> {
        let dim = size.clamp(16, 256) as u32;
        let mut rgba = render_radio_rgba(dim, false);
        tint_gray_pixels(&mut rgba, tint);
        let hicon = create_hicon_from_rgba(dim, &rgba)?;
        Ok(Self { hicon })
    }

    pub fn raw(&self) -> HICON {
        self.hicon
    }
}

impl Drop for OwnedIcon {
    fn drop(&mut self) {
        if !self.hicon.is_invalid() {
            // SAFETY: `self.hicon` is exclusively owned by this wrapper.
            unsafe {
                let _ = DestroyIcon(self.hicon);
            }
        }
    }
}

fn tint_gray_pixels(rgba: &mut [u8], tint: (u8, u8, u8)) {
    let scale = |level: u8, channel: u8| ((level as u16 * channel as u16) / 255) as u8;
    for px in rgba.as_chunks_mut::<4>().0 {
        if px[0] == px[1] && px[1] == px[2] {
            let level = px[0];
            px[0] = scale(level, tint.0);
            px[1] = scale(level, tint.1);
            px[2] = scale(level, tint.2);
        }
    }
}

fn create_hicon_from_rgba(size: u32, rgba: &[u8]) -> Result<HICON, String> {
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size as i32,
            biHeight: -(size as i32), // top-down DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bits: *mut c_void = std::ptr::null_mut();
    // SAFETY: Valid `BITMAPINFO` header; `color_bmp` is freed before returning.
    let color_bmp: HBITMAP = unsafe {
        CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
            .map_err(|e| format!("CreateDIBSection failed: {e}"))?
    };

    if bits.is_null() {
        unsafe {
            let _ = DeleteObject(color_bmp.into());
        }
        return Err("CreateDIBSection returned null pixel buffer".to_string());
    }

    // SAFETY: `bits` points to `size * size * 4` writable bytes allocated by GDI.
    unsafe {
        let dst = std::slice::from_raw_parts_mut(bits.cast::<u8>(), (size * size * 4) as usize);
        for i in 0..(size * size) as usize {
            let r = rgba[i * 4];
            let g = rgba[i * 4 + 1];
            let b = rgba[i * 4 + 2];
            let a = rgba[i * 4 + 3];
            dst[i * 4] = b;
            dst[i * 4 + 1] = g;
            dst[i * 4 + 2] = r;
            dst[i * 4 + 3] = a;
        }
    }

    let mask_bmp = unsafe { CreateBitmap(size as i32, size as i32, 1, 1, None) };
    if mask_bmp.is_invalid() {
        unsafe {
            let _ = DeleteObject(color_bmp.into());
        }
        return Err("CreateBitmap mask failed".to_string());
    }

    let info = ICONINFO {
        fIcon: true.into(),
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: mask_bmp,
        hbmColor: color_bmp,
    };

    // SAFETY: Both bitmaps are valid and cleaned up right after CreateIconIndirect copies them.
    let result = unsafe { CreateIconIndirect(&info) };
    unsafe {
        let _ = DeleteObject(color_bmp.into());
        let _ = DeleteObject(mask_bmp.into());
    }

    result.map_err(|e| format!("CreateIconIndirect failed: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_and_destroys_normal_and_dev_icons() {
        let normal = OwnedIcon::create_tray_icon(32, false, false).unwrap();
        assert!(!normal.raw().is_invalid());
        let dev = OwnedIcon::create_tray_icon(16, true, false).unwrap();
        assert!(!dev.raw().is_invalid());
        let light = OwnedIcon::create_tray_icon(16, true, true).unwrap();
        assert!(!light.raw().is_invalid());
        let tinted = OwnedIcon::create_tinted_radio_icon(24, (0x1a, 0x1a, 0x1a)).unwrap();
        assert!(!tinted.raw().is_invalid());
    }

    #[test]
    fn tint_recolours_only_gray_pixels() {
        let mut px = vec![255, 255, 255, 255, 128, 128, 128, 200, 255, 0, 0, 255];
        tint_gray_pixels(&mut px, (0, 51, 255));
        assert_eq!(&px[0..4], &[0, 51, 255, 255]);
        assert_eq!(&px[4..8], &[0, 25, 128, 200]);
        assert_eq!(&px[8..12], &[255, 0, 0, 255], "marker colour kept");
    }
}
