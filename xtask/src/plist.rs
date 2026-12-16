//! A property list in Apple's XML form, written by hand: one dictionary of text and booleans,
//! all an `Info.plist` here needs.

/// A value in the dictionary.
pub enum Value<'a> {
    Text(&'a str),
    Bool(bool),
}

/// The plist holding `entries` as one dictionary, in their order.
pub fn write(entries: &[(&str, Value<'_>)]) -> String {
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
         \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n<dict>\n",
    );
    for (key, value) in entries {
        out.push_str(&format!("\t<key>{}</key>\n", escape(key)));
        match value {
            Value::Text(text) => out.push_str(&format!("\t<string>{}</string>\n", escape(text))),
            Value::Bool(true) => out.push_str("\t<true/>\n"),
            Value::Bool(false) => out.push_str("\t<false/>\n"),
        }
    }
    out.push_str("</dict>\n</plist>\n");
    out
}

/// XML's five characters as entities.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}
