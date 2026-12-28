use std::ffi::c_void;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::ptr::{null, null_mut};

use crate::win32::{
    to_wide, to_wide_no_null, BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject,
    GdipAddPathArc, GdipClosePathFigure, GdipCreateFont, GdipCreateFontFamilyFromName,
    GdipCreateFromHDC, GdipCreateLineBrushFromRect, GdipCreatePath, GdipCreatePen1,
    GdipCreateSolidFill, GdipCreateStringFormat, GdipDeleteBrush, GdipDeleteFont,
    GdipDeleteFontFamily, GdipDeleteGraphics, GdipDeletePath, GdipDeletePen,
    GdipDeleteStringFormat, GdipDrawEllipse, GdipDrawLine, GdipDrawPath, GdipDrawRectangle,
    GdipDrawString, GdipFillEllipse, GdipFillPath, GdipFillRectangle, GdipGraphicsClear,
    GdipMeasureString, GdipResetClip, GdipSetClipRect, GdipSetPixelOffsetMode,
    GdipSetSmoothingMode, GdipSetStringFormatAlign, GdipSetStringFormatFlags,
    GdipSetStringFormatLineAlign, GdipSetStringFormatTrimming, GdipSetTextRenderingHint,
    GdiplusShutdown, GdiplusStartup, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    COMBINE_MODE_REPLACE, DIB_RGB_COLORS, FILL_MODE_ALTERNATE, FONT_STYLE_BOLD,
    FONT_STYLE_REGULAR, GdiplusStartupInput, HBITMAP, HDC, HGDIOBJ, LINEAR_GRADIENT_HORIZONTAL,
    LINEAR_GRADIENT_VERTICAL, PIXEL_OFFSET_HIGH_QUALITY, RectF, SMOOTHING_MODE_ANTI_ALIAS,
    SRCCOPY, STRING_ALIGNMENT_CENTER, STRING_ALIGNMENT_FAR, STRING_ALIGNMENT_NEAR,
    STRING_FORMAT_FLAGS_NO_WRAP, STRING_TRIMMING_ELLIPSIS_CHARACTER,
    STRING_TRIMMING_ELLIPSIS_PATH, TEXT_RENDERING_CLEAR_TYPE, UNIT_PIXEL, WRAP_MODE_TILE_FLIP_XY,
};

/// RAII lifetime guard for GDI+ initialization.
pub struct GdiPlusGuard {
    token: usize,
}

impl GdiPlusGuard {
    pub fn init() -> Option<Self> {
        let input = GdiplusStartupInput {
            GdiplusVersion: 1,
            DebugEventCallback: null(),
            SuppressBackgroundThread: 0,
            SuppressExternalCodecs: 0,
        };
        let mut token = 0usize;
        let status = unsafe { GdiplusStartup(&mut token, &input, null_mut()) };
        if status == 0 {
            Some(Self { token })
        } else {
            None
        }
    }
}

impl Drop for GdiPlusGuard {
    fn drop(&mut self) {
        unsafe {
            GdiplusShutdown(self.token);
        }
    }
}

/// Owned 32-bit BGRA top-down offscreen DIB surface for flicker-free rendering & retained caching.
pub struct Surface {
    pub hdc: HDC,
    bitmap: HBITMAP,
    old_bitmap: HGDIOBJ,
    bits: *mut u8,
    pub width: i32,
    pub height: i32,
}

impl Surface {
    pub fn new() -> Self {
        Self {
            hdc: null_mut(),
            bitmap: null_mut(),
            old_bitmap: null_mut(),
            bits: null_mut(),
            width: 0,
            height: 0,
        }
    }

    pub fn ensure_size(&mut self, ref_hdc: HDC, width: i32, height: i32) -> bool {
        let w = width.max(1);
        let h = height.max(1);
        if self.width == w && self.height == h && !self.hdc.is_null() {
            return false;
        }
        self.destroy();

        unsafe {
            let mem_dc = CreateCompatibleDC(ref_hdc);
            if mem_dc.is_null() {
                return false;
            }
            let mut bmi = BITMAPINFO::default();
            bmi.bmiHeader = BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            };
            let mut bits: *mut c_void = null_mut();
            let bmp = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if bmp.is_null() || bits.is_null() {
                DeleteDC(mem_dc);
                return false;
            }
            let old = SelectObject(mem_dc, bmp);
            self.hdc = mem_dc;
            self.bitmap = bmp;
            self.old_bitmap = old;
            self.bits = bits as *mut u8;
            self.width = w;
            self.height = h;
        }
        true
    }

    pub fn blit_to(&self, dst_hdc: HDC, dst_x: i32, dst_y: i32) {
        if self.hdc.is_null() || self.width <= 0 || self.height <= 0 {
            return;
        }
        unsafe {
            BitBlt(
                dst_hdc,
                dst_x,
                dst_y,
                self.width,
                self.height,
                self.hdc,
                0,
                0,
                SRCCOPY,
            );
        }
    }

    /// Writes the exact rendered 32-bit BGRA surface pixels to a standard uncompressed 24-bit `.bmp` file.
    pub fn save_bmp(&self, path: &str) -> std::io::Result<()> {
        if self.bits.is_null() || self.width <= 0 || self.height <= 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "surface not initialized",
            ));
        }
        let w = self.width as usize;
        let h = self.height as usize;
        let row_bytes_out = (w * 3 + 3) & !3;
        let pixel_data_size = (row_bytes_out * h) as u32;
        let file_size = 54u32 + pixel_data_size;

        let file = File::create(path)?;
        let mut out = BufWriter::new(file);

        // BITMAPFILEHEADER (14 bytes)
        out.write_all(b"BM")?;
        out.write_all(&file_size.to_le_bytes())?;
        out.write_all(&0u32.to_le_bytes())?;
        out.write_all(&54u32.to_le_bytes())?;

        // BITMAPINFOHEADER (40 bytes)
        out.write_all(&40u32.to_le_bytes())?;
        out.write_all(&(self.width).to_le_bytes())?;
        out.write_all(&(self.height).to_le_bytes())?; // positive = bottom-up standard BMP
        out.write_all(&1u16.to_le_bytes())?;
        out.write_all(&24u16.to_le_bytes())?;
        out.write_all(&0u32.to_le_bytes())?;
        out.write_all(&pixel_data_size.to_le_bytes())?;
        out.write_all(&2835i32.to_le_bytes())?;
        out.write_all(&2835i32.to_le_bytes())?;
        out.write_all(&0u32.to_le_bytes())?;
        out.write_all(&0u32.to_le_bytes())?;

        let src = unsafe { std::slice::from_raw_parts(self.bits, w * h * 4) };
        let mut row = vec![0u8; row_bytes_out];
        for y in (0..h).rev() {
            let src_row = &src[y * w * 4..(y + 1) * w * 4];
            for x in 0..w {
                row[x * 3] = src_row[x * 4];
                row[x * 3 + 1] = src_row[x * 4 + 1];
                row[x * 3 + 2] = src_row[x * 4 + 2];
            }
            out.write_all(&row)?;
        }
        out.flush()
    }

    fn destroy(&mut self) {
        unsafe {
            if !self.hdc.is_null() {
                if !self.old_bitmap.is_null() {
                    SelectObject(self.hdc, self.old_bitmap);
                }
                if !self.bitmap.is_null() {
                    DeleteObject(self.bitmap);
                }
                DeleteDC(self.hdc);
            }
        }
        self.hdc = null_mut();
        self.bitmap = null_mut();
        self.old_bitmap = null_mut();
        self.bits = null_mut();
        self.width = 0;
        self.height = 0;
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        self.destroy();
    }
}

/// Pre-built DPI-scaled GDI+ font & string format cache.
pub struct FontCache {
    scale: f32,
    ui_family: *mut c_void,
    mono_family: *mut c_void,
    pub hero: *mut c_void,
    pub title: *mut c_void,
    pub heading: *mut c_void,
    pub body: *mut c_void,
    pub body_bold: *mut c_void,
    pub small: *mut c_void,
    pub small_bold: *mut c_void,
    pub tiny: *mut c_void,
    pub mono: *mut c_void,
    pub mono_bold: *mut c_void,
    pub fmt_left_mid: *mut c_void,
    pub fmt_right_mid: *mut c_void,
    pub fmt_center_mid: *mut c_void,
    pub fmt_left_top: *mut c_void,
    pub fmt_path_mid: *mut c_void,
}

impl FontCache {
    pub fn new(scale: f32) -> Self {
        let ui_family = create_family(&["Segoe UI", "Tahoma", "Arial"]);
        let mono_family = create_family(&["Cascadia Mono", "Consolas", "Courier New"]);

        let hero = create_font(ui_family, 22.0 * scale, FONT_STYLE_BOLD);
        let title = create_font(ui_family, 15.0 * scale, FONT_STYLE_BOLD);
        let heading = create_font(ui_family, 13.0 * scale, FONT_STYLE_BOLD);
        let body = create_font(ui_family, 12.5 * scale, FONT_STYLE_REGULAR);
        let body_bold = create_font(ui_family, 12.5 * scale, FONT_STYLE_BOLD);
        let small = create_font(ui_family, 11.2 * scale, FONT_STYLE_REGULAR);
        let small_bold = create_font(ui_family, 11.2 * scale, FONT_STYLE_BOLD);
        let tiny = create_font(ui_family, 10.2 * scale, FONT_STYLE_REGULAR);
        let mono = create_font(mono_family, 12.0 * scale, FONT_STYLE_REGULAR);
        let mono_bold = create_font(ui_family, 12.5 * scale, FONT_STYLE_BOLD);

        let fmt_left_mid = create_format(
            STRING_ALIGNMENT_NEAR,
            STRING_ALIGNMENT_CENTER,
            STRING_TRIMMING_ELLIPSIS_CHARACTER,
        );
        let fmt_right_mid = create_format(
            STRING_ALIGNMENT_FAR,
            STRING_ALIGNMENT_CENTER,
            STRING_TRIMMING_ELLIPSIS_CHARACTER,
        );
        let fmt_center_mid = create_format(
            STRING_ALIGNMENT_CENTER,
            STRING_ALIGNMENT_CENTER,
            STRING_TRIMMING_ELLIPSIS_CHARACTER,
        );
        let fmt_left_top = create_format(
            STRING_ALIGNMENT_NEAR,
            STRING_ALIGNMENT_NEAR,
            STRING_TRIMMING_ELLIPSIS_CHARACTER,
        );
        let fmt_path_mid = create_format(
            STRING_ALIGNMENT_NEAR,
            STRING_ALIGNMENT_CENTER,
            STRING_TRIMMING_ELLIPSIS_PATH,
        );

        Self {
            scale,
            ui_family,
            mono_family,
            hero,
            title,
            heading,
            body,
            body_bold,
            small,
            small_bold,
            tiny,
            mono,
            mono_bold,
            fmt_left_mid,
            fmt_right_mid,
            fmt_center_mid,
            fmt_left_top,
            fmt_path_mid,
        }
    }

    pub fn ensure_scale(&mut self, scale: f32) {
        if (self.scale - scale).abs() > 0.01 {
            *self = Self::new(scale);
        }
    }
}

impl Drop for FontCache {
    fn drop(&mut self) {
        unsafe {
            for f in [
                self.hero,
                self.title,
                self.heading,
                self.body,
                self.body_bold,
                self.small,
                self.small_bold,
                self.tiny,
                self.mono,
                self.mono_bold,
            ] {
                if !f.is_null() {
                    GdipDeleteFont(f);
                }
            }
            for fmt in [
                self.fmt_left_mid,
                self.fmt_right_mid,
                self.fmt_center_mid,
                self.fmt_left_top,
                self.fmt_path_mid,
            ] {
                if !fmt.is_null() {
                    GdipDeleteStringFormat(fmt);
                }
            }
            if !self.ui_family.is_null() {
                GdipDeleteFontFamily(self.ui_family);
            }
            if !self.mono_family.is_null() {
                GdipDeleteFontFamily(self.mono_family);
            }
        }
    }
}

fn create_family(names: &[&str]) -> *mut c_void {
    for name in names {
        let w = to_wide(name);
        let mut fam = null_mut();
        let rc = unsafe { GdipCreateFontFamilyFromName(w.as_ptr(), null_mut(), &mut fam) };
        if rc == 0 && !fam.is_null() {
            return fam;
        }
    }
    null_mut()
}

fn create_font(family: *mut c_void, px: f32, style: i32) -> *mut c_void {
    let mut font = null_mut();
    if !family.is_null() {
        unsafe {
            GdipCreateFont(family, px.max(8.0), style, UNIT_PIXEL, &mut font);
        }
    }
    font
}

fn create_format(align: i32, line_align: i32, trimming: i32) -> *mut c_void {
    let mut fmt = null_mut();
    unsafe {
        if GdipCreateStringFormat(STRING_FORMAT_FLAGS_NO_WRAP, 0, &mut fmt) == 0 && !fmt.is_null() {
            GdipSetStringFormatAlign(fmt, align);
            GdipSetStringFormatLineAlign(fmt, line_align);
            GdipSetStringFormatTrimming(fmt, trimming);
            GdipSetStringFormatFlags(fmt, STRING_FORMAT_FLAGS_NO_WRAP);
        }
    }
    fmt
}

/// High-level anti-aliased GDI+ vector & typography canvas bound to an `HDC`.
pub struct Canvas {
    g: *mut c_void,
}

impl Canvas {
    pub fn from_hdc(hdc: HDC) -> Option<Self> {
        let mut g = null_mut();
        let rc = unsafe { GdipCreateFromHDC(hdc, &mut g) };
        if rc != 0 || g.is_null() {
            return None;
        }
        unsafe {
            GdipSetSmoothingMode(g, SMOOTHING_MODE_ANTI_ALIAS);
            GdipSetTextRenderingHint(g, TEXT_RENDERING_CLEAR_TYPE);
            GdipSetPixelOffsetMode(g, PIXEL_OFFSET_HIGH_QUALITY);
        }
        Some(Self { g })
    }

    pub fn clear(&self, argb: u32) {
        unsafe {
            GdipGraphicsClear(self.g, argb);
        }
    }

    pub fn set_clip(&self, rect: RectF) {
        unsafe {
            GdipSetClipRect(
                self.g,
                rect.x,
                rect.y,
                rect.width.max(0.0),
                rect.height.max(0.0),
                COMBINE_MODE_REPLACE,
            );
        }
    }

    pub fn reset_clip(&self) {
        unsafe {
            GdipResetClip(self.g);
        }
    }

    pub fn fill_rect(&self, r: RectF, argb: u32) {
        if r.width <= 0.0 || r.height <= 0.0 {
            return;
        }
        unsafe {
            let mut brush = null_mut();
            if GdipCreateSolidFill(argb, &mut brush) == 0 && !brush.is_null() {
                GdipFillRectangle(self.g, brush, r.x, r.y, r.width, r.height);
                GdipDeleteBrush(brush);
            }
        }
    }

    pub fn stroke_rect(&self, r: RectF, argb: u32, width: f32) {
        if r.width <= 0.0 || r.height <= 0.0 {
            return;
        }
        unsafe {
            let mut pen = null_mut();
            if GdipCreatePen1(argb, width, UNIT_PIXEL, &mut pen) == 0 && !pen.is_null() {
                GdipDrawRectangle(self.g, pen, r.x, r.y, r.width, r.height);
                GdipDeletePen(pen);
            }
        }
    }

    pub fn fill_gradient_v(&self, r: RectF, top_argb: u32, bot_argb: u32) {
        if r.width < 1.0 || r.height < 1.0 {
            self.fill_rect(r, top_argb);
            return;
        }
        unsafe {
            let mut brush = null_mut();
            let rc = GdipCreateLineBrushFromRect(
                &r,
                top_argb,
                bot_argb,
                LINEAR_GRADIENT_VERTICAL,
                WRAP_MODE_TILE_FLIP_XY,
                &mut brush,
            );
            if rc == 0 && !brush.is_null() {
                GdipFillRectangle(self.g, brush, r.x, r.y, r.width, r.height);
                GdipDeleteBrush(brush);
            } else {
                self.fill_rect(r, top_argb);
            }
        }
    }

    pub fn fill_gradient_h(&self, r: RectF, left_argb: u32, right_argb: u32) {
        if r.width < 1.0 || r.height < 1.0 {
            self.fill_rect(r, left_argb);
            return;
        }
        unsafe {
            let mut brush = null_mut();
            let rc = GdipCreateLineBrushFromRect(
                &r,
                left_argb,
                right_argb,
                LINEAR_GRADIENT_HORIZONTAL,
                WRAP_MODE_TILE_FLIP_XY,
                &mut brush,
            );
            if rc == 0 && !brush.is_null() {
                GdipFillRectangle(self.g, brush, r.x, r.y, r.width, r.height);
                GdipDeleteBrush(brush);
            } else {
                self.fill_rect(r, left_argb);
            }
        }
    }

    pub fn fill_round_rect(&self, r: RectF, radius: f32, argb: u32) {
        if r.width <= 0.0 || r.height <= 0.0 {
            return;
        }
        let rad = radius.min(r.width * 0.5).min(r.height * 0.5);
        if rad < 0.8 {
            self.fill_rect(r, argb);
            return;
        }
        if let Some(path) = build_round_rect_path(r, rad) {
            unsafe {
                let mut brush = null_mut();
                if GdipCreateSolidFill(argb, &mut brush) == 0 && !brush.is_null() {
                    GdipFillPath(self.g, brush, path);
                    GdipDeleteBrush(brush);
                }
                GdipDeletePath(path);
            }
        }
    }

    pub fn fill_round_gradient_v(&self, r: RectF, radius: f32, top_argb: u32, bot_argb: u32) {
        if r.width <= 0.0 || r.height <= 0.0 {
            return;
        }
        let rad = radius.min(r.width * 0.5).min(r.height * 0.5);
        if rad < 0.8 || r.width < 2.0 || r.height < 2.0 {
            self.fill_gradient_v(r, top_argb, bot_argb);
            return;
        }
        if let Some(path) = build_round_rect_path(r, rad) {
            unsafe {
                let mut brush = null_mut();
                let rc = GdipCreateLineBrushFromRect(
                    &r,
                    top_argb,
                    bot_argb,
                    LINEAR_GRADIENT_VERTICAL,
                    WRAP_MODE_TILE_FLIP_XY,
                    &mut brush,
                );
                if rc == 0 && !brush.is_null() {
                    GdipFillPath(self.g, brush, path);
                    GdipDeleteBrush(brush);
                } else {
                    self.fill_round_rect(r, radius, top_argb);
                }
                GdipDeletePath(path);
            }
        }
    }

    pub fn stroke_round_rect(&self, r: RectF, radius: f32, argb: u32, width: f32) {
        if r.width <= 0.0 || r.height <= 0.0 {
            return;
        }
        let rad = radius.min(r.width * 0.5).min(r.height * 0.5);
        if rad < 0.8 {
            self.stroke_rect(r, argb, width);
            return;
        }
        if let Some(path) = build_round_rect_path(r, rad) {
            unsafe {
                let mut pen = null_mut();
                if GdipCreatePen1(argb, width, UNIT_PIXEL, &mut pen) == 0 && !pen.is_null() {
                    GdipDrawPath(self.g, pen, path);
                    GdipDeletePen(pen);
                }
                GdipDeletePath(path);
            }
        }
    }

    pub fn fill_circle(&self, cx: f32, cy: f32, r: f32, argb: u32) {
        unsafe {
            let mut brush = null_mut();
            if GdipCreateSolidFill(argb, &mut brush) == 0 && !brush.is_null() {
                GdipFillEllipse(self.g, brush, cx - r, cy - r, r * 2.0, r * 2.0);
                GdipDeleteBrush(brush);
            }
        }
    }

    pub fn stroke_circle(&self, cx: f32, cy: f32, r: f32, argb: u32, width: f32) {
        unsafe {
            let mut pen = null_mut();
            if GdipCreatePen1(argb, width, UNIT_PIXEL, &mut pen) == 0 && !pen.is_null() {
                GdipDrawEllipse(self.g, pen, cx - r, cy - r, r * 2.0, r * 2.0);
                GdipDeletePen(pen);
            }
        }
    }

    pub fn draw_line(&self, x1: f32, y1: f32, x2: f32, y2: f32, argb: u32, width: f32) {
        unsafe {
            let mut pen = null_mut();
            if GdipCreatePen1(argb, width, UNIT_PIXEL, &mut pen) == 0 && !pen.is_null() {
                GdipDrawLine(self.g, pen, x1, y1, x2, y2);
                GdipDeletePen(pen);
            }
        }
    }

    pub fn draw_text(
        &self,
        text: &str,
        rect: RectF,
        font: *mut c_void,
        fmt: *mut c_void,
        argb: u32,
    ) {
        if text.is_empty() || font.is_null() || rect.width <= 1.0 || rect.height <= 1.0 {
            return;
        }
        let w = to_wide_no_null(text);
        unsafe {
            let mut brush = null_mut();
            if GdipCreateSolidFill(argb, &mut brush) == 0 && !brush.is_null() {
                GdipDrawString(
                    self.g,
                    w.as_ptr(),
                    w.len() as i32,
                    font,
                    &rect,
                    fmt,
                    brush,
                );
                GdipDeleteBrush(brush);
            }
        }
    }

    pub fn measure_text_width(&self, text: &str, font: *mut c_void, fmt: *mut c_void) -> f32 {
        if text.is_empty() || font.is_null() {
            return 0.0;
        }
        let w = to_wide_no_null(text);
        let layout = RectF::new(0.0, 0.0, 4000.0, 200.0);
        let mut bbox = RectF::default();
        let mut fitted = 0i32;
        let mut lines = 0i32;
        unsafe {
            GdipMeasureString(
                self.g,
                w.as_ptr(),
                w.len() as i32,
                font,
                &layout,
                fmt,
                &mut bbox,
                &mut fitted,
                &mut lines,
            );
        }
        bbox.width
    }

    // ---------- Crisp anti-aliased vector UI icons ----------

    pub fn draw_app_logo(&self, x: f32, y: f32, size: f32) {
        let bg = RectF::new(x, y, size, size);
        self.fill_round_gradient_v(bg, size * 0.24, 0xFF1A2438, 0xFF0F1624);
        self.stroke_round_rect(bg, size * 0.24, 0xFF334766, 1.0);

        let p = size * 0.16;
        let g = size * 0.06;
        let inner = size - p * 2.0;
        let lw = inner * 0.56 - g * 0.5;
        let rw = inner - lw - g;
        let lt = inner * 0.62 - g * 0.5;
        let lb = inner - lt - g;
        let rt = inner * 0.44 - g * 0.5;
        let rb = inner - rt - g;
        let rad = (size * 0.08).max(1.5);

        self.fill_round_gradient_v(
            RectF::new(x + p, y + p, lw, lt),
            rad,
            0xFF38BDF8,
            0xFF0284C7,
        );
        self.fill_round_gradient_v(
            RectF::new(x + p + lw + g, y + p, rw, rt),
            rad,
            0xFF8B5CF6,
            0xFF5B34B5,
        );
        self.fill_round_gradient_v(
            RectF::new(x + p, y + p + lt + g, lw, lb),
            rad,
            0xFF10B981,
            0xFF0A7A57,
        );
        self.fill_round_gradient_v(
            RectF::new(x + p + lw + g, y + p + rt + g, rw, rb),
            rad,
            0xFFF59E0B,
            0xFFD97706,
        );
    }

    pub fn draw_folder_icon(&self, x: f32, y: f32, size: f32, color: u32) {
        let tab = RectF::new(x, y + size * 0.12, size * 0.44, size * 0.28);
        let body = RectF::new(x, y + size * 0.26, size, size * 0.64);
        self.fill_round_rect(tab, size * 0.12, color);
        self.fill_round_rect(body, size * 0.14, color);
    }

    pub fn draw_file_icon(&self, x: f32, y: f32, size: f32, color: u32) {
        let body = RectF::new(x + size * 0.14, y + size * 0.08, size * 0.72, size * 0.84);
        self.fill_round_rect(body, size * 0.12, color);
        // Subtle inner document lines
        let lx = x + size * 0.28;
        let rw = size * 0.44;
        self.draw_line(lx, y + size * 0.42, lx + rw, y + size * 0.42, 0x80FFFFFF, 1.2);
        self.draw_line(lx, y + size * 0.62, lx + rw * 0.72, y + size * 0.62, 0x80FFFFFF, 1.2);
    }

    pub fn draw_search_icon(&self, cx: f32, cy: f32, size: f32, color: u32) {
        let r = size * 0.31;
        let ox = cx - size * 0.08;
        let oy = cy - size * 0.08;
        self.stroke_circle(ox, oy, r, color, (size * 0.12).max(1.4));
        let d = r * 0.72;
        self.draw_line(
            ox + d,
            oy + d,
            cx + size * 0.36,
            cy + size * 0.36,
            color,
            (size * 0.13).max(1.5),
        );
    }

    pub fn draw_up_icon(&self, cx: f32, cy: f32, size: f32, color: u32) {
        let w = (size * 0.14).max(1.5);
        let half = size * 0.32;
        self.draw_line(cx, cy - half, cx, cy + half, color, w);
        self.draw_line(cx, cy - half, cx - half * 0.85, cy - half * 0.1, color, w);
        self.draw_line(cx, cy - half, cx + half * 0.85, cy - half * 0.1, color, w);
    }

    pub fn draw_drive_icon(&self, x: f32, y: f32, size: f32, color: u32) {
        let r = RectF::new(x, y + size * 0.18, size, size * 0.64);
        self.stroke_round_rect(r, size * 0.16, color, 1.3);
        self.draw_line(
            x + size * 0.15,
            y + size * 0.56,
            x + size * 0.85,
            y + size * 0.56,
            color,
            1.1,
        );
        self.fill_circle(x + size * 0.74, y + size * 0.69, size * 0.07, color);
    }

    pub fn draw_sort_chevron(&self, cx: f32, cy: f32, size: f32, desc: bool, color: u32) {
        let hw = size * 0.44;
        let hh = size * 0.26;
        let w = (size * 0.16).max(1.4);
        if desc {
            self.draw_line(cx - hw, cy - hh, cx, cy + hh, color, w);
            self.draw_line(cx, cy + hh, cx + hw, cy - hh, color, w);
        } else {
            self.draw_line(cx - hw, cy + hh, cx, cy - hh, color, w);
            self.draw_line(cx, cy - hh, cx + hw, cy + hh, color, w);
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            if !self.g.is_null() {
                GdipDeleteGraphics(self.g);
            }
        }
    }
}

fn build_round_rect_path(r: RectF, rad: f32) -> Option<*mut c_void> {
    let mut path = null_mut();
    let d = rad * 2.0;
    unsafe {
        if GdipCreatePath(FILL_MODE_ALTERNATE, &mut path) != 0 || path.is_null() {
            return None;
        }
        GdipAddPathArc(path, r.x, r.y, d, d, 180.0, 90.0);
        GdipAddPathArc(path, r.right() - d, r.y, d, d, 270.0, 90.0);
        GdipAddPathArc(path, r.right() - d, r.bottom() - d, d, d, 0.0, 90.0);
        GdipAddPathArc(path, r.x, r.bottom() - d, d, d, 90.0, 90.0);
        GdipClosePathFigure(path);
    }
    Some(path)
}
