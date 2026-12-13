//! Formatting used by both the CLI and library diagnostics. Keep paths exact
//! in the filesystem and JSON, but don't let a name insert a terminal command
//! or an extra row into a human-readable plan.
use std::borrow::Cow;
use std::path::Path;

pub(crate) trait Printable {
    fn printable(&self) -> Cow<'_, str>;
}

impl Printable for Path {
    fn printable(&self) -> Cow<'_, str> {
        escape(self.to_string_lossy())
    }
}

impl Printable for str {
    fn printable(&self) -> Cow<'_, str> {
        escape(Cow::Borrowed(self))
    }
}

fn escape(text: Cow<'_, str>) -> Cow<'_, str> {
    let special =
        |c: char| c.is_control() || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    if !text.contains(special) {
        return text;
    }
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if special(c) {
            out.extend(c.escape_default());
        } else {
            out.push(c);
        }
    }
    Cow::Owned(out)
}
