use gpui::*;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ThemeMode {
    #[default]
    YaruDark,
    YaruLight,
    System,
}

impl ThemeMode {
    pub fn resolved_is_dark(&self, appearance: WindowAppearance) -> bool {
        match self {
            ThemeMode::YaruDark => true,
            ThemeMode::YaruLight => false,
            ThemeMode::System => matches!(
                appearance,
                WindowAppearance::Dark | WindowAppearance::VibrantDark
            ),
        }
    }
}

pub mod sz {
    use gpui::{px, Pixels};
    pub const TITLE_BAR: Pixels = px(40.);
    pub const TAB_H: Pixels = px(32.);
    pub const PLUS: Pixels = px(28.);
    pub const BTN: Pixels = px(32.);
    pub const TB_TILE_H: Pixels = px(28.); // title-bar tiles, y 6–34
    pub const WC_W: Pixels = px(36.);
    pub const WC_H: Pixels = px(28.);
    pub const TOOLBAR: Pixels = px(40.);
    pub const STATUS: Pixels = px(28.);
    pub const SIDEBAR_W: Pixels = px(304.);
    pub const SIDEBAR_MIN_W: Pixels = px(170.);
    pub const ROW_H: Pixels = px(32.);
    pub const R_SM: Pixels = px(4.);
    pub const R_MD: Pixels = px(6.);
    pub const R_LG: Pixels = px(8.);
    /// Short side of a table hover control.
    pub const TABLE_PILL: Pixels = px(24.);
    /// Grip dot.
    pub const TABLE_DOT: Pixels = px(3.);
    /// 1px hairline for table rules and table hover chrome.
    pub const STROKE: Pixels = px(1.);
    /// Longest bar of the alignment mark.
    pub const TABLE_BAR_LG: Pixels = px(10.);
    /// Middle bar of the alignment mark.
    pub const TABLE_BAR_MD: Pixels = px(8.);
    /// Shortest bar of the alignment mark.
    pub const TABLE_BAR_SM: Pixels = px(6.);
    /// Arm length of the hover plus.
    pub const TABLE_PLUS_ARM: Pixels = px(10.);
    /// Side inset of the alignment mark inside its slot.
    pub const TABLE_ICON_PAD: Pixels = px(5.);
    /// Narrowest a hover control slot may shrink to before the pill overlaps
    /// the table instead.
    pub const TABLE_MIN_SLOT: Pixels = px(16.);
    /// Space between a table and its hover controls.
    pub const TABLE_GAP: Pixels = px(6.);
    /// Closest a table hover control sits to the edge of the editor.
    pub const TABLE_EDGE: Pixels = px(4.);
    /// Gap between a table control's highlight and the pill edge.
    pub const TABLE_BTN_INSET: Pixels = px(3.);
    pub const MEASURE_FALLBACK: Pixels = px(672.);
}

#[derive(Debug, Clone, Copy)]
pub struct Theme {
    /// The colours below are the dark set. In System mode this follows the
    /// window's appearance.
    pub is_dark: bool,
    pub bg_editor: Rgba,
    pub bg_header: Rgba,
    pub bg_toolbar: Rgba,
    pub bg_sidebar: Rgba,
    pub bg_sidebar_header: Rgba,
    pub bg_surface: Rgba,
    pub bg_modal: Rgba,
    pub bg_modal_header: Rgba,
    pub bg_input: Rgba,
    pub bg_hover: Rgba,
    pub bg_active: Rgba,
    pub border_primary: Rgba,
    pub border_subtle: Rgba,
    pub border_surface: Rgba,
    pub text_primary: Rgba,
    pub text_muted: Rgba,
    pub selection_bg: Rgba,
    pub close_hover: Rgba,
    pub text_hi: Rgba,
    pub text_strong: Rgba,
    pub text_faint: Rgba,
    pub row_text: Rgba,
    pub row_active: Rgba,
    /// Current-heading highlight in the outline card (stronger than a row).
    pub outline_current: Rgba,
    pub row_hover: Rgba,
    /// Hovered row in the outline card: clearly visible on `menu_bg`,
    /// less prominent than `outline_current` so the two never look alike.
    pub outline_hover: Rgba,
    /// Rows in a Shift/Ctrl+A multi-selection: a cool tint that reads apart
    /// from the neutral open-note highlight in both themes.
    pub row_multi: Rgba,
    pub row_multi_border: Rgba,
    pub tile_hover: Rgba,
    pub menu_bg: Rgba,
    pub wc_glyph: Rgba,
    pub h1: Rgba,
    pub h2: Rgba,
    pub code_text: Rgba,
    pub placeholder: Rgba,
    pub menu_text: Rgba,
    pub menu_shortcut: Rgba,
    pub menu_disabled: Rgba,
    /// Text on a `text_hi`-filled button (the prompt modal's primary choice).
    pub on_primary: Rgba,
    /// Note icon on the open-note row in the sidebar.
    pub row_icon_active: Rgba,
    /// Shortcut text on the highlighted menu row.
    pub menu_shortcut_active: Rgba,
    /// Inset rows inside modals (the shortcuts list).
    pub bg_inset: Rgba,
    /// Fenced code blocks and unchecked task boxes in the editor.
    pub bg_code: Rgba,
    /// Inline `==highlight==` background tint in WYSIWYG mode.
    pub highlight_bg: Rgba,
    /// Hover fill for header-bar buttons (window controls, new tab, settings).
    pub header_hover: Rgba,
    /// Hint chip text in menus (e.g. the current font size).
    pub menu_hint: Rgba,
    /// Table grid, code fence, rule and gutter lines in the editor.
    pub border_block: Rgba,
    /// Code block colours, one per `markdown::highlight::TokenKind`, in its
    /// order (keyword, type, function, string, number, comment, constant,
    /// property, tag).
    pub syntax: [Rgba; 9],
}

/// Code colours on the dark theme's code background, in `TokenKind` order:
/// keyword, type, function, string, number, comment, constant, property, tag.
pub const SYNTAX_DARK: [u32; 9] = [
    0xc586c0, 0x4ec9b0, 0xdcdcaa, 0xce9178, 0xb5cea8, 0x6a9955, 0x569cd6, 0x9cdcfe, 0x569cd6,
];
/// The same for the light theme's code background.
pub const SYNTAX_LIGHT: [u32; 9] = [
    0xaf00db, 0x267f99, 0x795e26, 0xa31515, 0x098658, 0x008000, 0x0000ff, 0x001080, 0x800000,
];

impl Theme {
    pub fn resolve(mode: ThemeMode, appearance: WindowAppearance) -> Self {
        if mode.resolved_is_dark(appearance) {
            Self {
                is_dark: true,
                bg_editor: rgb(0x1e1e1e),
                bg_header: rgb(0x181818),
                bg_toolbar: rgb(0x242424),
                bg_sidebar: rgb(0x1a1a1a),
                bg_sidebar_header: rgb(0x1a1a1a),
                bg_surface: rgb(0x292929),
                bg_modal: rgb(0x222222),
                bg_modal_header: rgb(0x1c1c1c),
                bg_input: rgb(0x212121),
                bg_hover: rgba(0xffffff0f), // 6%
                bg_active: rgba(0xffffff26),
                border_primary: rgb(0x2e2e2e),
                border_subtle: rgb(0x333333),
                border_surface: rgb(0x383838),
                text_primary: rgb(0xd4d4d4),
                text_muted: rgb(0x9a9a9a),
                selection_bg: rgba(0xffffff2e),
                close_hover: rgb(0xcf2b35),
                text_hi: rgb(0xe6e6e6),
                text_strong: rgb(0xffffff),
                text_faint: rgb(0x7c7c7c),
                row_text: rgb(0xa8a8a8),
                row_active: rgb(0x2c2c2c),
                outline_current: rgb(0x454545),
                row_hover: rgb(0x242424),
                outline_hover: rgb(0x333333),
                row_multi: rgb(0x1f2a36),
                row_multi_border: rgb(0x34506b),
                tile_hover: rgb(0x2a2a2a),
                menu_bg: rgb(0x262626),
                wc_glyph: rgb(0xb0b0b0),
                h1: rgb(0xe8e8e8),
                h2: rgb(0xe2e2e2),
                code_text: rgb(0xdcdcdc),
                placeholder: rgb(0x8a8a8a),
                menu_text: rgb(0xc8c8c8),
                menu_shortcut: rgb(0x8e8e8e),
                menu_disabled: rgb(0x6e6e6e),
                on_primary: rgb(0x121212),
                row_icon_active: rgb(0xc8c8c8),
                menu_shortcut_active: rgb(0xb4b4b4),
                bg_inset: rgb(0x191919),
                bg_code: rgb(0x292929),
                highlight_bg: rgba(0xeab30847),
                header_hover: rgb(0x2a2a2a),
                menu_hint: rgb(0x6e6e6e),
                border_block: rgb(0x4a4a4a),
                syntax: SYNTAX_DARK.map(rgb),
            }
        } else {
            Self {
                is_dark: false,
                bg_editor: rgb(0xf7f7f5),
                bg_header: rgb(0xdcdcda),
                bg_toolbar: rgb(0xefefed),
                bg_sidebar: rgb(0xe8e8e6),
                bg_sidebar_header: rgb(0xe8e8e6),
                bg_surface: rgb(0xf7f7f5),
                bg_modal: rgb(0xf7f7f5),
                bg_modal_header: rgb(0xebebe9),
                bg_input: rgb(0xfbfbfa),
                bg_hover: rgba(0x0000000d),
                bg_active: rgba(0x0000001a),
                border_primary: rgb(0xcacaca),
                border_subtle: rgb(0xd8d8d8),
                border_surface: rgb(0xcacaca),
                text_primary: rgb(0x2e2e2e),
                text_muted: rgb(0x5e5e5e),
                selection_bg: rgba(0x0000002e),
                close_hover: rgb(0xcf2b35),
                text_hi: rgb(0x262626),
                text_strong: rgb(0x1f1f1f),
                text_faint: rgb(0x666666),
                row_text: rgb(0x3d3d3d),
                row_active: rgb(0xd3d3d0),
                outline_current: rgb(0xcfcecb),
                row_hover: rgb(0xdedddb),
                outline_hover: rgb(0xe0dfdb),
                row_multi: rgb(0xe1edf8),
                row_multi_border: rgb(0xa9c6e4),
                tile_hover: rgb(0xdedddb),
                menu_bg: rgb(0xfcfcfb),
                wc_glyph: rgb(0x4a4a4a),
                h1: rgb(0x1f1f1f),
                h2: rgb(0x262626),
                code_text: rgb(0x2e2e2e),
                placeholder: rgb(0x666666),
                menu_text: rgb(0x383838),
                menu_shortcut: rgb(0x6e6e6e),
                menu_disabled: rgb(0xa8a8a8),
                on_primary: rgb(0xf4f4f4),
                row_icon_active: rgb(0x383838),
                menu_shortcut_active: rgb(0x555555),
                bg_inset: rgb(0xebebe9),
                bg_code: rgb(0xe6e6e3),
                highlight_bg: rgba(0xfef08a99),
                header_hover: rgb(0xcbcbc9),
                menu_hint: rgb(0x707070),
                border_block: rgb(0xb0b0b0),
                syntax: SYNTAX_LIGHT.map(rgb),
            }
        }
    }

    pub const FONT_PROSE: &'static str = "Ubuntu";
    pub const FONT_MONO: &'static str = "Ubuntu Mono";
}

/// Sidebar width for a window: the full width when there is room, shrinking
/// on narrow windows so the editor keeps at least ~55% of the space.
pub fn sidebar_width(window_width: Pixels) -> Pixels {
    (window_width * 0.45).clamp(sz::SIDEBAR_MIN_W, sz::SIDEBAR_W)
}

#[cfg(test)]
mod sidebar_width_tests {
    use super::{sidebar_width, sz};
    use gpui::px;

    #[test]
    fn sidebar_width_shrinks_with_window_within_bounds() {
        assert_eq!(sidebar_width(px(1600.0)), sz::SIDEBAR_W);
        assert_eq!(sidebar_width(px(300.0)), sz::SIDEBAR_MIN_W);
        let mid = sidebar_width(px(480.0));
        assert!(mid > sz::SIDEBAR_MIN_W && mid < sz::SIDEBAR_W);
    }
}

#[cfg(test)]
mod dark_tests {
    use super::{Theme, ThemeMode};
    use gpui::WindowAppearance;

    #[test]
    fn system_mode_follows_the_window() {
        let dark = |mode, appearance| Theme::resolve(mode, appearance).is_dark;
        assert!(dark(ThemeMode::System, WindowAppearance::Dark));
        assert!(!dark(ThemeMode::System, WindowAppearance::Light));
        assert!(dark(ThemeMode::YaruDark, WindowAppearance::Light));
        assert!(!dark(ThemeMode::YaruLight, WindowAppearance::Dark));
    }
}
