/// Refined Windows 11 Obsidian/Slate dark palette & DPI-aware layout tokens.

pub const BG_BASE: u32 = 0xFF0D1117;        // Deep obsidian canvas
pub const BG_CHROME: u32 = 0xFF121822;      // Top toolbar & status bar
pub const BG_SURFACE: u32 = 0xFF161D29;     // Cards, sidebar, table panel
pub const BG_SURFACE_ALT: u32 = 0xFF1A2332; // Alternating zebra table row
pub const BG_ELEVATED: u32 = 0xFF1F2A3C;    // Hover surface, inputs, pills
pub const BG_SELECTED: u32 = 0xFF213654;    // Active selected row / active tab
pub const BG_GROUP: u32 = 0xFF131A26;       // Nested treemap directory frame
pub const BG_GROUP_HEADER: u32 = 0xFF1B2536;
pub const BG_TOOLTIP: u32 = 0xF2101622;     // Frosted floating HUD tooltip

pub const BORDER_SUBTLE: u32 = 0xFF243044;
pub const BORDER_STRONG: u32 = 0xFF344560;
pub const BORDER_FOCUS: u32 = 0xFF38BDF8;

pub const TEXT_PRIMARY: u32 = 0xFFF1F5F9;
pub const TEXT_SECONDARY: u32 = 0xFF94A3B8;
pub const TEXT_MUTED: u32 = 0xFF64748B;
pub const TEXT_ON_TILE: u32 = 0xFFFFFFFF;
pub const TEXT_SHADOW: u32 = 0x99000000;

pub const ACCENT_PRIMARY: u32 = 0xFF38BDF8; // Luminous sky cyan
pub const ACCENT_SUCCESS: u32 = 0xFF10B981;
pub const ACCENT_WARNING: u32 = 0xFFF59E0B;
pub const ACCENT_DANGER: u32 = 0xFFF43F5E;

pub const CAPTION_RGB: u32 = 0x121822;      // Matches BG_CHROME seamlessly
pub const CAPTION_TEXT_RGB: u32 = 0xF1F5F9;

/// Scales a logical dip measurement by the window's DPI factor (`dpi / 96.0`).
#[inline]
pub fn dp(val: f32, scale: f32) -> f32 {
    (val * scale).round()
}

/// Blends ARGB color toward black (`t` in 0..1 where 0 = black, 1 = original) while preserving alpha.
#[inline]
pub fn dim_color(argb: u32, factor: f32) -> u32 {
    let a = (argb >> 24) & 0xFF;
    let r = (((argb >> 16) & 0xFF) as f32 * factor).clamp(0.0, 255.0) as u32;
    let g = (((argb >> 8) & 0xFF) as f32 * factor).clamp(0.0, 255.0) as u32;
    let b = ((argb & 0xFF) as f32 * factor).clamp(0.0, 255.0) as u32;
    (a << 24) | (r << 16) | (g << 8) | b
}

/// Lightens ARGB color toward white (`amount` in 0..1).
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
