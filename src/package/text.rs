//! Helpers that let manifest writers change only the version and keep the
//! rest of the file as it was.

/// Whether most of `content`'s lines end in `\r\n`, so a rewrite can keep
/// the file's line endings instead of mixing them.
pub(crate) fn uses_crlf(content: &str) -> bool {
    content.matches("\r\n").count() * 2 > content.matches('\n').count()
}

/// `text` with every line ending made `\r\n` when `crlf`, else `\n`.
pub(crate) fn with_line_endings(text: &str, crlf: bool) -> String {
    let lf = text.replace("\r\n", "\n");
    if crlf { lf.replace('\n', "\r\n") } else { lf }
}

/// Sets a TOML string value, keeping the whitespace and comment around it
/// (`version = "1.0.0" # note`). `toml_edit::value` starts from empty
/// decor, which drops a trailing comment.
pub(crate) fn set_toml_string(item: &mut toml_edit::Item, value: &str) {
    let decor = item.as_value().map(|v| v.decor().clone());
    *item = toml_edit::value(value);
    if let (Some(decor), Some(v)) = (decor, item.as_value_mut()) {
        *v.decor_mut() = decor;
    }
}

/// `doc` as text, in the line endings of the file it was read from.
pub(crate) fn toml_to_string(doc: &toml_edit::DocumentMut, original: &str) -> String {
    let text = doc.to_string();
    if uses_crlf(original) {
        with_line_endings(&text, true)
    } else {
        text
    }
}
