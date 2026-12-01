use super::line_field::LineField;
use super::primitives::icon_button;
use crate::theme::{sz, Theme};
use gpui::prelude::*;
use gpui::*;

pub struct LinkEditorPopoverProps<FApply, FUnlink, FClose>
where
    FApply: Fn(&mut App) + 'static + Clone,
    FUnlink: Fn(&mut App) + 'static + Clone,
    FClose: Fn(&mut App) + 'static + Clone,
{
    pub label_field: Entity<LineField>,
    pub url_field: Entity<LineField>,
    pub on_apply: FApply,
    pub on_unlink: FUnlink,
    pub on_close: FClose,
    pub top_offset: Pixels,
    pub window_width: Pixels,
}

const LINK_PANEL_MAX_W: f32 = 380.0;
const LINK_PANEL_RIGHT: f32 = 24.0;
const LINK_PANEL_LEFT_GAP: f32 = 8.0;

pub fn link_panel_width(window_width: Pixels) -> Pixels {
    let room = window_width - px(LINK_PANEL_RIGHT + LINK_PANEL_LEFT_GAP);
    room.min(px(LINK_PANEL_MAX_W)).max(px(0.0))
}

/// Compact floating popover for editing a Markdown link's label and URL in
/// WYSIWYG mode (`Ctrl+K` or right-click → Edit Link).
pub fn render_link_editor_popover<FApply, FUnlink, FClose>(
    props: LinkEditorPopoverProps<FApply, FUnlink, FClose>,
    theme: &Theme,
) -> impl IntoElement
where
    FApply: Fn(&mut App) + 'static + Clone,
    FUnlink: Fn(&mut App) + 'static + Clone,
    FClose: Fn(&mut App) + 'static + Clone,
{
    let on_apply = props.on_apply;
    let on_unlink = props.on_unlink;
    let on_close = props.on_close;
    let label_field = props.label_field.clone();
    let url_field = props.url_field.clone();

    let input_box = |id: &'static str| {
        div()
            .id(id)
            .flex()
            .items_center()
            .h(px(28.0))
            .px(px(8.0))
            .flex_1()
            .min_w_0()
            .rounded(sz::R_MD)
            .bg(theme.bg_input)
            .border_1()
            .border_color(theme.border_subtle)
    };

    div()
        .id("link-editor-popover")
        .absolute()
        .top(props.top_offset)
        .right(px(LINK_PANEL_RIGHT))
        .w(link_panel_width(props.window_width))
        .flex()
        .flex_col()
        .gap(px(6.0))
        .p(px(10.0))
        .rounded(sz::R_LG)
        .bg(theme.menu_bg)
        .border_1()
        .border_color(theme.border_surface)
        .shadow_lg()
        .text_size(px(12.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_key_down(move |event, window, cx| {
            let modifiers = event.keystroke.modifiers;
            if event.keystroke.key != "tab"
                || modifiers.control
                || modifiers.alt
                || modifiers.platform
            {
                return;
            }
            let next = if label_field.read(cx).is_focused(window) {
                &url_field
            } else if url_field.read(cx).is_focused(window) {
                &label_field
            } else {
                return;
            };
            next.update(cx, |field, cx| field.focus_from_user(window, cx));
            window.prevent_default();
            cx.stop_propagation();
        })
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text_muted)
                        .child("Edit Link"),
                )
                .child({
                    let close = on_close.clone();
                    icon_button(
                        "link-editor-close",
                        "x",
                        "Close (Escape)",
                        false,
                        theme,
                        move |_, _, cx| close(cx),
                    )
                }),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .w(px(36.0))
                        .text_xs()
                        .text_color(theme.text_muted)
                        .child("Text"),
                )
                .child(
                    input_box("link-label-box")
                        .child(div().flex_1().min_w_0().child(props.label_field)),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .w(px(36.0))
                        .text_xs()
                        .text_color(theme.text_muted)
                        .child("URL"),
                )
                .child(
                    input_box("link-url-box")
                        .child(div().flex_1().min_w_0().child(props.url_field)),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .pt(px(2.0))
                .child({
                    let unlink = on_unlink.clone();
                    div()
                        .id("link-editor-unlink")
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(sz::R_MD)
                        .text_xs()
                        .text_color(theme.text_muted)
                        .hover(|s| s.bg(theme.bg_hover).text_color(theme.text_primary))
                        .cursor_pointer()
                        .child("Remove link")
                        .on_click(move |_, _, cx| unlink(cx))
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child({
                            let close = on_close.clone();
                            div()
                                .id("link-editor-cancel")
                                .px(px(8.0))
                                .py(px(4.0))
                                .rounded(sz::R_MD)
                                .text_xs()
                                .text_color(theme.text_muted)
                                .hover(|s| s.bg(theme.bg_hover).text_color(theme.text_primary))
                                .cursor_pointer()
                                .child("Cancel")
                                .on_click(move |_, _, cx| close(cx))
                        })
                        .child({
                            let apply = on_apply.clone();
                            div()
                                .id("link-editor-apply")
                                .px(px(10.0))
                                .py(px(4.0))
                                .rounded(sz::R_MD)
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .bg(theme.row_active)
                                .text_color(theme.text_strong)
                                .hover(|s| s.bg(theme.bg_hover))
                                .cursor_pointer()
                                .child("Apply")
                                .on_click(move |_, _, cx| apply(cx))
                        }),
                ),
        )
}
