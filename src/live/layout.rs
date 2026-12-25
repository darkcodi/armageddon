//! Layout shared by the live pages. The scroll origin moves, the content width
//! is fixed per page and the cursor tracks wrapped text and expanding editors.
use super::*;

pub(super) struct Page<'a> {
    pub ui: &'a mut Ui,
    pub t: &'a Theme,
    pub x: f32,
    pub y: f32,
    pub w: f32,
}

impl Page<'_> {
    pub fn end(&self) -> f32 {
        self.x + self.w
    }

    pub fn heading(&mut self, title: &str, help: &str) {
        label(
            self.ui.painter(),
            self.x,
            self.y + 17.,
            title,
            24.,
            "B",
            self.t.text,
        );
        self.y += 42.;
        if !help.is_empty() {
            self.note(help);
        }
        self.y += 19.;
    }

    pub fn note(&mut self, text: &str) {
        self.y = para(
            self.ui.painter(),
            self.x,
            self.y,
            self.w,
            text,
            15.,
            self.t.muted,
        );
    }

    pub fn subhead(&mut self, title: &str) {
        label(
            self.ui.painter(),
            self.x,
            self.y + 14.,
            title,
            20.,
            "B",
            self.t.text,
        );
        self.y += 46.;
    }

    pub fn rule(&self) {
        self.t.rule(self.ui.painter(), self.x, self.y, self.w);
    }

    pub fn back(&mut self, name: &str) -> bool {
        let click = self
            .t
            .ghost_button(self.ui, self.x, self.y, 34., name, Some(Icon::Back));
        self.y += 53.;
        click
    }

    pub fn action_width(&self, name: &str, glyph: Option<Icon>) -> f32 {
        measure(self.ui.painter(), name, 14., "M") + if glyph.is_none() { 36. } else { 60. }
    }

    pub fn action_at(
        &self,
        right: f32,
        name: &str,
        glyph: Option<Icon>,
        style: ButtonStyle,
    ) -> (bool, f32) {
        let width = self.action_width(name, glyph);
        let left = right - width;
        let clicked = self.t.button(
            self.ui,
            rect(left, self.y, width, BTN_MD),
            name,
            glyph,
            style,
        );
        (clicked, left)
    }

    pub fn action(&self, name: &str, glyph: Option<Icon>, style: ButtonStyle) -> bool {
        self.action_at(self.end(), name, glyph, style).0
    }

    /// Which agents a guideline is for.
    pub fn scope(&mut self, scope: &mut GuidelineScope) {
        let (x, p) = (self.x, self.ui.painter().clone());
        label(&p, x, self.y + 10., "Applies to", 15., "M", self.t.text);
        self.y += 31.;
        let mut left = x;
        for (key, name, flag) in [
            ("scope-lead", "Lead", &mut scope.lead),
            ("scope-subagents", "Subagents", &mut scope.subagents),
            ("scope-sorting-hat", "Sorting Hat", &mut scope.sorting_hat),
        ] {
            left += self.t.checkbox(self.ui, left, self.y, key, name, flag) + 10.;
        }
        self.y += BTN_MD + 22.;
        if scope.is_empty() {
            let hint = "Select at least one role.";
            label(&p, x, self.y - 6., hint, 13., "M", self.t.warning_text);
            self.y += 18.;
        }
    }

    pub fn field(
        &mut self,
        name: &str,
        value: &mut String,
        hint: &str,
        min_height: f32,
    ) -> Response {
        label(
            self.ui.painter(),
            self.x,
            self.y + 10.,
            name,
            15.,
            "M",
            self.t.text,
        );
        self.y += 31.;
        let multi = min_height > 46.;
        let height = if multi {
            min_height.max(
                paragraph(self.ui.painter(), value, self.w - 28., 16., self.t.text)
                    .size()
                    .y
                    + 41.,
            )
        } else {
            46.
        };
        let response = self.t.input(
            self.ui,
            rect(self.x, self.y, self.w, height),
            name,
            value,
            hint,
            multi,
        );
        self.y += height + 22.;
        response
    }

    pub fn hero(&mut self, title: &str, detail: &str) {
        let center = self.x + self.w / 2.;
        let p = self.ui.painter();
        p.text(
            pos2(center, self.y),
            Align2::CENTER_CENTER,
            title,
            font(23., "B"),
            self.t.text,
        );
        p.text(
            pos2(center, self.y + 39.),
            Align2::CENTER_CENTER,
            detail,
            font(15., "R"),
            self.t.muted,
        );
        self.y += 82.;
    }

    pub fn row(
        &mut self,
        key: &str,
        glyph: Icon,
        title: &str,
        detail: &str,
        status: &str,
        color: Color32,
    ) -> bool {
        self.rule();
        let p = self.ui.painter();
        let click = self.t.hit(
            self.ui,
            rect(self.x - 8., self.y + 2., self.w + 16., 82.),
            key,
        );
        let cy = self.y + 43.;
        icon(p, glyph, pos2(self.x + 16., cy), 26., self.t.text);
        let width = self.w - 110. - measure(p, status, 14., "R");
        fit(
            p,
            self.x + 49.,
            cy - 13.,
            title,
            width,
            16.,
            "M",
            self.t.text,
        );
        fit(
            p,
            self.x + 49.,
            cy + 13.,
            detail,
            width,
            14.,
            "R",
            self.t.muted,
        );
        right(p, self.end() - 35., cy, status, 14., color);
        icon(
            p,
            Icon::Arrow,
            pos2(self.end() - 10., cy),
            16.,
            self.t.subtle,
        );
        self.y += 86.;
        click
    }
}

pub(super) fn primary(ready: bool) -> ButtonStyle {
    if ready {
        ButtonStyle::Primary
    } else {
        ButtonStyle::Disabled
    }
}

/// An amount in dollars, to the cent.
pub(super) fn dollars(amount: f64) -> String {
    if amount < 0.01 {
        "<$0.01".into()
    } else {
        format!("${amount:.2}")
    }
}

pub(super) fn timestamp(seconds: i64) -> String {
    chrono::DateTime::from_timestamp(seconds, 0)
        .map(|date| {
            date.with_timezone(&chrono::Local)
                .format("%b %-d, %Y  ·  %H:%M")
                .to_string()
        })
        .unwrap_or_default()
}
