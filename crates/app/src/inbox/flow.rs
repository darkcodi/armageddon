//! Text laid out at the width it is given, as a browser lays out a paragraph: words a space
//! apart, wrapping at the spaces, and a word wider than the line broken inside itself, so every
//! character shows (I1). Inline code and your @handle have their own size, padding and corners
//! (`.msg.mine code`, `.mention`), which GPUI's text runs can't.
//!
//! It is laid out while the layout is measured, so it knows its lines then: a long message folds
//! at the lines it draws and says how many, with no frame's delay.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{
    App, AvailableSpace, Bounds, ContentMask, CursorStyle, DispatchPhase, Element, ElementId,
    GlobalElementId, Hitbox, HitboxBehavior, Hsla, InspectorElementId, LayoutId, Length,
    MouseButton, MouseUpEvent, Pixels, ShapedLine, SharedString, Style, TextAlign, Window, fill,
    linear_color_stop, linear_gradient, point, px, relative, size,
};

use crate::inbox::look::{lines, run};
use crate::inbox::markdown::{Block, Look, Piece};
use crate::ui::line_height;

/// What "Show all N lines" does: shows the whole message.
pub type Unfold = Rc<dyn Fn(&mut Window, &mut App)>;

/// A long message folds past this many drawn lines.
pub const FOLD_LINES: usize = 6;
/// How much of a folded message shows: `.fade`'s max-height, less the 2 px above a message's
/// text that `.fade` holds as its paragraph's margin.
pub const FOLD_HEIGHT: f32 = 118.;
const FADE: f32 = 48.;
const LINK_GAP: f32 = 8.;
const LINK_LINE: f32 = 16.;
const LINK_SIZE: f32 = 12.;
const BLOCK_GAP: f32 = 8.;
/// A code block (GitLab's): mono 12/20, 12 in and 8 down.
const CODE_SIZE: f32 = 12.;
const CODE_LINE: f32 = 20.;
const CODE_X: f32 = 12.;
const CODE_Y: f32 = 8.;
/// The widest a line is laid out at when asked how wide the text would be.
const UNBOUNDED: f32 = 1.0e7;

/// The colours text is drawn in.
#[derive(Clone, Copy)]
pub struct Colors {
    pub text: Hsla,
    pub you: Hsla,
    pub you_background: Hsla,
    pub code_background: Hsla,
    /// What the fold fades into.
    pub surface: Hsla,
    pub link: Hsla,
}

/// Text in its blocks, laid out at its width.
pub struct Flow {
    inner: Rc<Inner>,
}

struct Inner {
    bare_code: bool,
    blocks: Vec<Block>,
    size: f32,
    colors: Colors,
    /// Folds past FOLD_LINES drawn lines.
    fold: bool,
    unfold: Option<Unfold>,
}

impl Flow {
    /// A numbered diff row or raw source. Preserve spaces, break long tokens
    /// at glyphs, and let the caller paint the row's highlight.
    pub(super) fn verbatim(text: String, colors: Colors) -> Self {
        Self {
            inner: Rc::new(Inner {
                blocks: vec![Block::Code(text)],
                size: CODE_SIZE,
                colors,
                bare_code: true,
                fold: false,
                unfold: None,
            }),
        }
    }

    pub fn new(blocks: Vec<Block>, size: f32, colors: Colors) -> Self {
        Self {
            inner: Rc::new(Inner {
                blocks,
                size,
                colors,
                fold: false,
                bare_code: false,
                unfold: None,
            }),
        }
    }

    /// Folds when it draws more than FOLD_LINES lines, with "Show all N lines" under it.
    pub fn folding(blocks: Vec<Block>, size: f32, colors: Colors, unfold: Option<Unfold>) -> Self {
        Self {
            inner: Rc::new(Inner {
                blocks,
                size,
                colors,
                fold: true,
                bare_code: false,
                unfold,
            }),
        }
    }
}

/// How a piece of text is drawn.
#[derive(Clone, Copy)]
struct Face {
    size: f32,
    line: f32,
    pad_x: f32,
    pad_y: f32,
    background: Option<Hsla>,
    color: Hsla,
    look: Look,
}

/// One drawn piece: its box, relative to the text's origin, and its shaped text.
#[derive(Clone)]
struct Seg {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    face: Face,
    line: ShapedLine,
}

/// A code block's background.
#[derive(Clone, Copy)]
struct Panel {
    y: f32,
    h: f32,
}

/// The text laid out at one width.
#[derive(Clone, Default)]
pub struct Laid {
    width: f32,
    segs: Vec<Seg>,
    panels: Vec<Panel>,
    /// The lines drawn, each wrapped line one.
    rows: usize,
    height: f32,
}

impl Laid {
    /// How far right the text reaches.
    fn extent(&self) -> f32 {
        self.segs.iter().map(|s| s.x + s.w).fold(0., f32::max)
    }
}

impl Inner {
    fn face(&self, look: Look) -> Face {
        let c = &self.colors;
        if look.code {
            let size = self.size.min(13.);
            Face {
                size,
                line: (size * 1.32).round(),
                pad_x: 4.,
                pad_y: 1.,
                background: Some(c.code_background),
                color: c.text,
                look,
            }
        } else if look.you {
            Face {
                size: self.size,
                line: (self.size * 1.21).round(),
                pad_x: 2.,
                pad_y: 0.,
                background: Some(c.you_background),
                color: c.you,
                look,
            }
        } else {
            Face {
                size: self.size,
                line: line_height(self.size),
                pad_x: 0.,
                pad_y: 0.,
                background: None,
                color: c.text,
                look,
            }
        }
    }

    fn code_face(&self) -> Face {
        Face {
            size: CODE_SIZE,
            line: CODE_LINE,
            pad_x: 0.,
            pad_y: 0.,
            background: None,
            color: self.colors.text,
            look: Look {
                code: true,
                ..Look::default()
            },
        }
    }

    fn lay_out(&self, width: f32, window: &Window) -> Laid {
        let mut laid = Laid {
            width,
            ..Laid::default()
        };
        let mut y = 0.;
        for (i, block) in self.blocks.iter().enumerate() {
            if i > 0 {
                y += BLOCK_GAP;
            }
            match block {
                Block::Text(pieces) => {
                    let mut pen = Pen::new(&mut laid, 0., y, line_height(self.size), width);
                    self.text(pieces, &mut pen, window);
                    y = pen.y + pen.row;
                }
                Block::Code(code) => {
                    let top = y;
                    let face = self.code_face();
                    let (x, pad) = if self.bare_code {
                        (0., 0.)
                    } else {
                        (CODE_X, CODE_Y)
                    };
                    let mut pen =
                        Pen::new(&mut laid, x, y + pad, CODE_LINE, (width - 2. * x).max(0.));
                    for (j, l) in code.lines().enumerate() {
                        if j > 0 {
                            pen.newline();
                        }
                        pen.piece(l, &face, window);
                    }
                    let bottom = pen.y + pen.row + pad;
                    if !self.bare_code {
                        laid.panels.push(Panel {
                            y: top,
                            h: bottom - top,
                        });
                    }
                    y = bottom;
                }
            }
        }
        laid.height = y;
        laid
    }

    /// Running text: each line its words, a space apart, wrapping at the spaces.
    fn text(&self, pieces: &[Piece], pen: &mut Pen, window: &Window) {
        let space = shape(window, " ", &self.face(Look::default())).width;
        let space = f32::from(space);
        for (i, words) in lines(pieces).into_iter().enumerate() {
            if i > 0 {
                pen.newline();
            }
            let mut started = false;
            for word in words {
                let parts: Vec<(Face, ShapedLine, &str)> = word
                    .iter()
                    .map(|p| {
                        let face = self.face(p.look);
                        (face, shape(window, &p.text, &face), p.text.as_str())
                    })
                    .collect();
                let w: f32 = parts.iter().map(|(f, l, _)| boxed(l, f)).sum();
                if started {
                    if pen.x + space + w > pen.width {
                        pen.newline();
                    } else {
                        pen.x += space;
                    }
                }
                if pen.x + w <= pen.width {
                    for (face, line, _) in parts {
                        pen.put(line, &face);
                    }
                } else {
                    // Wider than the line: broken inside, as `overflow-wrap: anywhere`.
                    for (face, line, text) in parts {
                        if pen.x + boxed(&line, &face) <= pen.width {
                            pen.put(line, &face);
                        } else {
                            pen.piece(text, &face, window);
                        }
                    }
                }
                started = true;
            }
        }
    }

    /// The text's height, folded when it folds, and whether it does.
    fn shown(&self, laid: &Laid) -> (f32, Option<f32>) {
        if self.fold && laid.rows > FOLD_LINES {
            let clip = laid.height.min(FOLD_HEIGHT);
            (clip + LINK_GAP + LINK_LINE, Some(clip))
        } else {
            (laid.height, None)
        }
    }

    fn link(&self, laid: &Laid, window: &Window) -> ShapedLine {
        let face = Face {
            size: LINK_SIZE,
            line: LINK_LINE,
            pad_x: 0.,
            pad_y: 0.,
            background: None,
            color: self.colors.link,
            look: Look::default(),
        };
        shape(window, &fold_words(laid.rows), &face)
    }
}

/// The words under a folded message: how many lines it draws in all.
pub fn fold_words(rows: usize) -> String {
    format!("Show all {rows} lines")
}

/// A piece's width with its padding.
fn boxed(line: &ShapedLine, face: &Face) -> f32 {
    f32::from(line.width) + 2. * face.pad_x
}

fn shape(window: &Window, text: &str, face: &Face) -> ShapedLine {
    let run = run(text.len(), face.look, face.color);
    window.text_system().shape_line(
        SharedString::from(text.to_owned()),
        px(face.size),
        std::slice::from_ref(&run),
        None,
    )
}

/// Where each glyph starts: its byte and its x, in byte order, then the end.
fn stops(line: &ShapedLine) -> Vec<(usize, f32)> {
    let mut stops: Vec<(usize, f32)> = line
        .runs
        .iter()
        .flat_map(|r| r.glyphs.iter())
        .map(|g| (g.index, f32::from(g.position.x)))
        .collect();
    stops.sort_by_key(|s| s.0);
    stops.dedup_by_key(|s| s.0);
    if stops.first().map(|s| s.0) != Some(0) {
        stops.insert(0, (0, 0.));
    }
    stops.push((line.len, f32::from(line.width)));
    stops
}

/// Lays pieces along lines.
struct Pen<'a> {
    laid: &'a mut Laid,
    left: f32,
    x: f32,
    y: f32,
    row: f32,
    width: f32,
}

impl<'a> Pen<'a> {
    fn new(laid: &'a mut Laid, left: f32, y: f32, row: f32, width: f32) -> Self {
        laid.rows += 1;
        Self {
            laid,
            left,
            x: 0.,
            y,
            row,
            width,
        }
    }

    fn newline(&mut self) {
        self.x = 0.;
        self.y += self.row;
        self.laid.rows += 1;
    }

    fn put(&mut self, line: ShapedLine, face: &Face) {
        let w = boxed(&line, face);
        let h = face.line + 2. * face.pad_y;
        self.laid.segs.push(Seg {
            x: self.left + self.x,
            y: self.y + ((self.row - h) / 2.).round(),
            w,
            h,
            face: *face,
            line,
        });
        self.x += w;
    }

    /// A piece, broken at its glyphs where it is wider than what's left of the line.
    fn piece(&mut self, text: &str, face: &Face, window: &Window) {
        let whole = shape(window, text, face);
        if self.x + boxed(&whole, face) <= self.width {
            self.put(whole, face);
            return;
        }
        let stops = stops(&whole);
        let last = stops.len().saturating_sub(1);
        let pads = 2. * face.pad_x;
        let mut at = 0;
        while at < last {
            let (from, x0) = stops.get(at).copied().unwrap_or_default();
            let room = self.width - self.x - pads;
            if f32::from(whole.width) - x0 <= room {
                let rest = text.get(from..).unwrap_or_default();
                self.put(shape(window, rest, face), face);
                return;
            }
            let mut end = at;
            while end < last && stops.get(end + 1).is_some_and(|s| s.1 - x0 <= room) {
                end += 1;
            }
            if end == at {
                if self.x > 0. {
                    self.newline();
                    continue;
                }
                // Not one glyph fits: one goes anyway, so the line moves on.
                end = at + 1;
            }
            let to = stops.get(end).map_or(text.len(), |s| s.0);
            self.put(
                shape(window, text.get(from..to).unwrap_or_default(), face),
                face,
            );
            if end >= last {
                return;
            }
            self.newline();
            at = end;
        }
    }
}

impl Element for Flow {
    type RequestLayoutState = Rc<RefCell<Option<Laid>>>;
    type PrepaintState = (Option<Hitbox>, Option<ShapedLine>);

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let cache: Rc<RefCell<Option<Laid>>> = Rc::default();
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = Length::Auto;
        let inner = self.inner.clone();
        let kept = cache.clone();
        let id = window.request_measured_layout(style, move |known, available, window, _| {
            let (width, fixed) = match (known.width, available.width) {
                (Some(w), _) | (None, AvailableSpace::Definite(w)) => (f32::from(w), true),
                (None, AvailableSpace::MinContent) => return size(px(0.), px(0.)),
                (None, AvailableSpace::MaxContent) => (UNBOUNDED, false),
            };
            let laid = inner.lay_out(width, window);
            let (height, _) = inner.shown(&laid);
            let width = if fixed { width } else { laid.extent() };
            *kept.borrow_mut() = Some(laid);
            size(px(width), px(height))
        });
        let _ = cx;
        (id, cache)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        cache: &mut Self::RequestLayoutState,
        window: &mut Window,
        _: &mut App,
    ) -> Self::PrepaintState {
        let width = f32::from(bounds.size.width);
        let mut cache = cache.borrow_mut();
        if cache.as_ref().map(|l| l.width) != Some(width) {
            *cache = Some(self.inner.lay_out(width, window));
        }
        let Some(laid) = cache.as_ref() else {
            return (None, None);
        };
        let (_, clip) = self.inner.shown(laid);
        let Some(clip) = clip else {
            return (None, None);
        };
        let link = self.inner.link(laid, window);
        let at = point(bounds.origin.x, bounds.origin.y + px(clip + LINK_GAP));
        let hitbox = self.inner.unfold.is_some().then(|| {
            window.insert_hitbox(
                Bounds::new(at, size(link.width, px(LINK_LINE))),
                HitboxBehavior::Normal,
            )
        });
        (hitbox, Some(link))
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        cache: &mut Self::RequestLayoutState,
        (hitbox, link): &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let cache = cache.borrow();
        let Some(laid) = cache.as_ref() else {
            return;
        };
        let o = bounds.origin;
        let (_, clip) = self.inner.shown(laid);
        let c = self.inner.colors;
        let draw = |window: &mut Window, cx: &mut App| {
            for p in &laid.panels {
                window.paint_quad(
                    fill(
                        Bounds::new(point(o.x, o.y + px(p.y)), size(bounds.size.width, px(p.h))),
                        c.code_background,
                    )
                    .corner_radii(px(8.)),
                );
            }
            for s in &laid.segs {
                let at = point(o.x + px(s.x), o.y + px(s.y));
                if let Some(bg) = s.face.background {
                    window.paint_quad(
                        fill(Bounds::new(at, size(px(s.w), px(s.h))), bg).corner_radii(px(4.)),
                    );
                }
                s.line
                    .paint(
                        point(at.x + px(s.face.pad_x), at.y + px(s.face.pad_y)),
                        px(s.face.line),
                        TextAlign::Left,
                        None,
                        window,
                        cx,
                    )
                    .ok();
            }
        };
        match clip {
            Some(clip) => {
                let shown = Bounds::new(o, size(bounds.size.width, px(clip)));
                window.with_content_mask(Some(ContentMask { bounds: shown }), |window| {
                    draw(window, cx);
                    window.paint_quad(fill(
                        Bounds::new(
                            point(o.x, o.y + px(clip - FADE)),
                            size(bounds.size.width, px(FADE)),
                        ),
                        linear_gradient(
                            180.,
                            linear_color_stop(c.surface.opacity(0.), 0.),
                            linear_color_stop(c.surface, 1.),
                        ),
                    ));
                });
                if let Some(link) = link {
                    link.paint(
                        point(o.x, o.y + px(clip + LINK_GAP)),
                        px(LINK_LINE),
                        TextAlign::Left,
                        None,
                        window,
                        cx,
                    )
                    .ok();
                }
                if let (Some(hitbox), Some(unfold)) = (hitbox.clone(), self.inner.unfold.clone()) {
                    window.set_cursor_style(CursorStyle::PointingHand, &hitbox);
                    window.on_mouse_event(move |e: &MouseUpEvent, phase, window, cx| {
                        if phase == DispatchPhase::Bubble
                            && e.button == MouseButton::Left
                            && hitbox.is_hovered(window)
                        {
                            unfold(window, cx);
                        }
                    });
                }
            }
            None => draw(window, cx),
        }
        #[cfg(test)]
        probe::record(bounds, laid, link.as_ref());
    }
}

/// What a test reads of the text drawn: where it is, its lines, the fold's words, and how far
/// right its pieces reach.
#[cfg(test)]
pub mod probe {
    use std::cell::RefCell;

    use gpui::{Bounds, Pixels, ShapedLine, px};

    use super::Laid;

    #[derive(Clone, Debug)]
    pub struct Drawn {
        pub bounds: Bounds<Pixels>,
        pub rows: usize,
        pub link: Option<String>,
        /// The rightmost edge any piece reaches, in the window.
        pub right: Pixels,
        /// The pieces' text, in the order drawn.
        pub text: String,
    }

    thread_local! {
        static DRAWN: RefCell<Vec<Drawn>> = const { RefCell::new(Vec::new()) };
    }

    pub(super) fn record(bounds: Bounds<Pixels>, laid: &Laid, link: Option<&ShapedLine>) {
        let right = bounds.origin.x + px(laid.extent());
        let text = laid.segs.iter().map(|s| s.line.text.as_ref()).collect();
        DRAWN.with(|d| {
            d.borrow_mut().push(Drawn {
                bounds,
                rows: laid.rows,
                link: link.map(|l| l.text.to_string()),
                right,
                text,
            });
        });
    }

    /// What was drawn since the last call.
    pub fn take() -> Vec<Drawn> {
        DRAWN.with(|d| std::mem::take(&mut *d.borrow_mut()))
    }
}
