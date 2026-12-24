//! Dragging the sidebar's edge.
use super::*;

impl Harness {
    /// Where the page's title is drawn.
    fn title(&mut self) -> Pos2 {
        let texts = self.frame(vec![]);
        texts
            .into_iter()
            .find(|(s, p)| s == "Investigate" && p.y < 68.)
            .map(|(_, p)| p)
            .expect("title")
    }
}

fn harness() -> Harness {
    let h = Harness::new(state());
    assert_eq!(h.live.screen, Chat(5));
    h
}

#[test]
fn dragging_the_edge_widens_the_sidebar_and_moves_the_page() {
    let mut h = harness();
    let before = h.title();
    h.drag(pos2(SIDE, 400.), pos2(360., 400.));
    assert_eq!(h.live.side, 360.);
    assert!(!h.live.small);
    assert_eq!(h.title().x - before.x, 360. - SIDE);
    // The rows stay inside the wider sidebar.
    let texts = h.frame(vec![]);
    let row = texts.iter().find(|(s, p)| s == "Investigate" && p.y > 68.);
    assert!(row.is_some_and(|(_, p)| p.x < 360.), "{texts:?}");
}

#[test]
fn the_sidebar_stays_between_its_limits_and_leaves_room_for_the_page() {
    let mut h = harness();
    h.drag(pos2(SIDE, 400.), pos2(900., 400.));
    assert_eq!(h.live.side_width(h.size.x), SIDE_MAX);
    h.drag(pos2(SIDE_MAX, 400.), pos2(SIDE_MIN - 20., 400.));
    assert!(!h.live.small);
    assert_eq!(h.live.side_width(h.size.x), SIDE_MIN);
    // A narrow window keeps the page readable beside a wide sidebar.
    h.live.side = SIDE_MAX;
    assert_eq!(h.live.side_width(960.), 960. - PAGE_MIN);
}

#[test]
fn dragging_far_left_keeps_only_icons_and_back_out_shows_names() {
    let mut h = harness();
    h.drag(pos2(SIDE, 400.), pos2(90., 400.));
    assert!(h.live.small);
    assert_eq!(h.live.side_width(h.size.x), SIDE_SMALL);
    h.drag(pos2(SIDE_SMALL, 400.), pos2(300., 400.));
    assert!(!h.live.small);
    assert_eq!(h.live.side_width(h.size.x), 300.);
}

#[test]
fn a_double_click_on_the_edge_brings_back_the_usual_width() {
    let mut h = harness();
    h.drag(pos2(SIDE, 400.), pos2(380., 400.));
    assert_eq!(h.live.side, 380.);
    let edge = pos2(380., 400.);
    h.click(edge);
    h.click(edge);
    assert_eq!(h.live.side, SIDE);
}

#[test]
fn clicking_beside_the_edge_does_not_resize() {
    let mut h = harness();
    h.click(pos2(SIDE + 40., 400.));
    h.click(pos2(SIDE - 40., 600.));
    assert_eq!(h.live.side, SIDE);
    assert!(!h.live.small);
}
