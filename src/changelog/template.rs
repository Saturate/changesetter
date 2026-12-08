//! A changelog template renders the text under each new version heading.
//! The heading itself, and the none-bump notes after the entries, stay with
//! the generator, since the release notes and the next run read the
//! changelog back by them.

use std::collections::BTreeMap;

use minijinja::Value;
use minijinja::value::Serde;
use serde::Serialize;

use crate::changelog::generator::is_section_end;
use crate::changelog::groups::{self, FALLBACK_TITLE};
use crate::changelog::links::Linker;
use crate::changelog::markdown::fenced_lines;
use crate::config::Config;
use crate::release::plan::{PlannedRelease, ReleaseEntry, ReleasePlan};
use crate::template;

/// What a template needs besides the plan.
pub struct Inputs<'a> {
    pub config: &'a Config,
    /// The template text.
    pub source: &'a str,
    /// The name errors give: the template file's path, or "changelog template".
    pub name: &'a str,
    /// The date in the version heading.
    pub date: &'a str,
    /// The releases share one changelog, each under a `### <name>` heading.
    pub nested: bool,
    /// Each release's tags, by package name.
    pub tags: &'a BTreeMap<String, Tags>,
}

/// A release's git tag and the tag of the version before it. `tag` is
/// `None` when `[tag] skip` leaves the package untagged, `previous` when
/// there is no such tag in the repo yet.
#[derive(Debug, Clone, Default)]
pub struct Tags {
    pub tag: Option<String>,
    pub previous: Option<String>,
}

#[derive(Serialize)]
struct Context<'a> {
    forge: Option<&'static str>,
    nested: bool,
    heading_level: usize,
    release: ReleaseContext<'a>,
    date: &'a str,
    repo_url: Option<&'a str>,
    entries: Vec<EntryContext<'a>>,
    groups: Vec<GroupContext<'a>>,
}

#[derive(Serialize)]
struct ReleaseContext<'a> {
    name: &'a str,
    path: String,
    previous_version: String,
    version: String,
    bump: String,
    tag: Option<&'a str>,
    previous_tag: Option<&'a str>,
}

#[derive(Serialize, Clone)]
struct EntryContext<'a> {
    text: String,
    summary: &'a str,
    body: &'a str,
    kind: &'a str,
    scope: Option<&'a str>,
    bump: String,
    group: Option<&'a str>,
    pr: Option<u64>,
    pr_url: Option<String>,
    commit: Option<&'a str>,
    commit_url: Option<String>,
    author: Option<&'a str>,
    inherited_from: Option<&'a str>,
    generated: bool,
}

#[derive(Serialize)]
struct GroupContext<'a> {
    title: Option<String>,
    entries: Vec<EntryContext<'a>>,
}

/// Replaces each release's `changelog` with the template's output. Fails on
/// the first release the template can't render, or whose output would
/// split its version section when the changelog is read back.
pub fn apply(plan: &mut ReleasePlan, inputs: &Inputs) -> anyhow::Result<()> {
    let linker = Linker::new(&inputs.config.changelog);
    let forge = linker.as_ref().and_then(Linker::repo).map(|r| r.forge);
    let mut env = template::environment(forge);
    let link = linker.clone();
    env.add_filter("linkify", move |text: &str| {
        link.as_ref()
            .map_or_else(|| text.to_string(), |l| l.linkify(text))
    });
    let source = template::normalize(inputs.source);
    let compiled = env
        .template_from_named_str(inputs.name, &source)
        .map_err(|e| template::error(&e))?;
    let no_tags = Tags::default();
    let mut rendered = Vec::with_capacity(plan.releases.len());
    for release in &plan.releases {
        let tags = inputs.tags.get(&release.name).unwrap_or(&no_tags);
        let ctx = context(release, inputs, linker.as_ref(), tags);
        let text = compiled
            .render(Value::from(Serde(&ctx)))
            .map_err(|e| template::error(&e))?;
        let text = text.trim_matches(['\n', '\r', ' ', '\t']).to_string();
        check_read_back(&text, inputs.name, release)?;
        rendered.push(text);
    }
    for (release, text) in plan.releases.iter_mut().zip(rendered) {
        release.changelog = text;
    }
    Ok(())
}

fn context<'a>(
    release: &'a PlannedRelease,
    inputs: &'a Inputs,
    linker: Option<&'a Linker>,
    tags: &'a Tags,
) -> Context<'a> {
    let config = inputs.config;
    let entry = |e: &'a ReleaseEntry| entry_context(e, config, linker);
    let groups = shown_groups(&release.entries, config)
        .into_iter()
        .map(|(title, list)| GroupContext {
            title,
            entries: list.into_iter().map(entry).collect(),
        })
        .collect();
    let entries = release
        .entries
        .iter()
        .filter(|e| is_shown(e, config))
        .map(entry)
        .collect();
    Context {
        forge: linker.and_then(Linker::repo).map(|r| r.forge.name()),
        nested: inputs.nested,
        heading_level: if inputs.nested { 4 } else { 3 },
        release: ReleaseContext {
            name: &release.name,
            path: release.path.to_string_lossy().replace('\\', "/"),
            previous_version: release.previous_version.to_string(),
            version: release.version.to_string(),
            bump: release.bump.to_string(),
            tag: tags.tag.as_deref(),
            previous_tag: tags.previous.as_deref(),
        },
        date: inputs.date,
        repo_url: linker.and_then(Linker::repo).map(|r| r.url.as_str()),
        entries,
        groups,
    }
}

fn entry_context<'a>(
    e: &'a ReleaseEntry,
    config: &Config,
    linker: Option<&Linker>,
) -> EntryContext<'a> {
    let repo = linker.and_then(Linker::repo);
    let origin = e.origin.as_ref();
    let pr = origin.and_then(|o| o.pr);
    EntryContext {
        text: e.text(config, linker),
        summary: &e.summary,
        body: e.body(),
        kind: &e.kind,
        scope: e.scope.as_deref(),
        bump: e.bump.to_string(),
        group: e.group.as_deref(),
        pr,
        pr_url: repo.zip(pr).map(|(r, n)| r.pr_url(n)),
        commit: origin.map(|o| o.commit.as_str()),
        commit_url: repo.zip(origin).map(|(r, o)| r.commit_url(&o.commit)),
        author: origin.map(|o| o.author.as_str()),
        inherited_from: e.inherited_from.as_deref(),
        generated: e.generated,
    }
}

/// Whether the default layout lists the entry: a grouped changelog leaves
/// out empty bodies, and either kind leaves out a `skip` group's entries.
fn is_shown(e: &ReleaseEntry, config: &Config) -> bool {
    if config.changelog.is_grouped() {
        !e.skip && !e.raw().trim().is_empty()
    } else {
        e.group.is_none() || !e.skip
    }
}

/// The entries per heading in the order the default layout writes them. A
/// grouped changelog has the groups in their configured order, then the
/// fallback group; an ungrouped one has the entries no `from` group takes
/// first, under no heading, then each `from` group.
fn shown_groups<'a>(
    entries: &'a [ReleaseEntry],
    config: &Config,
) -> Vec<(Option<String>, Vec<&'a ReleaseEntry>)> {
    let changelog = &config.changelog;
    let grouped = changelog.is_grouped();
    let configured: Vec<String> = if grouped {
        groups::groups(changelog)
            .into_iter()
            .map(|g| g.title)
            .collect()
    } else {
        changelog
            .from_groups()
            .into_iter()
            .map(|g| g.title.clone())
            .collect()
    };
    let mut titles: Vec<Option<String>> = Vec::new();
    if !grouped {
        titles.push(None);
    }
    for title in configured {
        if !titles.contains(&Some(title.clone())) {
            titles.push(Some(title));
        }
    }
    if grouped {
        titles.push(None);
    }
    titles
        .into_iter()
        .filter_map(|title| {
            let list: Vec<&ReleaseEntry> = entries
                .iter()
                .filter(|e| is_shown(e, config) && e.group == title)
                .collect();
            if list.is_empty() {
                return None;
            }
            let shown = match title {
                None if grouped => Some(FALLBACK_TITLE.to_string()),
                title => title,
            };
            Some((shown, list))
        })
        .collect()
}

/// Release notes and the next run find a version's notes by its heading
/// and stop at the next version heading, Unreleased heading or version link
/// reference, so the output can't have one outside code.
fn check_read_back(text: &str, name: &str, release: &PlannedRelease) -> anyhow::Result<()> {
    for ((n, line), fenced) in text.lines().enumerate().zip(fenced_lines(text)) {
        let line = line.trim_end_matches([' ', '\t', '\r']);
        if !fenced && is_section_end(line) {
            anyhow::bail!(
                "{name}: line {} of the text for {} {} is {line:?}, which would end the \
                 version's section when the release notes are read back; change it or put \
                 it in a code block",
                n + 1,
                if release.name.is_empty() {
                    "version"
                } else {
                    &release.name
                },
                release.version,
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::changeset::types::{BumpLevel, Changeset, Origin};
    use crate::config::ChangelogGroup;
    use crate::package::types::{Package, PackageType, Version};
    use crate::release::plan::assemble;

    fn group(title: &str, kind: &str, skip: bool) -> ChangelogGroup {
        ChangelogGroup {
            title: title.to_string(),
            types: vec![kind.to_string()],
            pattern: None,
            skip,
            from: None,
        }
    }

    fn pkg(name: &str, path: &str) -> Package {
        Package {
            name: name.to_string(),
            path: path.into(),
            package_type: PackageType::Npm,
            version: Version::new(1, 0, 0),
        }
    }

    fn cs(name: &str, pkgs: &[&str], kind: &str, body: &str, pr: Option<u64>) -> Changeset {
        Changeset {
            packages: pkgs
                .iter()
                .map(|p| (p.to_string(), BumpLevel::Minor))
                .collect(),
            body: body.to_string(),
            filename: Some(name.to_string()),
            kind: Some(kind.to_string()),
            scope: None,
            origin: Some(Origin {
                commit: format!("{name:0<40}"),
                author: "Ada".to_string(),
                pr,
            }),
        }
    }

    fn sample(config: &Config) -> ReleasePlan {
        assemble(
            &[
                cs("a", &["@d/ui"], "feat", "Add a button", Some(4)),
                cs("b", &["@d/ui"], "fix", "Fix the focus ring", None),
                cs(
                    "c",
                    &["@d/ui"],
                    "feat",
                    "Add a menu\n\nWith keyboard support.",
                    Some(9),
                ),
            ],
            &[pkg("@d/ui", "packages/ui")],
            config,
            None,
        )
    }

    fn render(config: &Config, source: &str, nested: bool) -> anyhow::Result<String> {
        let mut plan = sample(config);
        let mut tags = BTreeMap::new();
        tags.insert(
            "@d/ui".to_string(),
            Tags {
                tag: Some("@d/ui@v1.1.0".to_string()),
                previous: Some("@d/ui@v1.0.0".to_string()),
            },
        );
        apply(
            &mut plan,
            &Inputs {
                config,
                source,
                name: "changelog template",
                date: "2026-12-08",
                nested,
                tags: &tags,
            },
        )?;
        Ok(plan.releases.remove(0).changelog)
    }

    const DEFAULT_UNGROUPED: &str = "\
{% for g in groups %}
{% if g.title %}{{ '#' * heading_level }} {{ g.title }}\n\n{% endif %}
{{ g.entries | map(attribute='text') | join('\n\n') }}
{% if not loop.last %}\n\n{% endif %}
{% endfor %}";

    #[test]
    fn entry_text_reproduces_the_ungrouped_layout() {
        let config = Config::default();
        let default = sample(&config).releases.remove(0).changelog;
        assert_eq!(render(&config, DEFAULT_UNGROUPED, false).unwrap(), default);
    }

    #[test]
    fn groups_reproduce_the_grouped_layout_in_order() {
        let mut config = Config::default();
        config.changelog.group = true;
        config.changelog.links = true;
        config.changelog.repo_url = Some("https://github.com/o/r".to_string());
        let default = sample(&config).releases.remove(0).changelog;
        let source = "\
{% for g in groups %}
{% set texts = g.entries | map(attribute='text') | list %}
{% set loose = '\n\n' in texts | join('|') %}
{{ '#' * heading_level }} {{ g.title }}\n\n{{ texts | join('\n\n' if loose else '\n') }}
{% if not loop.last %}\n\n{% endif %}
{% endfor %}";
        assert_eq!(render(&config, source, false).unwrap(), default);
        assert!(default.starts_with("### Features"), "{default}");
    }

    #[test]
    fn the_context_has_the_release_tags_and_links() {
        let mut config = Config::default();
        config.changelog.links = true;
        config.changelog.repo_url = Some("https://dev.azure.com/o/p/_git/r".to_string());
        let out = render(
            &config,
            "{{ forge }} {{ release.tag }} {{ release.previous_tag }} {{ date }} {{ heading_level }}\n\
             {% for e in entries %}{{ e.summary | upper_first }} {{ e.pr | pr_ref if e.pr else '-' }} {{ e.author }}\n{% endfor %}\
             {{ repo_url }}/compare/{{ release.previous_tag }}...{{ release.tag }}",
            true,
        )
        .unwrap();
        assert_eq!(
            out,
            "azure_devops @d/ui@v1.1.0 @d/ui@v1.0.0 2026-12-08 4\n\
             Add a button !4 Ada\n\
             Fix the focus ring - Ada\n\
             Add a menu !9 Ada\n\
             https://dev.azure.com/o/p/_git/r/compare/@d/ui@v1.0.0...@d/ui@v1.1.0"
        );
    }

    #[test]
    fn without_links_there_is_no_forge_and_linkify_changes_nothing() {
        let out = render(
            &Config::default(),
            "{{ forge }}|{{ repo_url }}|{{ 'Fixes #3' | linkify }}|{{ entries[0].pr_url }}",
            false,
        )
        .unwrap();
        assert_eq!(out, "None|None|Fixes #3|None");
    }

    #[test]
    fn linkify_adds_issue_links_when_links_is_on() {
        let mut config = Config::default();
        config.changelog.links = true;
        config.changelog.repo_url = Some("https://github.com/o/r".to_string());
        assert_eq!(
            render(&config, "{{ 'Fixes #3' | linkify }}", false).unwrap(),
            "Fixes [#3](https://github.com/o/r/issues/3)"
        );
    }

    #[test]
    fn skipped_entries_are_left_out() {
        let mut config = Config::default();
        config.changelog.groups = vec![
            group("Fixes", "fix", true),
            group("Features", "feat", false),
        ];
        let out = render(
            &config,
            "{% for g in groups %}{{ g.title }}: {{ g.entries | length }} {% endfor %}{{ entries | length }}",
            false,
        )
        .unwrap();
        assert_eq!(out, "Features: 2 2");
    }

    #[test]
    fn the_output_is_trimmed() {
        assert_eq!(
            render(&Config::default(), "\n\n  x  \n\n", false).unwrap(),
            "x"
        );
    }

    #[test]
    fn a_line_that_ends_the_section_is_refused_outside_code() {
        for line in ["## 1.2.0", "## Unreleased", "[1.0.0]: https://x"] {
            let err = render(&Config::default(), &format!("ok\n{line}\n"), false)
                .unwrap_err()
                .to_string();
            assert!(err.contains("line 2 of the text for @d/ui 1.1.0"), "{err}");
        }
        let fenced = render(&Config::default(), "```\n## 1.2.0\n```", false).unwrap();
        assert_eq!(fenced, "```\n## 1.2.0\n```");
    }

    #[test]
    fn template_errors_name_the_template_and_line() {
        let err = render(&Config::default(), "ok\n{% for %}", false).unwrap_err();
        assert!(
            format!("{err:#}").contains("changelog template:2"),
            "{err:#}"
        );
        let err = render(&Config::default(), "{{ entries[0].sumary }}", false).unwrap_err();
        assert!(format!("{err:#}").contains("undefined"), "{err:#}");
    }

    #[test]
    fn copied_entries_name_their_package() {
        let config = Config::default();
        let mut plan = sample(&config);
        let mut copied = ReleaseEntry::for_test("copied");
        copied.inherited_from = Some("@d/tokens".to_string());
        plan.releases[0].entries.push(copied);
        apply(
            &mut plan,
            &Inputs {
                config: &config,
                source: "{{ entries | map(attribute='inherited_from') | select | join(',') }}",
                name: "changelog template",
                date: "d",
                nested: false,
                tags: &BTreeMap::new(),
            },
        )
        .unwrap();
        assert_eq!(plan.releases[0].changelog, "@d/tokens");
    }

    /// The example in the configuration docs, so the docs show what it
    /// really writes.
    fn docs_example() -> String {
        let docs = include_str!("../../docs/content/docs/configuration.mdx");
        let section = &docs[docs.find("### Changelog template").unwrap()..];
        let start = section.find("```jinja\n").unwrap() + "```jinja\n".len();
        section[start..start + section[start..].find("```").unwrap()].to_string()
    }

    #[test]
    fn the_docs_example_in_a_shared_monorepo_changelog() {
        let mut config = Config::default();
        config.changelog.group = true;
        config.changelog.links = true;
        config.changelog.repo_url = Some("https://github.com/o/r".to_string());
        let out = render(&config, &docs_example(), true).unwrap();
        insta::assert_snapshot!(out);
    }

    #[test]
    fn the_tera_forms_the_docs_name_work() {
        let out = template::environment(None)
            .render_str(
                "{{ 'a\nb' | split('\n') | first }} {{ items | selectattr('breaking') | length }}",
                minijinja::context! { items => vec![
                    minijinja::context! { breaking => true },
                    minijinja::context! { breaking => false },
                ] },
            )
            .unwrap();
        assert_eq!(out, "a 1");
    }
}
