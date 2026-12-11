use std::collections::BTreeMap;

use crate::changeset::types::{BumpLevel, Changeset};
use crate::errors::ChangesetterError;

pub fn parse(input: &str, filename: Option<String>) -> Result<Changeset, ChangesetterError> {
    let input = input.strip_prefix('\u{feff}').unwrap_or(input);
    let input = input.replace("\r\n", "\n");
    let err_path = || filename.clone().unwrap_or_default().into();

    if !input.starts_with("---\n") {
        return Err(ChangesetterError::InvalidFrontmatter {
            path: err_path(),
            reason: "missing opening ---".to_string(),
        });
    }

    let after_start = 4;
    // `---\n---` has no line between the fences, so the closing one starts
    // right where the front matter would. Only a whole `---` line counts:
    // `---\n---a: patch` is a typo, not an empty changeset.
    let rest = &input[after_start..];
    let (frontmatter, closing) = if rest == "---" || rest.starts_with("---\n") {
        ("", after_start)
    } else {
        let Some(end) = input[after_start..].find("\n---") else {
            return Err(ChangesetterError::InvalidFrontmatter {
                path: err_path(),
                reason: "missing closing ---".to_string(),
            });
        };
        (
            &input[after_start..after_start + end],
            after_start + end + 1,
        )
    };

    // An empty YAML document isn't a map to serde_yaml.
    let entries: Vec<(String, serde_yaml::Value)> = if frontmatter.trim().is_empty() {
        Vec::new()
    } else {
        serde_yaml::from_str::<Entries>(frontmatter)
            .map_err(|e| ChangesetterError::InvalidFrontmatter {
                path: err_path(),
                reason: e.to_string(),
            })?
            .0
    };
    let mut seen = std::collections::HashSet::new();
    if let Some((key, _)) = entries.iter().find(|(key, _)| !seen.insert(key)) {
        return Err(ChangesetterError::InvalidFrontmatter {
            path: err_path(),
            reason: format!("{key} is listed more than once; keep one line for it"),
        });
    }

    // `type:` and `scope:` are metadata unless their value is a bump level,
    // which keeps a package that happens to be called "type" working.
    let mut packages = BTreeMap::new();
    let mut kind = None;
    let mut scope = None;
    for (key, value) in entries {
        let bump: Result<BumpLevel, _> = serde_yaml::from_value(value.clone());
        match (key.as_str(), bump) {
            (_, Ok(bump)) => {
                packages.insert(key, bump);
            }
            ("type" | "scope", Err(_)) => {
                // A hand-written `scope: 2024` or `type: true` reads as a
                // number or bool; it's still the text that was meant.
                let text = match &value {
                    serde_yaml::Value::String(s) => Some(s.trim().to_string()),
                    serde_yaml::Value::Number(n) => Some(n.to_string()),
                    serde_yaml::Value::Bool(b) => Some(b.to_string()),
                    _ => None,
                };
                let Some(text) = text.filter(|t| !t.is_empty()) else {
                    return Err(ChangesetterError::InvalidFrontmatter {
                        path: err_path(),
                        reason: format!("{key}: expected a non-empty string, number or true/false"),
                    });
                };
                if key == "type" {
                    kind = Some(text);
                } else {
                    scope = Some(text);
                }
            }
            (_, Err(e)) => {
                return Err(ChangesetterError::InvalidFrontmatter {
                    path: err_path(),
                    reason: format!("{key}: {e}"),
                });
            }
        }
    }

    // No packages is an empty changeset, as `changeset add --empty` writes:
    // it says a change needs no release, and `version` just removes it. A
    // `type:` or `scope:` with no packages reads like a forgotten package.
    if packages.is_empty() && (kind.is_some() || scope.is_some()) {
        return Err(ChangesetterError::InvalidFrontmatter {
            path: err_path(),
            reason: "frontmatter contains no package entries".to_string(),
        });
    }
    let after_closing = closing + 3; // skip past ---
    let body = if after_closing < input.len() {
        let raw = &input[after_closing..];
        // Strip up to two newlines right after --- (the \n after --- plus the blank line before body)
        let raw = raw.strip_prefix('\n').unwrap_or(raw);
        let raw = raw.strip_prefix('\n').unwrap_or(raw);
        raw.trim_end().to_string()
    } else {
        String::default()
    };

    // A doubled opening fence (`---\n---\npkg: patch\n---`) reads as an
    // empty changeset whose body is the real front matter, and `version`
    // would delete it without releasing anything.
    if packages.is_empty() && body.lines().any(looks_like_bump_line) {
        return Err(ChangesetterError::InvalidFrontmatter {
            path: err_path(),
            reason:
                "empty front matter, but the body has a `package: bump` line; remove the extra ---"
                    .to_string(),
        });
    }

    Ok(Changeset {
        packages,
        body,
        filename,
        kind,
        scope,
        origin: None,
    })
}

/// The front matter's keys and values in file order, duplicates kept, so a
/// key written twice is reported instead of the last one silently winning.
struct Entries(Vec<(String, serde_yaml::Value)>);

impl<'de> serde::Deserialize<'de> for Entries {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = Entries;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("`package: bump` lines")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Entries, A::Error> {
                let mut entries = Vec::new();
                while let Some(entry) = map.next_entry()? {
                    entries.push(entry);
                }
                Ok(Entries(entries))
            }
        }
        deserializer.deserialize_map(Visitor)
    }
}

/// `name: patch`, `"@s/a": minor`: a line that would be a package entry in
/// front matter.
fn looks_like_bump_line(line: &str) -> bool {
    let Some((key, value)) = line.trim().rsplit_once(':') else {
        return false;
    };
    let key = key.trim().trim_matches(|c| c == '"' || c == '\'');
    !key.is_empty()
        && !key.contains(char::is_whitespace)
        && matches!(value.trim(), "none" | "patch" | "minor" | "major")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_simple_changeset() {
        let input = "---\nmylib: patch\n---\n\n#### Fixed a bug\n\nSome details.\n";
        let cs = parse(input, Some("cool-dogs-dance".to_string())).unwrap();
        assert_eq!(cs.packages.len(), 1);
        assert_eq!(cs.packages["mylib"], BumpLevel::Patch);
        assert_eq!(cs.body, "#### Fixed a bug\n\nSome details.");
        assert_eq!(cs.filename.as_deref(), Some("cool-dogs-dance"));
    }

    #[test]
    fn parse_multiple_packages() {
        let input = "---\nmylib: patch\nmy-api: minor\n---\n\n#### Changes\n";
        let cs = parse(input, None).unwrap();
        assert_eq!(cs.packages.len(), 2);
        assert_eq!(cs.packages["mylib"], BumpLevel::Patch);
        assert_eq!(cs.packages["my-api"], BumpLevel::Minor);
    }

    #[test]
    fn parse_none_bump() {
        let input = "---\nmylib: none\n---\n\n#### Updated CI\n";
        let cs = parse(input, None).unwrap();
        assert_eq!(cs.packages["mylib"], BumpLevel::None);
    }

    #[test]
    fn parse_major_bump() {
        let input = "---\nmylib: major\n---\n\n#### Breaking change\n";
        let cs = parse(input, None).unwrap();
        assert_eq!(cs.packages["mylib"], BumpLevel::Major);
    }

    #[test]
    fn parse_default_package() {
        let input = "---\ndefault: none\n---\n\n#### Docs change\n";
        let cs = parse(input, None).unwrap();
        assert_eq!(cs.packages["default"], BumpLevel::None);
    }

    #[test]
    fn parse_scoped_npm_package() {
        let input = "---\n\"@myorg/utils\": patch\n\"@myorg/core\": minor\n---\n\n#### Fix\n";
        let cs = parse(input, None).unwrap();
        assert_eq!(cs.packages["@myorg/utils"], BumpLevel::Patch);
        assert_eq!(cs.packages["@myorg/core"], BumpLevel::Minor);
    }

    #[test]
    fn parse_windows_line_endings() {
        let input = "---\r\nmylib: patch\r\n---\r\n\r\n#### Fix\r\n";
        let cs = parse(input, None).unwrap();
        assert_eq!(cs.packages["mylib"], BumpLevel::Patch);
        assert_eq!(cs.body, "#### Fix");
    }

    #[test]
    fn parse_dashes_in_body() {
        let input = "---\nmylib: patch\n---\n\n#### Fix\n\nSome text with ---\nin the body.\n";
        let cs = parse(input, None).unwrap();
        assert_eq!(cs.packages["mylib"], BumpLevel::Patch);
        assert!(cs.body.contains("---"));
    }

    #[test]
    fn parse_empty_body() {
        let input = "---\nmylib: patch\n---\n";
        let cs = parse(input, None).unwrap();
        assert_eq!(cs.packages["mylib"], BumpLevel::Patch);
        assert_eq!(cs.body, "");
    }

    #[test]
    fn parse_body_no_trailing_newline() {
        let input = "---\nmylib: patch\n---\n\n#### Fix";
        let cs = parse(input, None).unwrap();
        assert_eq!(cs.body, "#### Fix");
    }

    #[test]
    fn parse_missing_opening_dashes() {
        let result = parse("mylib: patch\n---\n", None);
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("missing opening ---"), "got: {err}");
    }

    #[test]
    fn parse_missing_closing_dashes() {
        let result = parse("---\nmylib: patch\n", None);
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("missing closing ---"), "got: {err}");
    }

    #[test]
    fn parse_unknown_bump_level() {
        let result = parse("---\nmylib: breaking\n---\n", None);
        assert!(result.is_err());
    }

    #[test]
    fn parse_empty_frontmatter() {
        let cs = parse("---\n---\n", None).unwrap();
        assert!(cs.packages.is_empty());
        assert_eq!(cs.body, "");

        let cs = parse("---\n---\n\nOnly CI changed.\n", None).unwrap();
        assert!(cs.packages.is_empty());
        assert_eq!(cs.body, "Only CI changed.");

        let cs = parse("---\n\n---", None).unwrap();
        assert!(cs.packages.is_empty());

        assert!(parse("---\n---", None).unwrap().packages.is_empty());
        assert!(parse("---\n", None).is_err());

        // A body line mentioning a bump in prose is fine.
        let cs = parse("---\n---\n\nNote: nothing to patch here.\n", None).unwrap();
        assert!(cs.packages.is_empty());
    }

    #[test]
    fn doubled_opening_fence_is_not_an_empty_changeset() {
        let err = parse("---\n---\na: patch\n---\n\nFix\n", None)
            .unwrap_err()
            .to_string();
        assert!(err.contains("remove the extra ---"), "{err}");
        let err = parse("---\n---\n\"@s/a\": minor\n---\n", None)
            .unwrap_err()
            .to_string();
        assert!(err.contains("remove the extra ---"), "{err}");
        // `---a: patch` isn't a fence; it's read as front matter.
        let cs = parse("---\n---a: patch\n---\n", None).unwrap();
        assert_eq!(cs.packages.keys().collect::<Vec<_>>(), ["---a"]);
    }

    #[test]
    fn parse_whitespace_body() {
        let input = "---\nmylib: patch\n---\n\n   \n\n";
        let cs = parse(input, None).unwrap();
        assert_eq!(cs.body, "");
    }

    #[test]
    fn parse_type_and_scope() {
        let input = "---\nmylib: minor\ntype: feat\nscope: world\n---\n\nNew biome\n";
        let cs = parse(input, None).unwrap();
        assert_eq!(cs.packages.len(), 1);
        assert_eq!(cs.packages["mylib"], BumpLevel::Minor);
        assert_eq!(cs.kind.as_deref(), Some("feat"));
        assert_eq!(cs.scope.as_deref(), Some("world"));
    }

    #[test]
    fn parse_package_named_type() {
        let input = "---\ntype: patch\n---\n\nFix\n";
        let cs = parse(input, None).unwrap();
        assert_eq!(cs.packages["type"], BumpLevel::Patch);
        assert_eq!(cs.kind, None);
    }

    #[test]
    fn parse_type_only_has_no_packages() {
        let err = parse("---\ntype: feat\n---\n", None)
            .unwrap_err()
            .to_string();
        assert!(err.contains("no package entries"), "got: {err}");
    }

    #[test]
    fn parse_scalar_scope_and_type() {
        let cs = parse("---\nmylib: patch\nscope: 2024\ntype: true\n---\n", None).unwrap();
        assert_eq!(cs.scope.as_deref(), Some("2024"));
        assert_eq!(cs.kind.as_deref(), Some("true"));
    }

    #[test]
    fn parse_empty_type() {
        let err = parse("---\nmylib: patch\ntype: \"\"\n---\n", None)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("type: expected a non-empty string"),
            "got: {err}"
        );
    }

    #[test]
    fn parse_unknown_bump_names_the_package() {
        let err = parse("---\nmylib: breaking\n---\n", None)
            .unwrap_err()
            .to_string();
        assert!(err.contains("mylib:"), "got: {err}");
    }

    #[test]
    fn a_byte_order_mark_before_the_front_matter_is_skipped() {
        let cs = parse("\u{feff}---\r\nmylib: patch\r\n---\r\n\r\nFix\r\n", None).unwrap();
        assert_eq!(cs.packages["mylib"], BumpLevel::Patch);
        assert_eq!(cs.body, "Fix");
    }

    #[test]
    fn a_package_listed_twice_is_rejected() {
        let err = parse(
            "---\nmylib: patch\n\"mylib\": major\n---\n",
            Some("brave-cats".to_string()),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("brave-cats"), "got: {err}");
        assert!(err.contains("mylib"), "got: {err}");
        assert!(err.contains("more than once"), "got: {err}");
    }

    #[test]
    fn parse_multiline_body() {
        let input = "---\nmylib: patch\n---\n\n#### Title\n\nParagraph one.\n\nParagraph two.\n";
        let cs = parse(input, None).unwrap();
        assert_eq!(cs.body, "#### Title\n\nParagraph one.\n\nParagraph two.");
    }
}
