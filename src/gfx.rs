//! Dibujo nativo: Direct2D en modo software sobre un buffer con alfa (BufferedPaint), DirectWrite para texto y
//! WIC para íconos e imágenes. Sin GPU dedicada ni navegador: solo se redibuja cuando algo cambia.

use windows::core::{w, Result, BOOL, PCWSTR};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT, D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap, ID2D1DCRenderTarget, ID2D1Factory, ID2D1LinearGradientBrush, ID2D1SolidColorBrush,
    ID2D1StrokeStyle, D2D1_GAMMA_2_2, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES,
    D2D1_BITMAP_BRUSH_PROPERTIES, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_PROPERTIES, D2D1_CAP_STYLE_ROUND,
    D2D1_DASH_STYLE_SOLID, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE, D2D1_EXTEND_MODE_CLAMP,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT, D2D1_LINE_JOIN_ROUND,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_RENDER_TARGET_USAGE_NONE, D2D1_ROUNDED_RECT,
    D2D1_STROKE_STYLE_PROPERTIES, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteFontCollection, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_BOLD,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT, DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TEXT_METRICS, DWRITE_TRIMMING,
    DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::HDC;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICBitmapSource, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant, WICBitmapPaletteTypeMedianCut, WICDecodeMetadataCacheOnLoad,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::WindowsAndMessaging::HICON;
use windows_numerics::{Matrix3x2, Vector2 as D2D_POINT_2F};

pub type Color = D2D1_COLOR_F;

pub fn rgba(hex: u32, a: f32) -> Color {
    Color {
        r: ((hex >> 16) & 0xff) as f32 / 255.0,
        g: ((hex >> 8) & 0xff) as f32 / 255.0,
        b: (hex & 0xff) as f32 / 255.0,
        a,
    }
}

pub fn with_alpha(c: Color, a: f32) -> Color {
    Color { a: c.a * a, ..c }
}

pub fn rect(l: f32, t: f32, r: f32, b: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: l, top: t, right: r, bottom: b }
}

pub fn inset(r: D2D_RECT_F, d: f32) -> D2D_RECT_F {
    rect(r.left + d, r.top + d, r.right - d, r.bottom - d)
}

/// Formatos de texto para un tamaño dado.
pub struct Fonts {
    /// Título de tarjeta (semi-negrita, alineado a la izquierda, con "…").
    pub title: IDWriteTextFormat,
    /// Subtítulo (pequeño, con "…").
    pub sub: IDWriteTextFormat,
    /// Texto centrado en negrita (reloj, porcentajes).
    pub bold_center: IDWriteTextFormat,
    pub bold_right: IDWriteTextFormat,
    pub small_center: IDWriteTextFormat,
    pub small_right: IDWriteTextFormat,
    /// Número grande del calendario.
    pub large_center: IDWriteTextFormat,
    /// Día de la semana del calendario ("VIE").
    pub tiny_center: IDWriteTextFormat,
    /// Glifos de Segoe Fluent Icons.
    pub icon: IDWriteTextFormat,
    pub icon_small: IDWriteTextFormat,
    /// Texto de tooltip.
    pub tip: IDWriteTextFormat,
}

pub struct Gfx {
    factory: ID2D1Factory,
    pub rt: ID2D1DCRenderTarget,
    brush: ID2D1SolidColorBrush,
    round: ID2D1StrokeStyle,
    dwrite: IDWriteFactory,
    pub wic: IWICImagingFactory,
    icon_family: PCWSTR,
}

impl Gfx {
    pub fn new() -> Result<Self> {
        unsafe {
            let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let rt = create_rt(&factory)?;
            let brush = rt.CreateSolidColorBrush(&rgba(0xffffff, 1.0), None)?;
            let round = factory.CreateStrokeStyle(
                &D2D1_STROKE_STYLE_PROPERTIES {
                    startCap: D2D1_CAP_STYLE_ROUND,
                    endCap: D2D1_CAP_STYLE_ROUND,
                    dashCap: D2D1_CAP_STYLE_ROUND,
                    lineJoin: D2D1_LINE_JOIN_ROUND,
                    miterLimit: 1.0,
                    dashStyle: D2D1_DASH_STYLE_SOLID,
                    dashOffset: 0.0,
                },
                None,
            )?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let icon_family =
                if has_family(&dwrite, w!("Segoe Fluent Icons")) { w!("Segoe Fluent Icons") } else { w!("Segoe MDL2 Assets") };
            Ok(Gfx { factory, rt, brush, round, dwrite, wic, icon_family })
        }
    }

    fn format(
        &self,
        family: PCWSTR,
        size: f32,
        weight: DWRITE_FONT_WEIGHT,
        align: DWRITE_TEXT_ALIGNMENT,
        ellipsis: bool,
    ) -> Result<IDWriteTextFormat> {
        unsafe {
            let f = self.dwrite.CreateTextFormat(
                family,
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                w!("es-es"),
            )?;
            f.SetTextAlignment(align)?;
            f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            if ellipsis {
                let sign = self.dwrite.CreateEllipsisTrimmingSign(&f)?;
                let trimming = DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    delimiter: 0,
                    delimiterCount: 0,
                };
                f.SetTrimming(&trimming, &sign)?;
            }
            Ok(f)
        }
    }

    pub fn fonts(&self, scale: f32, size: &crate::config::Size) -> Result<Fonts> {
        let ui = w!("Segoe UI Variable Text");
        let display = w!("Segoe UI Variable Display");
        let font = size.font * scale;
        let small = size.small * scale;
        Ok(Fonts {
            title: self.format(ui, font, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING, true)?,
            sub: self.format(ui, small, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING, true)?,
            bold_center: self.format(ui, font, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER, false)?,
            bold_right: self.format(ui, small, DWRITE_FONT_WEIGHT_BOLD, DWRITE_TEXT_ALIGNMENT_TRAILING, false)?,
            small_center: self.format(ui, small, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_CENTER, false)?,
            small_right: self.format(ui, small * 0.92, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_TRAILING, false)?,
            large_center: self.format(display, size.large * scale * 1.05, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER, false)?,
            tiny_center: self.format(ui, small * 0.78, DWRITE_FONT_WEIGHT_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER, false)?,
            icon: self.format(self.icon_family, font * 1.15, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_CENTER, false)?,
            icon_small: self.format(self.icon_family, small, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_CENTER, false)?,
            tip: self.format(ui, 12.0 * scale, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_CENTER, false)?,
        })
    }

    pub fn bind(&self, hdc: HDC, rc: &RECT) -> Result<()> {
        unsafe { self.rt.BindDC(hdc, rc) }
    }

    pub fn fill_round(&self, r: D2D_RECT_F, radius: f32, c: Color) {
        if c.a <= 0.0 {
            return;
        }
        unsafe {
            self.brush.SetColor(&c);
            self.rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: radius, radiusY: radius }, &self.brush);
        }
    }

    pub fn stroke_round(&self, r: D2D_RECT_F, radius: f32, c: Color, width: f32) {
        if c.a <= 0.0 {
            return;
        }
        unsafe {
            self.brush.SetColor(&c);
            self.rt.DrawRoundedRectangle(
                &D2D1_ROUNDED_RECT { rect: r, radiusX: radius, radiusY: radius },
                &self.brush,
                width,
                None,
            );
        }
    }

    pub fn fill_rect(&self, r: D2D_RECT_F, c: Color) {
        unsafe {
            self.brush.SetColor(&c);
            self.rt.FillRectangle(&r, &self.brush);
        }
    }

    pub fn fill_circle(&self, cx: f32, cy: f32, radius: f32, c: Color) {
        unsafe {
            self.brush.SetColor(&c);
            self.rt.FillEllipse(
                &D2D1_ELLIPSE { point: D2D_POINT_2F { X: cx, Y: cy }, radiusX: radius, radiusY: radius },
                &self.brush,
            );
        }
    }

    pub fn line(&self, x0: f32, y0: f32, x1: f32, y1: f32, c: Color, width: f32) {
        unsafe {
            self.brush.SetColor(&c);
            self.rt.DrawLine(
                D2D_POINT_2F { X: x0, Y: y0 },
                D2D_POINT_2F { X: x1, Y: y1 },
                &self.brush,
                width,
                &self.round,
            );
        }
    }

    pub fn text(&self, s: &str, format: &IDWriteTextFormat, r: D2D_RECT_F, c: Color) {
        if s.is_empty() || r.right <= r.left {
            return;
        }
        let wide: Vec<u16> = s.encode_utf16().collect();
        unsafe {
            self.brush.SetColor(&c);
            self.rt.DrawText(&wide, format, &r, &self.brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
        }
    }

    /// Ancho que ocupa `s` con ese formato (para chips y para el modo centrado).
    pub fn measure(&self, s: &str, format: &IDWriteTextFormat) -> f32 {
        let wide: Vec<u16> = s.encode_utf16().collect();
        unsafe {
            let Ok(layout) = self.dwrite.CreateTextLayout(&wide, format, 4096.0, 256.0) else { return 0.0 };
            let mut m = DWRITE_TEXT_METRICS::default();
            if layout.GetMetrics(&mut m).is_err() {
                return 0.0;
            }
            m.widthIncludingTrailingWhitespace
        }
    }

    pub fn bitmap(&self, bmp: &ID2D1Bitmap, r: D2D_RECT_F, opacity: f32) {
        unsafe {
            self.rt.DrawBitmap(bmp, Some(&r), opacity, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None);
        }
    }

    /// Degradado lineal vertical/horizontal entre dos puntos. `stops`: (posición 0..1, color).
    pub fn gradient(&self, x0: f32, y0: f32, x1: f32, y1: f32, stops: &[(f32, Color)]) -> Option<ID2D1LinearGradientBrush> {
        unsafe {
            let list: Vec<D2D1_GRADIENT_STOP> = stops.iter().map(|&(position, color)| D2D1_GRADIENT_STOP { position, color }).collect();
            let coll = self.rt.CreateGradientStopCollection(&list, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP).ok()?;
            self.rt
                .CreateLinearGradientBrush(
                    &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                        startPoint: D2D_POINT_2F { X: x0, Y: y0 },
                        endPoint: D2D_POINT_2F { X: x1, Y: y1 },
                    },
                    None,
                    &coll,
                )
                .ok()
        }
    }

    pub fn fill_round_with(&self, r: D2D_RECT_F, radius: f32, brush: &ID2D1LinearGradientBrush) {
        unsafe {
            self.rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: radius, radiusY: radius }, brush);
        }
    }

    pub fn stroke_round_with(&self, r: D2D_RECT_F, radius: f32, brush: &ID2D1LinearGradientBrush, width: f32) {
        unsafe {
            self.rt.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: radius, radiusY: radius }, brush, width, None);
        }
    }

    /// Superficie de vidrio: tinte, reflejo superior, resplandor inferior y borde especular con degradado.
    /// Todo estático: se dibuja solo cuando la barra se repinta.
    pub fn glass(&self, r: D2D_RECT_F, radius: f32, tint: Color, rim: Color, sheen: f32) {
        self.fill_round(r, radius, tint);
        let (top, bottom) = (r.top, r.bottom);
        if sheen > 0.0 {
            // Reflejo: luz que entra por arriba y se apaga antes de la mitad.
            if let Some(b) = self.gradient(0.0, top, 0.0, bottom, &[
                (0.0, rgba(0xffffff, 0.16 * sheen / 0.2)),
                (0.45, rgba(0xffffff, 0.03 * sheen / 0.2)),
                (0.46, rgba(0xffffff, 0.0)),
                (0.85, rgba(0xffffff, 0.0)),
                (1.0, rgba(0xffffff, 0.05 * sheen / 0.2)),
            ]) {
                self.fill_round_with(r, radius, &b);
            }
        }
        if rim.a > 0.0 {
            // Borde especular: brillante arriba, tenue a los costados, un poco de luz abajo (como un lente).
            if let Some(b) = self.gradient(0.0, top, 0.0, bottom, &[
                (0.0, with_alpha(rim, 1.9)),
                (0.35, with_alpha(rim, 0.55)),
                (0.7, with_alpha(rim, 0.35)),
                (1.0, with_alpha(rim, 1.1)),
            ]) {
                self.stroke_round_with(inset(r, 0.5), radius - 0.5, &b, 1.0);
            }
        }
    }

    /// Rellena un rectángulo redondeado con una imagen estirada (fondo desenfocado de la carátula).
    pub fn fill_round_bitmap(&self, bmp: &ID2D1Bitmap, r: D2D_RECT_F, radius: f32, opacity: f32) {
        unsafe {
            let size = bmp.GetSize();
            if size.width <= 0.0 || size.height <= 0.0 {
                return;
            }
            let Ok(brush) = self.rt.CreateBitmapBrush(
                bmp,
                Some(&D2D1_BITMAP_BRUSH_PROPERTIES {
                    extendModeX: D2D1_EXTEND_MODE_CLAMP,
                    extendModeY: D2D1_EXTEND_MODE_CLAMP,
                    interpolationMode: D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                }),
                None,
            ) else {
                return;
            };
            // La imagen cubre la tarjeta (como `object-fit: cover`).
            let sx = (r.right - r.left) / size.width;
            let sy = (r.bottom - r.top) / size.height;
            let s = sx.max(sy);
            let dx = r.left + ((r.right - r.left) - size.width * s) / 2.0;
            let dy = r.top + ((r.bottom - r.top) - size.height * s) / 2.0;
            brush.SetTransform(&Matrix3x2 { M11: s, M12: 0.0, M21: 0.0, M22: s, M31: dx, M32: dy });
            brush.SetOpacity(opacity);
            self.rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: radius, radiusY: radius }, &brush);
        }
    }

    /// HICON -> bitmap de Direct2D. El HICON lo libera quien llama.
    pub fn bitmap_from_icon(&self, icon: HICON) -> Result<ID2D1Bitmap> {
        unsafe {
            let wb = self.wic.CreateBitmapFromHICON(icon)?;
            let conv = self.wic.CreateFormatConverter()?;
            conv.Initialize(&wb, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeMedianCut)?;
            self.rt.CreateBitmapFromWicBitmap(&conv, None)
        }
    }

    /// Píxeles BGRA premultiplicados -> bitmap.
    pub fn bitmap_from_pixels(&self, w: u32, h: u32, pixels: &[u8]) -> Result<ID2D1Bitmap> {
        unsafe {
            self.rt.CreateBitmap(
                D2D_SIZE_U { width: w, height: h },
                Some(pixels.as_ptr() as *const _),
                w * 4,
                &D2D1_BITMAP_PROPERTIES {
                    pixelFormat: D2D1_PIXEL_FORMAT {
                        format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                    },
                    dpiX: 96.0,
                    dpiY: 96.0,
                },
            )
        }
    }

    /// Imagen de disco reducida a `max` px de lado (botón de Inicio personalizado).
    pub fn bitmap_from_file(&self, path: &str, max: u32) -> Option<ID2D1Bitmap> {
        let pixels = decode_file(&self.wic, path, max)?;
        self.bitmap_from_pixels(pixels.0, pixels.1, &pixels.2).ok()
    }

    /// Recrea el render target (p. ej. si Direct2D lo invalida).
    pub fn reset(&mut self) -> Result<()> {
        unsafe {
            self.rt = create_rt(&self.factory)?;
            self.brush = self.rt.CreateSolidColorBrush(&rgba(0xffffff, 1.0), None)?;
        }
        Ok(())
    }
}

fn create_rt(factory: &ID2D1Factory) -> Result<ID2D1DCRenderTarget> {
    unsafe {
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0,
            dpiY: 96.0,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let rt = factory.CreateDCRenderTarget(&props)?;
        rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        Ok(rt)
    }
}

/// Escala una fuente WIC a `w`x`h` y devuelve sus píxeles BGRA premultiplicados.
fn source_to_pixels(wic: &IWICImagingFactory, source: &IWICBitmapSource, w: u32, h: u32) -> Option<Vec<u8>> {
    unsafe {
        let scaler = wic.CreateBitmapScaler().ok()?;
        scaler.Initialize(source, w, h, WICBitmapInterpolationModeFant).ok()?;
        let conv = wic.CreateFormatConverter().ok()?;
        conv.Initialize(&scaler, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeMedianCut)
            .ok()?;
        let mut pixels = vec![0u8; (w * h * 4) as usize];
        conv.CopyPixels(std::ptr::null(), w * 4, &mut pixels).ok()?;
        Some(pixels)
    }
}

fn fit(sw: u32, sh: u32, max: u32) -> (u32, u32) {
    if sw == 0 || sh == 0 {
        return (max, max);
    }
    let s = (max as f32 / sw.max(sh) as f32).min(1.0);
    (((sw as f32 * s).round() as u32).max(1), ((sh as f32 * s).round() as u32).max(1))
}

pub fn decode_file(wic: &IWICImagingFactory, path: &str, max: u32) -> Option<(u32, u32, Vec<u8>)> {
    let wpath = crate::apps::wide(path);
    unsafe {
        let decoder = wic
            .CreateDecoderFromFilename(
                PCWSTR(wpath.as_ptr()),
                None,
                windows::Win32::Foundation::GENERIC_READ,
                WICDecodeMetadataCacheOnLoad,
            )
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let (mut sw, mut sh) = (0u32, 0u32);
        frame.GetSize(&mut sw, &mut sh).ok()?;
        let (w, h) = fit(sw, sh, max);
        let source: IWICBitmapSource = windows::core::Interface::cast(&frame).ok()?;
        source_to_pixels(wic, &source, w, h).map(|p| (w, h, p))
    }
}

/// Decodifica una imagen en memoria (carátula de la música) a dos tamaños: `big` px y una miniatura para el fondo
/// "desenfocado" (una imagen diminuta estirada con filtro lineal se ve borrosa sin costo).
pub fn decode_memory(wic: &IWICImagingFactory, bytes: &[u8], big: u32, tiny: u32) -> Option<[(u32, u32, Vec<u8>); 2]> {
    unsafe {
        let stream = wic.CreateStream().ok()?;
        stream.InitializeFromMemory(bytes).ok()?;
        let decoder = wic.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnLoad).ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let source: IWICBitmapSource = windows::core::Interface::cast(&frame).ok()?;
        let a = source_to_pixels(wic, &source, big, big)?;
        let b = source_to_pixels(wic, &source, tiny, tiny)?;
        Some([(big, big, a), (tiny, tiny, b)])
    }
}

fn has_family(dwrite: &IDWriteFactory, name: PCWSTR) -> bool {
    unsafe {
        let mut coll: Option<IDWriteFontCollection> = None;
        if dwrite.GetSystemFontCollection(&mut coll, false).is_err() {
            return false;
        }
        let Some(coll) = coll else { return false };
        let mut index = 0u32;
        let mut exists = BOOL(0);
        coll.FindFamilyName(name, &mut index, &mut exists).is_ok() && exists.as_bool()
    }
}
