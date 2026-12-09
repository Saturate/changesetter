//! The minijinja setup shared by the version PR description and the
//! changelog: the same syntax, functions and errors in both, so a template
//! written for one reads like one written for the other.

use anyhow::anyhow;
use minijinja::syntax::SyntaxConfig;
use minijinja::{AutoEscape, Environment, UndefinedBehavior};

use crate::changelog::links::{Forge, Linker, pr_ref};
use crate::changeset::types::Origin;

/// A work item as templates see it in an entry's `work_items`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct WorkItem {
    pub id: u64,
    /// Without `links`, or without a URL for `AB#`, there is none.
    pub url: Option<String>,
}

/// The work items of an entry's origin, with their pages.
pub fn work_items(origin: Option<&Origin>, linker: Option<&Linker>) -> Vec<WorkItem> {
    origin
        .into_iter()
        .flat_map(|o| &o.work_items)
        .map(|&id| WorkItem {
            id,
            url: linker.and_then(|l| l.work_item_url(id)),
        })
        .collect()
}

/// An environment where an unknown variable is an error rather than blank
/// text, nothing is HTML-escaped (the output is markdown), and a block tag
/// on its own line leaves no blank line behind. `pr_ref` spells a pull
/// request for `forge`, `#n` when there is none.
pub fn environment<'source>(forge: Option<Forge>) -> Environment<'source> {
    let mut env = Environment::new();
    env.set_undefined_behavior(UndefinedBehavior::Strict);
    env.set_auto_escape_callback(|_| AutoEscape::None);
    env.set_syntax(
        SyntaxConfig::builder()
            .trim_blocks(true)
            .lstrip_blocks(true)
            .build()
            .expect("default delimiters are valid"),
    );
    let spell = move |n: u64| forge.map_or_else(|| format!("#{n}"), |f| pr_ref(f, n));
    env.add_function("pr_ref", spell);
    env.add_filter("pr_ref", spell);
    env.add_filter("upper_first", upper_first);
    env
}

/// A template saved with CRLF line ends, as a Windows checkout gives,
/// renders with LF like the text around it, and a byte order mark some
/// editors write would otherwise land in the output.
pub fn normalize(source: &str) -> String {
    source
        .strip_prefix('\u{feff}')
        .unwrap_or(source)
        .replace("\r\n", "\n")
}

/// The error with minijinja's template name and line.
pub fn error(e: &minijinja::Error) -> anyhow::Error {
    anyhow!("{e:#}")
}

/// The text with its first character uppercased and the rest as is, unlike
/// `capitalize`, which lowercases the rest ("Add `OAuth` login").
fn upper_first(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(source: &str, forge: Option<Forge>) -> String {
        environment(forge)
            .render_str(&normalize(source), ())
            .unwrap()
    }

    #[test]
    fn upper_first_keeps_the_rest_of_the_text() {
        assert_eq!(
            render("{{ 'add `OAuth` login' | upper_first }}", None),
            "Add `OAuth` login"
        );
        assert_eq!(render("{{ '' | upper_first }}", None), "");
        assert_eq!(render("{{ 'éclair' | upper_first }}", None), "Éclair");
    }

    #[test]
    fn pr_ref_without_a_forge_is_a_hash() {
        assert_eq!(render("{{ pr_ref(3) }} {{ 4 | pr_ref }}", None), "#3 #4");
        assert_eq!(render("{{ pr_ref(3) }}", Some(Forge::AzureDevOps)), "!3");
    }

    #[test]
    fn an_unknown_variable_is_an_error() {
        assert!(environment(None).render_str("{{ nope }}", ()).is_err());
    }

    #[test]
    fn a_byte_order_mark_is_dropped() {
        assert_eq!(render("\u{feff}### x", None), "### x");
    }

    #[test]
    fn crlf_becomes_lf() {
        assert_eq!(
            render("a\r\n{% if true %}\r\nb\r\n{% endif %}\r\n", None),
            "a\nb\n"
        );
    }
}
