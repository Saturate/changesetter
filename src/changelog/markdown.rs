//! The bits of CommonMark a changeset body needs when it's written to the
//! changelog: where its fenced code is, and rewriting its headings so they
//! sit below the changelog's own.
//!
//! Only the writer looks at fences. The changelog parsers (the Rust ones and
//! actions/release/release-notes.sh) read plain lines, so they stay linear and
//! read old changelogs the same way they always have.

/// The width of a line's leading spaces and tabs in columns, with tabs
/// stopping at multiples of 4 as CommonMark counts them, and the byte offset
/// where its text starts.
pub(crate) fn indent_width(line: &str) -> (usize, usize) {
    indent_width_from(line, 0)
}

/// A fence line: up to 3 spaces of indent, then 3 or more backticks or
/// tildes. A backtick fence's info string can't contain a backtick. Returns
/// the character, the run length, and whether nothing follows the run (only
/// such a line can close a fence).
pub(crate) fn fence_marker(line: &str) -> Option<(char, usize, bool)> {
    fence_marker_at(line, 0)
}

/// `fence_marker` for a line inside a list item whose content starts at
/// column `margin`: the 3 spaces of indent count from there.
fn fence_marker_at(line: &str, margin: usize) -> Option<(char, usize, bool)> {
    let line = line.trim_end_matches(['\n', '\r']);
    let (cols, start) = indent_width(line);
    if cols < margin || cols - margin > 3 {
        return None;
    }
    let rest = &line[start..];
    let c = rest.chars().next().filter(|c| *c == '`' || *c == '~')?;
    let run = rest.chars().take_while(|x| *x == c).count();
    if run < 3 {
        return None;
    }
    let info = &rest[run..];
    if c == '`' && info.contains('`') {
        return None;
    }
    Some((c, run, info.trim_matches([' ', '\t']).is_empty()))
}

/// A list item's marker at the start of `text`, which sits at column `col`:
/// the column where the item's content starts and the byte offset of that
/// content in `text`. One to four columns of spaces or tabs after the marker
/// belong to it; with more, the content is indented code and only one does.
/// A thematic break ("* * *", "- - -") isn't an item.
fn list_item_content(text: &str, col: usize) -> Option<(usize, usize)> {
    let line = text.trim_end_matches(['\n', '\r']);
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    let marker = match line.as_bytes().first()? {
        b'-' | b'*' | b'+' if is_thematic_break(line) => return None,
        b'-' | b'*' | b'+' => 1,
        _ if (1..=9).contains(&digits) && line[digits..].starts_with(['.', ')']) => digits + 1,
        _ => return None,
    };
    let after = &line[marker..];
    let start = col + marker;
    if after.is_empty() {
        return Some((start + 1, line.len()));
    }
    let (end, bytes) = indent_width_from(after, start);
    match end - start {
        0 => None,
        _ if bytes == after.len() => Some((start + 1, line.len())),
        1..=4 => Some((end, marker + bytes)),
        // Indented code in the item: only one column goes with the marker.
        // The offset stops at the marker, since a tab can't be split, so the
        // text after it still reads as indented, not as a fence.
        _ => Some((start + 1, marker)),
    }
}

/// A heading, thematic break or block quote: a line, without its indent,
/// that starts a block other than a paragraph and can't continue one lazily.
fn starts_non_paragraph(text: &str) -> bool {
    atx_heading(text.trim_end_matches(['\n', '\r'])).is_some()
        || is_thematic_break(text)
        || text.starts_with('>')
}

/// A thematic break without its indent: 3 or more `-`, `*` or `_`, all the
/// same, with only spaces or tabs between them.
fn is_thematic_break(text: &str) -> bool {
    let text = text.trim_matches([' ', '\t', '\r', '\n']);
    let Some(c) = text.bytes().next().filter(|c| b"-*_".contains(c)) else {
        return false;
    };
    text.bytes().filter(|b| *b == c).count() >= 3
        && text.bytes().all(|b| b == c || b == b' ' || b == b'\t')
}

/// `indent_width` for text that starts at column `col`: the column its
/// leading spaces and tabs reach, and their length in bytes.
fn indent_width_from(text: &str, col: usize) -> (usize, usize) {
    let mut cols = col;
    for (i, c) in text.char_indices() {
        match c {
            ' ' => cols += 1,
            '\t' => cols += 4 - cols % 4,
            _ => return (cols, i),
        }
    }
    (cols, text.len())
}

/// One pass over the lines: which are fenced code (fence lines and what's
/// between them), and the opening fence still open at the end outside any
/// list item, if any. An unclosed fence runs to the end, as CommonMark reads
/// it, unless it's in a list item and the item ends.
///
/// List items are followed so a fence inside one is found by its indent from
/// the item's content, not from the margin: under "- " a fence indented 4
/// spaces or a tab is still a fence.
fn scan(lines: &[&str]) -> (Vec<bool>, Option<(char, usize)>) {
    let mut code = vec![false; lines.len()];
    // Content columns of the list items the current line is inside.
    let mut items: Vec<usize> = Vec::new();
    // Whether the last line was paragraph text, which a less indented line
    // can continue lazily without ending the item it's in.
    let mut in_para = false;
    // Whether the innermost item has had no content yet. An item can start
    // with at most one blank line, so such an item ends at a blank line.
    let mut empty_item = false;
    // The open fence: its character, run length and the margin it's under.
    let mut open: Option<(char, usize, usize)> = None;
    for (i, line) in lines.iter().enumerate() {
        let blank = line.trim_matches([' ', '\t', '\r', '\n']).is_empty();
        let (cols, start) = indent_width(line);
        if let Some((c, len, margin)) = open {
            if blank || cols >= margin {
                code[i] = true;
                if let Some((m, run, true)) = fence_marker_at(line, margin)
                    && m == c
                    && run >= len
                {
                    open = None;
                }
                continue;
            }
            // Text left of the item's content ends the item and its fence.
            open = None;
            in_para = false;
        }
        if blank {
            in_para = false;
            if empty_item {
                items.pop();
                empty_item = false;
            }
            continue;
        }
        empty_item = false;
        let text = &line[start..];
        let other_block = cols < 4 && starts_non_paragraph(text);
        // Only paragraph text can sit left of an item's content and stay in
        // it; anything else there, a list marker included, ends the items
        // it's left of.
        if !in_para
            || other_block
            || fence_marker_at(line, 0).is_some()
            || list_item_content(text, cols).is_some()
        {
            items.retain(|m| *m <= cols);
        }
        let mut margin = items.last().copied().unwrap_or(0);
        if let Some((c, run, _)) = fence_marker_at(line, margin) {
            open = Some((c, run, margin));
            code[i] = true;
            in_para = false;
            continue;
        }
        // Markers can follow each other on one line: "- - item".
        let (mut col, mut offset) = (cols, start);
        let mut item = false;
        while col >= margin
            && col - margin <= 3
            && let Some((content, len)) = list_item_content(&line[offset..], col)
        {
            items.retain(|m| *m <= col);
            items.push(content);
            margin = content;
            item = true;
            offset += len;
            col = content;
        }
        if item {
            // A fence can open on the item's own line: "- ```".
            if let Some((c, run, _)) = fence_marker_at(&line[offset..], 0) {
                open = Some((c, run, margin));
                code[i] = true;
                in_para = false;
                continue;
            }
            let rest = &line[offset..];
            empty_item = rest.trim().is_empty();
            in_para = !empty_item && !starts_non_paragraph(rest);
        } else {
            in_para = !other_block && cols < margin + 4;
        }
    }
    // A fence inside a list item ends with the item, which the next entry
    // or heading at the margin ends. Closing it at the margin instead would
    // end the item and open a new fence there that runs to the end.
    let unclosed = open.filter(|(_, _, margin)| *margin == 0);
    (code, unclosed.map(|(c, run, _)| (c, run)))
}

/// The fence character and run length of a code block `text` leaves open.
pub(crate) fn unclosed_fence(text: &str) -> Option<(char, usize)> {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    scan(&lines).1
}

/// The line that closes an HTML comment `text` leaves open, if it leaves
/// one. Rendered, everything below such a comment would be hidden.
///
/// An HTML block opens at a line outside fenced code that starts with
/// `<!--` (indented at most 3 spaces) and passes through as raw HTML up to
/// the line holding its first `-->`. Within it, comments open and close in
/// order, so `<!-- a --> <!-- b` ends the block with `b` still open. While
/// the block runs, a `-->` line closes the comment; after it ends, a plain
/// `-->` would be escaped as text, so the closer is an HTML block of its
/// own, `<!-- -->`, whose `-->` closes the open comment.
pub(crate) fn unclosed_html_comment(text: &str) -> Option<&'static str> {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let (code, _) = scan(&lines);
    let mut in_block = false;
    let mut in_comment = false;
    for (line, is_code) in lines.iter().zip(code) {
        if !in_block && !is_code {
            let (cols, start) = indent_width(line);
            in_block = cols <= 3 && line[start..].starts_with("<!--");
        }
        if !in_block {
            continue;
        }
        let mut rest = *line;
        loop {
            let marker = if in_comment { "-->" } else { "<!--" };
            let Some(at) = rest.find(marker) else { break };
            in_comment = !in_comment;
            rest = &rest[at + marker.len()..];
        }
        in_block = !line.contains("-->");
    }
    match (in_comment, in_block) {
        (false, _) => None,
        (true, true) => Some("-->"),
        (true, false) => Some("<!-- -->"),
    }
}

/// Per line of `text` (split after each '\n'), whether it's fenced code.
pub(crate) fn fenced_lines(text: &str) -> Vec<bool> {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    scan(&lines).0
}

fn split_eol(line: &str) -> (&str, &str) {
    let text = line.trim_end_matches(['\n', '\r']);
    (text, &line[text.len()..])
}

/// An ATX heading ("## Title", indented at most 3 spaces): its indent, level
/// and the text after its hashes.
pub(crate) fn atx_heading(text: &str) -> Option<(&str, usize, &str)> {
    let rest = text.trim_start_matches(' ');
    let indent = &text[..text.len() - rest.len()];
    if indent.len() > 3 {
        return None;
    }
    let level = rest.chars().take_while(|c| *c == '#').count();
    let after = &rest[level.min(rest.len())..];
    ((1..=6).contains(&level) && (after.is_empty() || after.starts_with([' ', '\t'])))
        .then_some((indent, level, after))
}

/// A Setext underline: "===" or "---" (any length), indented at most 3 spaces.
pub(crate) fn is_setext_underline(text: &str) -> bool {
    let rest = text.trim_start_matches(' ');
    if text.len() - rest.len() > 3 {
        return false;
    }
    let rest = rest.trim_end_matches([' ', '\t']);
    !rest.is_empty() && (rest.chars().all(|c| c == '=') || rest.chars().all(|c| c == '-'))
}

/// A line that starts a block other than a paragraph: a list item, block
/// quote or table row. It can't be part of a Setext heading's text, and in
/// CommonMark a list item or quote interrupts a paragraph, so a "---" or "==="
/// below one isn't a Setext underline.
pub(crate) fn starts_other_block(text: &str) -> bool {
    let t = text.trim_start_matches(' ');
    if t.starts_with('>') || t.starts_with('|') {
        return true;
    }
    if ["- ", "* ", "+ "].iter().any(|m| t.starts_with(m)) || ["-", "*", "+"].contains(&t) {
        return true;
    }
    let digits = t.bytes().take_while(u8::is_ascii_digit).count();
    (1..=9).contains(&digits) && [". ", ") "].iter().any(|m| t[digits..].starts_with(m))
}

const ENTRY_LEVEL: usize = 4;

fn demoted_level(level: usize, is_first: bool) -> usize {
    if level > ENTRY_LEVEL {
        level
    } else if is_first {
        ENTRY_LEVEL
    } else {
        ENTRY_LEVEL + 1
    }
}

/// Rewrites a changeset body for the changelog so its headings never look
/// like a changelog's own: release-notes.sh and the changelog writer find
/// version, Unreleased and none-bump sections by their "## " and "### "
/// headings, and a body copied in verbatim could carry those. A heading on
/// the body's first line is the entry's title and is written at the entry
/// level, `####`. Any other heading of that level or higher (ATX or Setext)
/// becomes `#####`, keeping its indent. Fenced code is left alone, and a fence
/// or HTML comment the body never closes gets closed, so the rest of the
/// changelog doesn't render as code or vanish.
pub fn demote_headings(body: &str) -> String {
    let lines: Vec<&str> = body.split_inclusive('\n').collect();
    let (code, unclosed) = scan(&lines);
    let mut out: Vec<String> = Vec::with_capacity(lines.len() + 1);
    let mut first = true;
    // The paragraph being read: where it starts in `out` and whether it's the
    // body's first text. `Some(None)` is a run of lines that can't take a
    // Setext underline (a list, quote or table).
    let mut para: Option<Option<(usize, bool)>> = None;
    for (i, line) in lines.iter().enumerate() {
        let (text, eol) = split_eol(line);
        if code[i] {
            out.push(line.to_string());
            first = false;
            para = None;
        } else if text.trim_matches([' ', '\t']).is_empty() {
            out.push(line.to_string());
            para = None;
        } else if para.is_none() && text.len() - text.trim_start_matches(' ').len() >= 4 {
            // Indented code: not a paragraph, so no Setext heading over it.
            out.push(line.to_string());
            first = false;
        } else if crate::changelog::generator::is_link_reference(text) {
            // A version link reference would end the entry's section for the
            // parsers. One space of indent keeps it a link reference definition
            // (CommonMark allows up to three) and no parser matches it.
            out.push(format!(" {line}"));
            first = false;
            // A link reference definition can't interrupt a paragraph, so
            // right after paragraph text it's part of that paragraph, and a
            // Setext underline below still makes the whole thing a heading.
        } else if let Some((indent, level, after)) = atx_heading(text) {
            let hashes = "#".repeat(demoted_level(level, first));
            out.push(format!("{indent}{hashes}{after}{eol}"));
            first = false;
            para = None;
        } else if let (true, Some(Some((start, is_first)))) = (is_setext_underline(text), para) {
            let indent = &out[start][..out[start].len() - out[start].trim_start_matches(' ').len()];
            let indent = indent.to_string();
            let title: Vec<&str> = out[start..]
                .iter()
                .map(|l| l.trim_matches([' ', '\t', '\r', '\n']))
                .collect();
            let title = title.join(" ");
            out.truncate(start);
            let hashes = "#".repeat(demoted_level(1, is_first));
            out.push(format!("{indent}{hashes} {title}{eol}"));
            para = None;
        } else {
            if starts_other_block(text) {
                para = Some(None);
            } else if para.is_none() {
                para = Some(Some((out.len(), first)));
            }
            out.push(line.to_string());
            first = false;
        }
    }
    let mut out = out.concat();
    if let Some((c, run)) = unclosed {
        push_line(&mut out, &c.to_string().repeat(run));
    }
    if let Some(closer) = unclosed_html_comment(&out) {
        push_line(&mut out, closer);
    }
    out
}

/// Appends `line`, keeping whether `out` ended with a newline.
fn push_line(out: &mut String, line: &str) {
    let ends_with_newline = out.ends_with('\n');
    if !ends_with_newline {
        out.push('\n');
    }
    out.push_str(line);
    if ends_with_newline {
        out.push('\n');
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn body_headings_go_below_the_entry_heading() {
        let body = "#### CI one\n\nDetails:\n\n### Sub heading\n\nmore\n\n## Big\n\n# Top\n\n#### Same\n\n##### Deep\n\n###### Deeper\n";
        assert_eq!(
            demote_headings(body),
            "#### CI one\n\nDetails:\n\n##### Sub heading\n\nmore\n\n##### Big\n\n##### Top\n\n##### Same\n\n##### Deep\n\n###### Deeper\n"
        );
    }

    #[test]
    fn a_title_written_higher_goes_to_the_entry_level() {
        assert_eq!(
            demote_headings("\n## Title\n\nText\n"),
            "\n#### Title\n\nText\n"
        );
        assert_eq!(
            demote_headings("Text\n\n## Later\n"),
            "Text\n\n##### Later\n"
        );
    }

    #[test]
    fn fenced_code_is_left_alone() {
        let body = "#### T\n\n```md\n## not a heading\n~~~\n# still code\n```\n\n~~~~\n### code\n~~~~\n\n## after\n";
        assert_eq!(
            demote_headings(body),
            "#### T\n\n```md\n## not a heading\n~~~\n# still code\n```\n\n~~~~\n### code\n~~~~\n\n##### after\n"
        );
    }

    #[test]
    fn hashes_without_a_space_are_text() {
        assert_eq!(demote_headings("#hashtag\n##\n"), "#hashtag\n#####\n");
    }

    #[test]
    fn indented_headings_keep_their_indent() {
        assert_eq!(
            demote_headings("#### T\n\n- item\n\n   ## In the item\n\n    ## Four is code\n"),
            "#### T\n\n- item\n\n   ##### In the item\n\n    ## Four is code\n"
        );
    }

    #[test]
    fn setext_headings_are_demoted() {
        assert_eq!(
            demote_headings("Title\n=====\n\nText\n\nSub part\none\n---\n\nEnd\n"),
            "#### Title\n\nText\n\n##### Sub part one\n\nEnd\n"
        );
    }

    #[test]
    fn thematic_breaks_lists_quotes_and_tables_are_not_setext() {
        for body in [
            "#### T\n\nText\n\n---\n",
            "#### T\n\n- item\n---\n",
            "#### T\n\nSteps:\n- one\n- two\n---\n",
            "#### T\n\nSee\n> quoted\n===\n",
            "#### T\n\n1. one\n---\n",
            "#### T\n\n| a | b |\n---\n",
        ] {
            assert_eq!(demote_headings(body), body, "{body:?}");
        }
    }

    #[test]
    fn version_link_references_get_one_space_of_indent() {
        assert_eq!(
            demote_headings(
                "Fix, see [1.0.0].\n\n[1.0.0]: https://x/1.0.0\n[Unreleased]: https://x\n[docs]: https://x/docs\n\nTail\n"
            ),
            "Fix, see [1.0.0].\n\n [1.0.0]: https://x/1.0.0\n [Unreleased]: https://x\n[docs]: https://x/docs\n\nTail\n"
        );
        // In code it's left alone (and warned about instead).
        assert_eq!(
            demote_headings("```\n[1.0.0]: x\n```\n"),
            "```\n[1.0.0]: x\n```\n"
        );
    }

    #[test]
    fn a_link_reference_inside_a_paragraph_stays_in_it() {
        assert_eq!(
            demote_headings("Fix\n[1.0.0]: x\n---\n"),
            "#### Fix [1.0.0]: x\n"
        );
        assert_eq!(
            demote_headings("#### T\n\nFix\n[1.0.0]: x\n---\n"),
            "#### T\n\n##### Fix [1.0.0]: x\n"
        );
    }

    #[test]
    fn indented_code_is_not_a_setext_heading() {
        for body in ["Example:\n\n    let x = 1;\n---\n", "    let x = 1;\n===\n"] {
            assert_eq!(demote_headings(body), body, "{body:?}");
        }
        // A 4-space line inside a paragraph is still paragraph text.
        assert_eq!(
            demote_headings("Title\n    more\n===\n"),
            "#### Title more\n"
        );
    }

    #[test]
    fn an_unclosed_fence_is_closed() {
        assert_eq!(
            demote_headings("Fix\n\n```sh\necho unclosed\n"),
            "Fix\n\n```sh\necho unclosed\n```\n"
        );
        assert_eq!(demote_headings("Fix\n\n~~~~\nx"), "Fix\n\n~~~~\nx\n~~~~");
    }

    #[test]
    fn an_unclosed_html_comment_is_closed() {
        assert_eq!(
            demote_headings("Fix\n\n<!-- TODO: notes\nmore\n"),
            "Fix\n\n<!-- TODO: notes\nmore\n-->\n"
        );
        assert_eq!(demote_headings("Fix\n  <!-- x"), "Fix\n  <!-- x\n-->");
        // The HTML block ends at the line with the first `-->`, but the
        // second comment on it is still open in the HTML it passes through,
        // and a plain `-->` line after the block would be escaped as text.
        assert_eq!(
            demote_headings("Fix\n\n<!-- a --> <!-- b\n\nmore\n"),
            "Fix\n\n<!-- a --> <!-- b\n\nmore\n<!-- -->\n"
        );
        assert_eq!(
            demote_headings("<!-- a\n--> <!-- b\nc\n"),
            "<!-- a\n--> <!-- b\nc\n<!-- -->\n"
        );
        for body in [
            "Fix\n\n<!-- closed -->\n",
            "<!-- a --> <!-- b -->\n",
            "<!-- a\n<!-- b\n-->\n",
            "Fix\n\n<!-- over\ntwo lines -->\n",
            "```html\n<!-- in code\n```\n",
            "Inline <!-- isn't a block\n",
            "    <!-- indented code\n",
        ] {
            assert_eq!(demote_headings(body), body, "{body:?}");
        }
    }

    #[test]
    fn fence_rules_follow_commonmark() {
        // Indented 4 spaces is an indented code block, and a backtick fence's
        // info string can't hold a backtick.
        assert_eq!(fenced_lines("    ```\n## a\n"), vec![false, false]);
        assert_eq!(fenced_lines("``` a`b\n## a\n"), vec![false, false]);
        assert_eq!(fenced_lines("~~~ a`b\n## a\n~~~\n"), vec![true, true, true]);
        assert_eq!(
            fenced_lines("```\n## a\n``` x\n```\n"),
            vec![true, true, true, true]
        );
        assert_eq!(fenced_lines("```\n## a\n"), vec![true, true]);
    }

    #[test]
    fn blocks_left_of_an_item_end_it() {
        // The item ended, so these later fences are top-level, unclosed, and
        // get closed.
        for body in [
            "- ```\n  x\ntext\n  ```\n  y\n",
            "- a\n# Title\n  ```\n  x\n",
            "- a\n* * *\n  ```\n  x\n",
            "- a\n> quote\n  ```\n  x\n",
        ] {
            assert!(demote_headings(body).ends_with("\n```\n"), "{body:?}");
        }
        // After a closed fence no paragraph is open, so "text" ends the item.
        assert!(fenced_lines("- a\n  ```\n  y\n  ```\ntext\n  ```\ncode #12\n  ```\n")[6]);
        // Paragraph text continues lazily and keeps the item open.
        assert_eq!(
            fenced_lines("- a\nlazy\n\n  ```\n  x\n  ```\n"),
            [false, false, false, true, true, true]
        );
        // An empty item followed by a blank line ends there.
        assert!(demote_headings("- \n\n  ```\n  x #1\n").ends_with("\n```\n"));
        // Only paragraph text continues lazily, not a heading in an item.
        assert!(demote_headings("- # Title\ntext\n  ```\n  x\n").ends_with("\n```\n"));
        // A sibling marker after a nested item's paragraph starts an item.
        assert_eq!(
            fenced_lines("- a\n  - b\n- ```sh\n  # comment #4\n  ```\n"),
            [false, false, true, true, true]
        );
        // A tab and more after the marker is indented code, not a fence.
        assert_eq!(fenced_lines("-\t  ```\n  # not code\n"), [false, false]);
        // A nested item on the same line.
        assert_eq!(
            fenced_lines("- - ```\n    x\n    ```\n"),
            [true, true, true]
        );
    }

    #[test]
    fn an_unclosed_fence_in_a_list_item_is_left_to_the_item() {
        // A closing fence at column 0 would end the item and open a fence
        // that turns the rest of the changelog into code.
        for body in [
            "- item\n\n    ```\n    x\n",
            "- item\n\n\t```\n\tx\n",
            "- item\n\n  ```\n  x\n",
        ] {
            assert_eq!(demote_headings(body), body, "{body:?}");
        }
    }

    #[test]
    fn fences_in_list_items_count_from_the_item_content() {
        let fenced = |t: &str| {
            fenced_lines(t)
                .iter()
                .map(|f| u8::from(*f))
                .collect::<Vec<_>>()
        };
        // A tab or 4 spaces under "- " is 2 columns into the item's content.
        assert_eq!(fenced("- item\n\n\t```\n\tx\n\t```\n"), [0, 0, 1, 1, 1]);
        assert_eq!(
            fenced("- item\n\n    ```\n    x\n    ```\n"),
            [0, 0, 1, 1, 1]
        );
        assert_eq!(
            fenced("10. item\n\n     ```\n     x\n     ```\n"),
            [0, 0, 1, 1, 1]
        );
        assert_eq!(
            fenced("- a\n  - b\n\n      ```\n      x\n      ```\n"),
            [0, 0, 0, 1, 1, 1]
        );
        assert_eq!(fenced("- ```\n  x\n  ```\nafter\n"), [1, 1, 1, 0]);
        // 4 columns past the content is indented code, not a fence.
        assert_eq!(fenced("- item\n\n      ```\n      x\n"), [0, 0, 0, 0]);
        // Without a list, a tab or 4 spaces is indented code.
        assert_eq!(fenced("\t```\nx\n"), [0, 0]);
        // A fence the item never closes ends with the item.
        assert_eq!(fenced("- item\n\n  ```\n  x\n\ntext\n"), [0, 0, 1, 1, 1, 0]);
        // A tab after the marker, and a thematic break that isn't an item.
        assert_eq!(fenced("-\titem\n\n\t```\n\tx\n\t```\n"), [0, 0, 1, 1, 1]);
        assert_eq!(fenced("* * *\n\n    ```\n  x\n"), [0, 0, 0, 0]);
        assert_eq!(fenced("- - -\n\n  ```\n"), [0, 0, 1]);
        assert_eq!(
            fenced("- item\r\n\r\n    ```\r\n    x\r\n    ```\r\n"),
            [0, 0, 1, 1, 1]
        );
        // After the list ends, fences count from the margin again.
        assert_eq!(fenced("- item\n\ntext\n\n    ```\n"), [0, 0, 0, 0, 0]);
    }
}
