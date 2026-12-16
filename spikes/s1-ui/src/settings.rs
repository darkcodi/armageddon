//! The Settings window, on gpui-component's `Settings` (its own sidebar of
//! pages, then the page): Appearance and General, enough to see whether the library's grouped
//! rows, switches and dropdowns can be made to look like frame
//! `settings-autonomy`.

use gpui::{App, IntoElement, ParentElement as _, SharedString, Styled as _, px};
use gpui_component::group_box::GroupBoxVariant;
use gpui_component::setting::{SettingField, SettingGroup, SettingItem, SettingPage, Settings};
use gpui_component::{ActiveTheme as _, Theme, ThemeMode, v_flex};

pub fn page(cx: &App) -> impl IntoElement {
    let appearance = SettingPage::new("Appearance").default_open(true).group(
        SettingGroup::new().title("Theme").items([
            SettingItem::new(
                "Appearance",
                SettingField::dropdown(
                    vec![
                        ("light".into(), "Light".into()),
                        ("dark".into(), "Dark".into()),
                    ],
                    |cx: &App| -> SharedString {
                        if Theme::global(cx).mode.is_dark() {
                            "dark"
                        } else {
                            "light"
                        }
                        .into()
                    },
                    |value: SharedString, cx: &mut App| {
                        let mode = if value == "dark" {
                            ThemeMode::Dark
                        } else {
                            ThemeMode::Light
                        };
                        Theme::change(mode, None, cx);
                    },
                ),
            )
            .description("Follows the system until you choose"),
            SettingItem::new(
                "Reduce motion",
                SettingField::switch(|_: &App| false, |_: bool, _: &mut App| {}),
            )
            .description("Rings and spinners stay still"),
        ]),
    );
    let general = SettingPage::new("General").group(SettingGroup::new().title("Start").items([
        SettingItem::new(
            "Open at login",
            SettingField::switch(|_: &App| true, |_: bool, _: &mut App| {}),
        ),
        SettingItem::new(
            "Data folder",
            SettingField::input(
                |_: &App| -> SharedString { "~/.local/share/armageddon".into() },
                |_: SharedString, _: &mut App| {},
            ),
        ),
    ]));

    v_flex()
        .size_full()
        .bg(cx.theme().background)
        .child(
            Settings::new("settings")
                .sidebar_width(px(240.))
                .with_group_variant(GroupBoxVariant::Fill)
                .pages([appearance, general]),
        )
        .text_color(cx.theme().foreground)
}
