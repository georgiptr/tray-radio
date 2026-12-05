//! Direct2D window render target and DirectWrite text with device-loss recovery.
//! Drawing coordinates are device-independent pixels; the target applies the DPI.

use std::cell::{Cell, RefCell};

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_ALPHA_MODE_UNKNOWN, D2D1_COLOR_F,
    D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_ALIASED, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_FEATURE_LEVEL_DEFAULT, D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_PRESENT_OPTIONS_NONE,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE,
    D2D1_ROUNDED_RECT, D2D1CreateFactory, ID2D1Factory, ID2D1HwndRenderTarget,
    ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT, DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TEXT_METRICS, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER,
    DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP, DWriteCreateFactory, IDWriteFactory,
    IDWriteFontCollection, IDWriteTextFormat,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_UNKNOWN};
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
use windows::core::{BOOL, PCWSTR};

use super::theme::Color;
use crate::settings_model::Rect;

/// D2DERR_RECREATE_TARGET: the device was lost and the target must be rebuilt.
const RECREATE_TARGET: i32 = 0x8899_000Cu32 as i32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextStyle {
    Title,
    Body,
    BodyStrong,
    /// Segoe Fluent Icons glyphs (Segoe MDL2 Assets on older systems).
    Icon,
    IconSmall,
}

impl TextStyle {
    const ALL: [Self; 5] = [
        Self::Title,
        Self::Body,
        Self::BodyStrong,
        Self::Icon,
        Self::IconSmall,
    ];

    pub fn size(self) -> f32 {
        match self {
            Self::Title => 28.0,
            Self::Body | Self::BodyStrong => 14.0,
            Self::Icon => 16.0,
            Self::IconSmall => 12.0,
        }
    }

    fn weight(self) -> i32 {
        match self {
            Self::Title | Self::BodyStrong => 600,
            Self::Body | Self::Icon | Self::IconSmall => 400,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Start,
    Center,
}

struct Target {
    rt: ID2D1HwndRenderTarget,
    brush: ID2D1SolidColorBrush,
}

/// Owns the Direct2D and DirectWrite objects of one window. Dropping it releases
/// them, so a closed window keeps no graphics memory.
pub struct Renderer {
    hwnd: HWND,
    /// Per-pixel alpha surface, so a DWM backdrop shows through cleared pixels.
    transparent: bool,
    factory: ID2D1Factory,
    write: IDWriteFactory,
    target: RefCell<Option<Target>>,
    dpi: Cell<f32>,
    /// One left-aligned and one centred format per `TextStyle::ALL` entry.
    formats: Vec<[IDWriteTextFormat; 2]>,
    /// Body text that wraps onto several lines from the top (tooltips).
    wrapping: IDWriteTextFormat,
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(Some(0)).collect()
}

fn d2d_color(c: Color) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: c.r as f32 / 255.0,
        g: c.g as f32 / 255.0,
        b: c.b as f32 / 255.0,
        a: 1.0,
    }
}

const TRANSPARENT: D2D1_COLOR_F = D2D1_COLOR_F {
    r: 0.0,
    g: 0.0,
    b: 0.0,
    a: 0.0,
};

fn rect_f(r: Rect) -> D2D_RECT_F {
    D2D_RECT_F {
        left: r.x,
        top: r.y,
        right: r.right(),
        bottom: r.bottom(),
    }
}

impl Renderer {
    pub fn new(hwnd: HWND, dpi: u32) -> windows::core::Result<Self> {
        Self::create(hwnd, dpi, false)
    }

    /// A renderer whose cleared pixels stay transparent (for a DWM backdrop).
    pub fn new_transparent(hwnd: HWND, dpi: u32) -> windows::core::Result<Self> {
        Self::create(hwnd, dpi, true)
    }

    fn create(hwnd: HWND, dpi: u32, transparent: bool) -> windows::core::Result<Self> {
        // SAFETY: plain factory creation; the returned COM objects own their references.
        unsafe {
            let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let write: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let mut collection = None;
            write.GetSystemFontCollection(&mut collection, false)?;
            let installed = |name: &str| {
                let (mut index, mut exists) = (0u32, BOOL(0));
                let name = wide(name);
                collection.as_ref().is_some_and(|c| {
                    c.FindFamilyName(PCWSTR(name.as_ptr()), &mut index, &mut exists)
                        .is_ok()
                        && exists.as_bool()
                })
            };
            let pick = |names: [&'static str; 2]| {
                if installed(names[0]) {
                    names[0]
                } else {
                    names[1]
                }
            };
            let body = pick(["Segoe UI Variable Text", "Segoe UI"]);
            let display = pick(["Segoe UI Variable Display", "Segoe UI"]);
            let icons = pick(["Segoe Fluent Icons", "Segoe MDL2 Assets"]);
            let mut formats = Vec::with_capacity(TextStyle::ALL.len());
            for style in TextStyle::ALL {
                let family = match style {
                    TextStyle::Title => display,
                    TextStyle::Icon | TextStyle::IconSmall => icons,
                    _ => body,
                };
                formats.push([
                    Self::create_format(&write, family, style, Align::Start)?,
                    Self::create_format(&write, family, style, Align::Center)?,
                ]);
            }
            let wrapping = Self::create_format(&write, body, TextStyle::Body, Align::Start)?;
            wrapping.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)?;
            wrapping.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR)?;
            Ok(Self {
                hwnd,
                transparent,
                factory,
                write,
                target: RefCell::new(None),
                dpi: Cell::new(dpi.max(96) as f32),
                formats,
                wrapping,
            })
        }
    }

    fn create_format(
        write: &IDWriteFactory,
        family: &str,
        style: TextStyle,
        align: Align,
    ) -> windows::core::Result<IDWriteTextFormat> {
        let family = wide(family);
        // SAFETY: `family` outlives the call; the format is an owned COM object.
        unsafe {
            let format = write.CreateTextFormat(
                PCWSTR(family.as_ptr()),
                None::<&IDWriteFontCollection>,
                DWRITE_FONT_WEIGHT(style.weight()),
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                style.size(),
                windows::core::w!("en-us"),
            )?;
            format.SetTextAlignment(match align {
                Align::Start => DWRITE_TEXT_ALIGNMENT_LEADING,
                Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
            })?;
            format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            if let Ok(sign) = write.CreateEllipsisTrimmingSign(&format) {
                let _ = format.SetTrimming(
                    &DWRITE_TRIMMING {
                        granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                        delimiter: 0,
                        delimiterCount: 0,
                    },
                    &sign,
                );
            }
            Ok(format)
        }
    }

    fn format(&self, style: TextStyle, align: Align) -> &IDWriteTextFormat {
        let index = TextStyle::ALL.iter().position(|s| *s == style).unwrap_or(0);
        &self.formats[index][align as usize]
    }

    pub fn set_dpi(&self, dpi: u32) {
        self.dpi.set(dpi.max(96) as f32);
        if let Some(t) = self.target.borrow().as_ref() {
            // SAFETY: the target is alive while borrowed.
            unsafe { t.rt.SetDpi(self.dpi.get(), self.dpi.get()) };
        }
    }

    /// Resizes the surface to the client size in physical pixels.
    pub fn resize(&self, width: u32, height: u32) {
        let failed = self.target.borrow().as_ref().is_some_and(|t| {
            // SAFETY: the target is alive while borrowed.
            unsafe {
                t.rt.Resize(&D2D_SIZE_U {
                    width: width.max(1),
                    height: height.max(1),
                })
                .is_err()
            }
        });
        if failed {
            self.target.borrow_mut().take();
        }
    }

    fn create_target(&self) -> windows::core::Result<Target> {
        // SAFETY: `self.hwnd` is the live window this renderer belongs to.
        unsafe {
            let mut client = RECT::default();
            GetClientRect(self.hwnd, &mut client)?;
            let dpi = self.dpi.get();
            let rt = self.factory.CreateHwndRenderTarget(
                &D2D1_RENDER_TARGET_PROPERTIES {
                    r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                    pixelFormat: if self.transparent {
                        D2D1_PIXEL_FORMAT {
                            format: DXGI_FORMAT_B8G8R8A8_UNORM,
                            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                        }
                    } else {
                        D2D1_PIXEL_FORMAT {
                            format: DXGI_FORMAT_UNKNOWN,
                            alphaMode: D2D1_ALPHA_MODE_UNKNOWN,
                        }
                    },
                    dpiX: dpi,
                    dpiY: dpi,
                    usage: D2D1_RENDER_TARGET_USAGE_NONE,
                    minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
                },
                &D2D1_HWND_RENDER_TARGET_PROPERTIES {
                    hwnd: self.hwnd,
                    pixelSize: D2D_SIZE_U {
                        width: (client.right - client.left).max(1) as u32,
                        height: (client.bottom - client.top).max(1) as u32,
                    },
                    presentOptions: D2D1_PRESENT_OPTIONS_NONE,
                },
            )?;
            let brush = rt.CreateSolidColorBrush(&d2d_color(Color::rgb(0)), None)?;
            Ok(Target { rt, brush })
        }
    }

    /// Draws one frame on an opaque `clear` colour.
    pub fn paint(&self, clear: Color, draw: impl FnOnce(&Painter)) -> windows::core::Result<()> {
        self.paint_frame(Some(clear), draw)
    }

    /// Draws one frame. `None` clears to transparent. A lost device discards the
    /// target so the next paint rebuilds it.
    pub fn paint_frame(
        &self,
        clear: Option<Color>,
        draw: impl FnOnce(&Painter),
    ) -> windows::core::Result<()> {
        if self.target.borrow().is_none() {
            let target = self.create_target()?;
            *self.target.borrow_mut() = Some(target);
        }
        let result = {
            let guard = self.target.borrow();
            let Some(target) = guard.as_ref() else {
                return Ok(());
            };
            // SAFETY: BeginDraw/EndDraw bracket all drawing on the live target.
            unsafe {
                target.rt.BeginDraw();
                target.rt.Clear(Some(&clear.map_or(TRANSPARENT, d2d_color)));
                draw(&Painter {
                    renderer: self,
                    rt: &target.rt,
                    brush: &target.brush,
                });
                target.rt.EndDraw(None, None)
            }
        };
        if let Err(error) = &result
            && error.code().0 == RECREATE_TARGET
        {
            self.target.borrow_mut().take();
        }
        result
    }

    /// Natural single-line width of `text` in DIPs.
    pub fn text_width(&self, text: &str, style: TextStyle) -> f32 {
        let units: Vec<u16> = text.encode_utf16().collect();
        let fallback = text.chars().count() as f32 * style.size() * 0.55;
        let mut metrics = DWRITE_TEXT_METRICS::default();
        // SAFETY: `units` outlives the layout; metrics is a valid out-pointer.
        unsafe {
            self.write
                .CreateTextLayout(&units, self.format(style, Align::Start), 4096.0, 200.0)
                .and_then(|layout| layout.GetMetrics(&mut metrics))
                .map_or(fallback, |_| metrics.width)
        }
    }
}

impl Renderer {
    /// Height in DIPs of body `text` wrapped to `width`.
    pub fn wrapped_height(&self, text: &str, width: f32) -> f32 {
        let units: Vec<u16> = text.encode_utf16().collect();
        let mut metrics = DWRITE_TEXT_METRICS::default();
        // SAFETY: `units` outlives the layout; metrics is a valid out-pointer.
        unsafe {
            self.write
                .CreateTextLayout(&units, &self.wrapping, width.max(1.0), 100_000.0)
                .and_then(|layout| layout.GetMetrics(&mut metrics))
                .map_or(TextStyle::Body.size() * 1.4, |_| metrics.height)
        }
    }
}

/// Drawing surface handed to widgets for one frame.
pub struct Painter<'a> {
    renderer: &'a Renderer,
    rt: &'a windows::Win32::Graphics::Direct2D::ID2D1RenderTarget,
    brush: &'a ID2D1SolidColorBrush,
}

impl Painter<'_> {
    fn set(&self, c: Color) {
        self.set_alpha(c, 1.0);
    }

    fn set_alpha(&self, c: Color, alpha: f32) {
        // SAFETY: the brush belongs to the target being drawn.
        unsafe {
            self.brush.SetColor(&d2d_color(c));
            self.brush.SetOpacity(alpha);
        }
    }

    fn rect(&self, r: Rect) -> D2D_RECT_F {
        rect_f(r)
    }

    /// A translucent rounded fill, such as a hover highlight over a backdrop.
    pub fn fill_round_alpha(&self, r: Rect, radius: f32, c: Color, alpha: f32) {
        self.set_alpha(c, alpha);
        let rounded = D2D1_ROUNDED_RECT {
            rect: self.rect(r),
            radiusX: radius,
            radiusY: radius,
        };
        // SAFETY: drawing between BeginDraw and EndDraw.
        unsafe { self.rt.FillRoundedRectangle(&rounded, self.brush) };
    }

    /// Runs `draw` with everything outside `r` clipped away.
    pub fn clip(&self, r: Rect, draw: impl FnOnce()) {
        // SAFETY: the clip is pushed and popped around `draw` within one frame.
        unsafe {
            self.rt
                .PushAxisAlignedClip(&self.rect(r), D2D1_ANTIALIAS_MODE_ALIASED);
        }
        draw();
        unsafe { self.rt.PopAxisAlignedClip() };
    }

    pub fn fill_round(&self, r: Rect, radius: f32, c: Color) {
        self.set(c);
        let rounded = D2D1_ROUNDED_RECT {
            rect: self.rect(r),
            radiusX: radius,
            radiusY: radius,
        };
        // SAFETY: drawing between BeginDraw and EndDraw.
        unsafe { self.rt.FillRoundedRectangle(&rounded, self.brush) };
    }

    /// Strokes inside `r` so the edge stays crisp.
    pub fn stroke_round(&self, r: Rect, radius: f32, c: Color, width: f32) {
        self.set(c);
        let rounded = D2D1_ROUNDED_RECT {
            rect: self.rect(r.inset(width / 2.0)),
            radiusX: radius,
            radiusY: radius,
        };
        // SAFETY: drawing between BeginDraw and EndDraw.
        unsafe {
            self.rt
                .DrawRoundedRectangle(&rounded, self.brush, width, None)
        };
    }

    pub fn fill_circle(&self, center: (f32, f32), radius: f32, c: Color) {
        let r = Rect::new(
            center.0 - radius,
            center.1 - radius,
            radius * 2.0,
            radius * 2.0,
        );
        self.fill_round(r, radius, c);
    }

    /// One line, vertically centred, trimmed with an ellipsis.
    pub fn text(&self, r: Rect, text: &str, style: TextStyle, c: Color, align: Align) {
        self.text_alpha(r, text, style, c, align, 1.0);
    }

    /// Body text wrapped inside `r` from its top; lines past its bottom are cut
    /// with an ellipsis.
    pub fn text_wrapped(&self, r: Rect, text: &str, c: Color) {
        if text.is_empty() || r.w <= 0.0 || r.h <= 0.0 {
            return;
        }
        self.set(c);
        let units: Vec<u16> = text.encode_utf16().collect();
        // SAFETY: drawing between BeginDraw and EndDraw; `units` outlives the call.
        unsafe {
            self.rt.DrawText(
                &units,
                &self.renderer.wrapping,
                &self.rect(r),
                self.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            )
        };
    }

    /// `text` at partial opacity, for crossfades.
    pub fn text_alpha(
        &self,
        r: Rect,
        text: &str,
        style: TextStyle,
        c: Color,
        align: Align,
        alpha: f32,
    ) {
        if text.is_empty() || r.w <= 0.0 || r.h <= 0.0 || alpha <= 0.0 {
            return;
        }
        self.set_alpha(c, alpha);
        let units: Vec<u16> = text.encode_utf16().collect();
        // SAFETY: drawing between BeginDraw and EndDraw; `units` outlives the call.
        unsafe {
            self.rt.DrawText(
                &units,
                self.renderer.format(style, align),
                &self.rect(r),
                self.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            )
        };
    }
}

/// Off-screen rendering for the README screenshots (`scripts/capture-screenshots.ps1`).
#[cfg(test)]
pub mod offscreen {
    use super::*;
    use windows::Win32::Graphics::Direct2D::{ID2D1DCRenderTarget, ID2D1RenderTarget};
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
        DeleteDC, DeleteObject, SelectObject,
    };
    use windows::core::Interface;

    /// A rendered frame: premultiplied BGRA rows, top to bottom.
    pub struct Image {
        pub width: u32,
        pub height: u32,
        pub bgra: Vec<u8>,
    }

    /// Renders `draw` into a transparent `size` (DIPs) image at `dpi`, using this
    /// renderer's fonts. Works without a visible desktop.
    pub fn render(
        renderer: &Renderer,
        size: (f32, f32),
        dpi: f32,
        draw: impl FnOnce(&Painter),
    ) -> Image {
        let width = (size.0 * dpi / 96.0).round() as i32;
        let height = (size.1 * dpi / 96.0).round() as i32;
        // SAFETY: test-only GDI/Direct2D calls on objects created and released here.
        unsafe {
            let dc = CreateCompatibleDC(None);
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    biHeight: -height,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let dib = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0)
                .expect("CreateDIBSection");
            let old = SelectObject(dc, dib.into());
            let rt: ID2D1DCRenderTarget = renderer
                .factory
                .CreateDCRenderTarget(&D2D1_RENDER_TARGET_PROPERTIES {
                    r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                    pixelFormat: D2D1_PIXEL_FORMAT {
                        format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                    },
                    dpiX: dpi,
                    dpiY: dpi,
                    usage: D2D1_RENDER_TARGET_USAGE_NONE,
                    minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
                })
                .expect("CreateDCRenderTarget");
            let bounds = RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            };
            rt.BindDC(dc, &bounds).expect("BindDC");
            let brush = rt
                .CreateSolidColorBrush(&d2d_color(Color::rgb(0)), None)
                .expect("brush");
            let base: ID2D1RenderTarget = rt.cast().expect("render target");
            rt.BeginDraw();
            rt.Clear(Some(&TRANSPARENT));
            draw(&Painter {
                renderer,
                rt: &base,
                brush: &brush,
            });
            rt.EndDraw(None, None).expect("EndDraw");
            let len = (width * height * 4) as usize;
            let bgra = std::slice::from_raw_parts(bits as *const u8, len).to_vec();
            SelectObject(dc, old);
            let _ = DeleteObject(dib.into());
            let _ = DeleteDC(dc);
            Image {
                width: width as u32,
                height: height as u32,
                bgra,
            }
        }
    }

    /// Where the capture script wants screenshots; `None` skips the capture.
    pub fn output_dir() -> Option<std::path::PathBuf> {
        std::env::var_os("TRAYRADIO_SCREENSHOTS").map(Into::into)
    }

    /// Stacks images of equal width top to bottom.
    pub fn stack(parts: &[Image]) -> Image {
        let width = parts[0].width;
        assert!(parts.iter().all(|p| p.width == width));
        Image {
            width,
            height: parts.iter().map(|p| p.height).sum(),
            bgra: parts.iter().flat_map(|p| p.bgra.iter().copied()).collect(),
        }
    }

    /// Writes `<dir>/<name>.bgra`: width and height as little-endian u32, then pixels.
    pub fn save(image: &Image, dir: &std::path::Path, name: &str) {
        let mut out = Vec::with_capacity(8 + image.bgra.len());
        out.extend(image.width.to_le_bytes());
        out.extend(image.height.to_le_bytes());
        out.extend(&image.bgra);
        std::fs::write(dir.join(format!("{name}.bgra")), out).expect("write screenshot");
    }
}
