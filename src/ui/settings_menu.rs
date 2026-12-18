use super::menu::MenuItem;
use super::primitives::render_icon;
use crate::theme::{sz, Theme, ThemeMode};
use gpui::prelude::*;
use gpui::*;

pub fn render_settings_button<FTogOpen>(
    is_open: bool,
    update_available: bool,
    on_toggle_open: FTogOpen,
    theme: &Theme,
) -> impl IntoElement
where
    FTogOpen: Fn(&mut App) + 'static + Clone,
{
    let tog = on_toggle_open.clone();

    div()
        .id("toolbar-settings-gear")
        .relative()
        .flex()
        .items_center()
        .justify_center()
        .w(sz::BTN)
        .h(sz::TB_TILE_H)
        .rounded(sz::R_MD)
        .cursor_pointer()
        .bg(if is_open {
            theme.border_subtle
        } else {
            rgba(0x00000000)
        })
        .text_color(if is_open {
            theme.text_strong
        } else {
            theme.text_muted
        })
        .hover(|h| h.bg(theme.tile_hover).text_color(theme.text_hi))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, _, cx| tog(cx))
        .child(render_icon(
            "settings",
            16.0,
            if is_open {
                theme.text_strong
            } else {
                theme.text_muted
            },
        ))
        .when(update_available, |s| {
            s.child(
                div()
                    .absolute()
                    .top(px(4.0))
                    .right(px(4.0))
                    .w(px(7.0))
                    .h(px(7.0))
                    .rounded_full()
                    .bg(rgb(0x3b82f6)),
            )
        })
}

#[allow(clippy::too_many_arguments)]
pub fn build_settings_menu_items(
    current_theme: ThemeMode,
    base_font_size: f32,
    on_set_theme: impl Fn(ThemeMode, &mut App) + 'static + Clone,
    on_set_font_size: impl Fn(f32, &mut App) + 'static + Clone,
    on_open_help: impl Fn(&mut App) + 'static + Clone,
    on_open_about: impl Fn(&mut App) + 'static + Clone,
    check_for_updates: bool,
    on_toggle_update_checks: impl Fn(&mut App) + 'static + Clone,
    on_check_now: impl Fn(&mut App) + 'static + Clone,
    reopen_tabs: bool,
    on_toggle_reopen_tabs: impl Fn(&mut App) + 'static + Clone,
) -> Vec<MenuItem> {
    let t_dark = on_set_theme.clone();
    let t_light = on_set_theme.clone();
    let t_sys = on_set_theme.clone();

    let font_sizes: &[(f32, &str)] = &[
        (13.0, "13 px"),
        (14.0, "14 px"),
        (15.0, "15 px"),
        (16.0, "16 px"),
        (17.0, "17 px (Default)"),
        (18.0, "18 px"),
        (19.0, "19 px"),
        (20.0, "20 px"),
        (22.0, "22 px"),
        (24.0, "24 px"),
    ];

    let font_sub_items: Vec<MenuItem> = font_sizes
        .iter()
        .map(|&(size, label)| {
            let is_selected = (base_font_size - size).abs() < 0.5;
            let fs = on_set_font_size.clone();
            MenuItem::radio(label, is_selected, None, move |_, cx| fs(size, cx))
        })
        .collect();

    let current_size_label = format!("{} px", base_font_size as usize);

    vec![
        MenuItem::heading("THEME"),
        MenuItem::radio(
            "Dark",
            current_theme == ThemeMode::YaruDark,
            None,
            move |_, cx| t_dark(ThemeMode::YaruDark, cx),
        ),
        MenuItem::radio(
            "Light",
            current_theme == ThemeMode::YaruLight,
            None,
            move |_, cx| t_light(ThemeMode::YaruLight, cx),
        ),
        MenuItem::radio(
            "System",
            current_theme == ThemeMode::System,
            None,
            move |_, cx| t_sys(ThemeMode::System, cx),
        ),
        MenuItem::divider(),
        MenuItem {
            label: "Font size".into(),
            icon: None,
            shortcut: None,
            kind: super::menu::MenuItemKind::Submenu(font_sub_items),
            disabled: false,
            hint: Some(current_size_label.into()),
            detail: None,
            action: std::sync::Arc::new(|_, _| {}),
        },
        MenuItem::divider(),
        MenuItem::action("Check for updates now", None, None, {
            let c = on_check_now.clone();
            move |_, cx| c(cx)
        }),
        MenuItem::check("Check automatically", check_for_updates, None, {
            let t = on_toggle_update_checks.clone();
            move |_, cx| t(cx)
        }),
        MenuItem::divider(),
        MenuItem::check("Reopen notes on startup", reopen_tabs, None, {
            let t = on_toggle_reopen_tabs.clone();
            move |_, cx| t(cx)
        }),
        MenuItem::divider(),
        MenuItem::action("Help & shortcuts", None, Some("F1"), {
            let h = on_open_help.clone();
            move |_, cx| h(cx)
        }),
        MenuItem::action("About LiteMark", None, None, {
            let a = on_open_about.clone();
            move |_, cx| a(cx)
        }),
    ]
}

/// Puts the speed test's items just above "Help & shortcuts".
pub fn insert_speed_test_items(
    items: &mut Vec<MenuItem>,
    overlay_on: bool,
    on_run: impl Fn(&mut App) + 'static,
    on_toggle_overlay: impl Fn(&mut App) + 'static,
) {
    let at = items
        .iter()
        .position(|item| item.label.as_ref() == "Help & shortcuts")
        .unwrap_or(items.len());
    let speed = [
        MenuItem::action("Run speed test", None, None, move |_, cx| on_run(cx)),
        MenuItem::check("Show speed overlay", overlay_on, None, move |_, cx| {
            on_toggle_overlay(cx)
        }),
        MenuItem::divider(),
    ];
    items.splice(at..at, speed);
}

#[cfg(test)]
mod tests {
    use super::build_settings_menu_items;
    use crate::theme::ThemeMode;
    use crate::ui::MenuItemKind;

    #[test]
    fn test_font_size_options_and_selection() {
        let items = build_settings_menu_items(
            ThemeMode::YaruDark,
            17.0,
            |_, _| {},
            |_, _| {},
            |_| {},
            |_| {},
            true,
            |_| {},
            |_| {},
            true,
            |_| {},
        );

        let font_item = items
            .iter()
            .find(|i| i.label == "Font size")
            .expect("Font size menu item exists");
        assert_eq!(
            font_item.hint.as_ref().map(|hint| hint.as_ref()),
            Some("17 px")
        );

        if let MenuItemKind::Submenu(sub) = &font_item.kind {
            let labels: Vec<&str> = sub.iter().map(|s| s.label.as_ref()).collect();
            assert_eq!(
                labels,
                vec![
                    "13 px",
                    "14 px",
                    "15 px",
                    "16 px",
                    "17 px (Default)",
                    "18 px",
                    "19 px",
                    "20 px",
                    "22 px",
                    "24 px"
                ]
            );

            // 17 px should be checked
            let checked_17 = sub.iter().find(|s| s.label == "17 px (Default)").unwrap();
            assert!(matches!(checked_17.kind, MenuItemKind::Radio(true)));

            // 15 px should not be checked
            let checked_15 = sub.iter().find(|s| s.label == "15 px").unwrap();
            assert!(matches!(checked_15.kind, MenuItemKind::Radio(false)));
        } else {
            panic!("Expected submenu for Font size");
        }
    }

    #[test]
    fn update_check_item_reflects_the_setting() {
        for enabled in [true, false] {
            let items = build_settings_menu_items(
                ThemeMode::YaruDark,
                17.0,
                |_, _| {},
                |_, _| {},
                |_| {},
                |_| {},
                enabled,
                |_| {},
                |_| {},
                !enabled,
                |_| {},
            );
            let item = items
                .iter()
                .find(|i| i.label == "Check automatically")
                .expect("item exists");
            assert!(matches!(item.kind, MenuItemKind::Check(c) if c == enabled));
            let reopen = items
                .iter()
                .find(|i| i.label == "Reopen notes on startup")
                .expect("reopen item exists");
            assert!(matches!(reopen.kind, MenuItemKind::Check(c) if c != enabled));
        }
    }
}
