//! The window's own chrome: how windows open, empty space that moves the window, and on Linux
//! the window controls, drawn only when the compositor leaves decorations to us.

use gpui::{
    App, Bounds, Decorations, InteractiveElement as _, IntoElement, MouseButton, MouseMoveEvent,
    ParentElement as _, Pixels, StatefulInteractiveElement as _, Styled as _, TitlebarOptions,
    Window, WindowBounds, WindowControls, WindowDecorations, WindowOptions, div, point,
    prelude::FluentBuilder as _, px, size,
};
use gpui_component::{ActiveTheme as _, h_flex};

use crate::ui::icon;

/// The app's id: Wayland's app_id and X11's WM_CLASS here, and the name of the `.desktop` file,
/// the icons and the macOS bundle, which `cargo xtask` reads from the same file.
pub const APP_ID: &str = include_str!("../assets/app-id").trim_ascii();

/// Options for a window of `width` × `height`, at least `min`.
pub fn options(title: &str, width: f32, height: f32, min: (f32, f32), cx: &App) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(width), px(height)),
            cx,
        ))),
        window_min_size: Some(size(px(min.0), px(min.1))),
        // macOS: no title strip; the traffic lights sit in the sidebar's top 52 px.
        titlebar: Some(TitlebarOptions {
            title: Some(title.to_string().into()),
            appears_transparent: true,
            traffic_light_position: Some(point(px(20.), px(20.))),
        }),
        // We move the window ourselves from empty space, so AppKit must not treat the top as its
        // own drag region.
        app_owns_titlebar_drag: true,
        // Linux: we draw the frame and the controls when the compositor lets us (frame
        // inbox-linux); where it insists on its own, it draws them.
        window_decorations: Some(WindowDecorations::Client),
        app_id: Some(APP_ID.into()),
        icon: crate::assets::window_icon(),
        ..Default::default()
    }
}

/// Whether this window draws its own controls: Linux, under client-side decorations.
pub fn draws_controls(window: &Window) -> bool {
    cfg!(target_os = "linux")
        && (matches!(window.window_decorations(), Decorations::Client { .. }) || forced_controls())
}

/// Debug builds only: `ARMAGEDDON_DEV_FORCE_CSD=1` draws the controls under server-side
/// decorations too, to compare with frame inbox-linux on a compositor that keeps its own.
fn forced_controls() -> bool {
    cfg!(debug_assertions) && std::env::var("ARMAGEDDON_DEV_FORCE_CSD").as_deref() == Ok("1")
}

/// Minimise, maximise and close as 24 px circles (frame `inbox-linux`), each that the compositor
/// allows (close always). Not tab stops: the compositor's own keys do this.
pub fn window_controls(window: &Window, cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    let control = |(id, name, action): Control| {
        div()
            .id(id)
            .size(px(24.))
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme.secondary)
            .hover(|s| s.bg(theme.secondary_hover))
            .active(|s| s.bg(theme.secondary_active))
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                action(window);
            })
            .child(icon(name, 12, theme.muted_foreground))
    };
    h_flex()
        .gap(px(4.))
        .children(controls(window.window_controls()).into_iter().map(control))
}

/// A drawn control: its id, its icon and what it does.
type Control = (&'static str, &'static str, fn(&mut Window));

/// The controls drawn, in order, of those `allowed`: a compositor that offers no minimise (or
/// maximise) gets no button that does nothing. Close is always there.
fn controls(allowed: WindowControls) -> Vec<Control> {
    let mut drawn: Vec<Control> = Vec::new();
    if allowed.minimize {
        drawn.push(("minimize", "minus", |w| w.minimize_window()));
    }
    if allowed.maximize {
        drawn.push(("maximize", "square", |w| w.zoom_window()));
    }
    drawn.push(("close", "x", |w| w.remove_window()));
    drawn
}

/// Empty space that moves the window: dragging it moves the window, a double click maximises,
/// and on Linux a right click opens the window menu. Put it under the controls in that space.
pub fn drag_area(id: &'static str, window: &mut Window, cx: &mut App) -> gpui::Stateful<gpui::Div> {
    // Set while the left button is down here; the move starts on the first motion, so a double
    // click still reaches us as clicks.
    let pressed = window.use_keyed_state(id, cx, |_, _| false);
    let (down, up, moved) = (pressed.clone(), pressed.clone(), pressed);
    div()
        .id(id)
        .absolute()
        .inset_0()
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            let start = !window.default_prevented();
            down.update(cx, |p, _| *p = start);
        })
        .on_mouse_up(MouseButton::Left, move |_, _, cx| {
            up.update(cx, |p, _| *p = false)
        })
        .on_mouse_move(move |event: &MouseMoveEvent, window, cx| {
            let was = moved.read(cx);
            if *was {
                moved.update(cx, |p, _| *p = false);
                if event.pressed_button == Some(MouseButton::Left) {
                    window.start_window_move();
                }
            }
        })
        .on_click(|event, window, _| {
            if event.click_count() == 2 {
                if cfg!(target_os = "macos") {
                    window.titlebar_double_click();
                } else {
                    window.zoom_window();
                }
            }
        })
        .when(cfg!(target_os = "linux"), |this| {
            this.on_mouse_down(MouseButton::Right, |event, window, _| {
                window.show_window_menu(event.position)
            })
        })
}

/// Below this width the main window goes narrow (DESIGN §Layout).
pub const NARROW_BELOW: Pixels = px(1120.);

#[cfg(test)]
mod tests {
    use super::*;

    /// Under a compositor that offers no minimise or maximise, those buttons aren't drawn.
    #[test]
    fn only_the_controls_the_compositor_allows_are_drawn() {
        let ids = |minimize, maximize| -> Vec<&str> {
            let allowed = WindowControls {
                minimize,
                maximize,
                ..WindowControls::default()
            };
            controls(allowed).into_iter().map(|(id, _, _)| id).collect()
        };
        assert_eq!(ids(true, true), ["minimize", "maximize", "close"]);
        assert_eq!(ids(false, true), ["maximize", "close"]);
        assert_eq!(ids(true, false), ["minimize", "close"]);
        assert_eq!(ids(false, false), ["close"]);
    }

    #[gpui::test]
    fn window_options_attach_app_id_and_icon(cx: &mut gpui::TestAppContext) {
        let opts = cx.update(|cx| options("Armageddon", 1440., 900., (1024., 680.), cx));
        assert_eq!(opts.app_id.as_deref(), Some(APP_ID));
        let icon = opts.icon.expect("window options include the app icon");
        assert_eq!(icon.dimensions(), (128, 128));
    }
}
