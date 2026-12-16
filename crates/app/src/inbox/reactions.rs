//! Reactions by their short names (`eyes`, `rocket`): the names `message.react` takes and the
//! well-known `reactions` field gives (SPEC §15.1), as the glyphs a message shows. One table, so a
//! card's title, its preview and the message's own reactions agree.

/// Short name, glyph. A name the table doesn't have is drawn as `:name:`, as Slack writes it.
const GLYPHS: &[(&str, &str)] = &[
    ("+1", "👍"),
    ("thumbsup", "👍"),
    ("-1", "👎"),
    ("thumbsdown", "👎"),
    ("eyes", "👀"),
    ("rocket", "🚀"),
    ("tada", "🎉"),
    ("heart", "❤️"),
    ("white_check_mark", "✅"),
    ("heavy_check_mark", "✔️"),
    ("x", "❌"),
    ("warning", "⚠️"),
    ("fire", "🔥"),
    ("pray", "🙏"),
    ("raised_hands", "🙌"),
    ("ok_hand", "👌"),
    ("joy", "😂"),
    ("smile", "😄"),
    ("100", "💯"),
    ("thinking_face", "🤔"),
    ("wave", "👋"),
    ("clap", "👏"),
    ("muscle", "💪"),
    ("bug", "🐛"),
    ("hourglass_flowing_sand", "⏳"),
];

/// The glyph for `name`, or `:name:` when the table hasn't it.
pub fn glyph(name: &str) -> String {
    GLYPHS
        .iter()
        .find(|(short, _)| *short == name)
        .map_or_else(|| format!(":{name}:"), |(_, glyph)| (*glyph).to_owned())
}

/// One reaction on a message: its short name and how many gave it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reaction {
    pub name: String,
    pub count: u64,
    /// The one this card adds.
    pub yours: bool,
}

/// The message's reactions from its `reactions` field (`["rocket:3", "eyes:1"]`, split at the last
/// colon), with yours, `adding`, counted in: one more on its name, or a new one at the end. An
/// entry that isn't `name:count` with a count of 1 or more is left out.
pub fn with_yours<'a>(
    field: impl IntoIterator<Item = &'a str>,
    adding: Option<&str>,
) -> Vec<Reaction> {
    let mut reactions: Vec<Reaction> = field
        .into_iter()
        .filter_map(|entry| {
            let (name, count) = entry.rsplit_once(':')?;
            let count = count.parse::<u64>().ok().filter(|c| *c >= 1)?;
            (!name.is_empty()).then(|| Reaction {
                name: name.to_owned(),
                count,
                yours: false,
            })
        })
        .collect();
    if let Some(adding) = adding {
        match reactions.iter_mut().find(|r| r.name == adding) {
            Some(r) => {
                r.count += 1;
                r.yours = true;
            }
            None => reactions.push(Reaction {
                name: adding.to_owned(),
                count: 1,
                yours: true,
            }),
        }
    }
    reactions
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reactions_come_from_the_well_known_field() {
        let field = ["rocket:3", "eyes:1", "party:parrot:2", "nope", "zero:0"];
        let got = with_yours(field, Some("eyes"));
        let drawn: Vec<_> = got
            .iter()
            .map(|r| (glyph(&r.name), r.count, r.yours))
            .collect();
        assert_eq!(
            drawn,
            [
                ("🚀".to_owned(), 3, false),
                ("👀".to_owned(), 2, true),
                (":party:parrot:".to_owned(), 2, false),
            ]
        );
        let fresh = with_yours(["rocket:3"], Some("tada"));
        assert_eq!(fresh.last().map(|r| (r.count, r.yours)), Some((1, true)));
        assert!(with_yours([], None).is_empty());
    }
}
