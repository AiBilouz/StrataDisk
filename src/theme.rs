/// Warm Architectural Paper & Terracotta Ink palette + DPI-aware layout tokens.

pub const BG_BASE: u32 = 0xFFF5F1E8;        // Warm alabaster drafting canvas
pub const BG_CHROME: u32 = 0xFFEDE7DC;      // Warm stone toolbar & status bar
pub const BG_NAV: u32 = 0xFFF1ECE2;         // Quiet breadcrumb & tab strip
pub const BG_SURFACE: u32 = 0xFFFDFBF7;     // Crisp vellum cards, sidebar, table panels
pub const BG_SURFACE_ALT: u32 = 0xFFF7F3EA; // Subtle warm alternating table row
pub const BG_ELEVATED: u32 = 0xFFECE6DA;    // Hover surface & quiet inputs
pub const BG_SELECTED: u32 = 0xFFE6DDD0;    // Calm warm sand active row / tab
pub const BG_GROUP: u32 = 0xFFEBE5D9;       // Nested treemap directory frame
pub const BG_GROUP_HEADER: u32 = 0xFFE3DCCE;
pub const BG_TOOLTIP: u32 = 0xFAFAF7F2;     // Crisp opaque floating popover card

pub const BORDER_SUBTLE: u32 = 0xFFDDD6C8;  // Quiet ~9% ink hairline
pub const BORDER_STRONG: u32 = 0xFFC5BCB0;
pub const BORDER_FOCUS: u32 = 0xFFC2410C;   // Terracotta focus ring

pub const TEXT_PRIMARY: u32 = 0xFF1C1917;   // Warm charcoal ink
pub const TEXT_SECONDARY: u32 = 0xFF57534E; // Warm stone secondary ink
pub const TEXT_MUTED: u32 = 0xFF78716C;     // Quiet drafting graphite
pub const TEXT_ON_TILE: u32 = 0xFFFDFBF7;   // Crisp ivory on mineral treemap tiles
pub const TEXT_SHADOW: u32 = 0x521C1917;    // Soft ink legibility shadow

pub const ACCENT_PRIMARY: u32 = 0xFFC2410C; // Burnt terracotta architectural accent
pub const ACCENT_SUCCESS: u32 = 0xFF2F6F4E; // Forest sage
pub const ACCENT_WARNING: u32 = 0xFFB45309; // Warm ochre
pub const ACCENT_DANGER: u32 = 0xFFB91C1C;  // Deep vermilion

pub const CAPTION_RGB: u32 = 0xEDE7DC;      // Matches BG_CHROME seamlessly
pub const CAPTION_TEXT_RGB: u32 = 0x1C1917;

/// Scales a logical dip measurement by the window's DPI factor (`dpi / 96.0`).
#[inline]
pub fn dp(val: f32, scale: f32) -> f32 {
    (val * scale).round()
}

/// Blends ARGB color toward warm paper (`factor` in 0..1) or darker tone while preserving alpha.
#[inline]
pub fn dim_color(argb: u32, factor: f32) -> u32 {
    let a = (argb >> 24) & 0xFF;
    let r = (((argb >> 16) & 0xFF) as f32 * factor).clamp(0.0, 255.0) as u32;
    let g = (((argb >> 8) & 0xFF) as f32 * factor).clamp(0.0, 255.0) as u32;
    let b = ((argb & 0xFF) as f32 * factor).clamp(0.0, 255.0) as u32;
    (a << 24) | (r << 16) | (g << 8) | b
}

/// Blends ARGB color toward warm paper (`#F5F1E8`) so dimmed non-matching tiles recede cleanly on light canvas.
#[inline]
pub fn fade_to_paper(argb: u32, amount: f32) -> u32 {
    let a = (argb >> 24) & 0xFF;
    let r = ((argb >> 16) & 0xFF) as f32;
    let g = ((argb >> 8) & 0xFF) as f32;
    let b = (argb & 0xFF) as f32;
    let nr = (r + (235.0 - r) * amount).clamp(0.0, 255.0) as u32;
    let ng = (g + (230.0 - g) * amount).clamp(0.0, 255.0) as u32;
    let nb = (b + (220.0 - b) * amount).clamp(0.0, 255.0) as u32;
    (a << 24) | (nr << 16) | (ng << 8) | nb
}

/// Lightens ARGB color toward white (`amount` in 0..1).
#[allow(dead_code)]
#[inline]
pub fn lighten_color(argb: u32, amount: f32) -> u32 {
    let a = (argb >> 24) & 0xFF;
    let r = ((argb >> 16) & 0xFF) as f32;
    let g = ((argb >> 8) & 0xFF) as f32;
    let b = (argb & 0xFF) as f32;
    let nr = (r + (255.0 - r) * amount).clamp(0.0, 255.0) as u32;
    let ng = (g + (255.0 - g) * amount).clamp(0.0, 255.0) as u32;
    let nb = (b + (255.0 - b) * amount).clamp(0.0, 255.0) as u32;
    (a << 24) | (nr << 16) | (ng << 8) | nb
}

/// Replaces the alpha channel of an ARGB color.
#[inline]
pub fn with_alpha(argb: u32, alpha: u8) -> u32 {
    ((alpha as u32) << 24) | (argb & 0x00FF_FFFF)
}
