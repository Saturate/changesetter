//! A changelog template renders the text under each new version heading.
//! The heading itself, and the none-bump notes after the entries, stay with
//! the generator, since the release notes and the next run read the
//! changelog back by them.

use std::collections::BTreeMap;
use std::path::Path;

use minijinja::Value;
use minijinja::value::Serde;
use serde::Serialize;

use crate::changelog::generator::is_section_end;
use crate::changelog::groups::{self, FALLBACK_TITLE};
use crate::changelog::links::Linker;
use crate::config::Config;
use crate::release::plan::{
    PlannedRelease, ReleaseEntry, ReleasePlan, demote_entry_headings, without_dependency_list,
};
use crate::template;

/// What a template needs besides the plan.
pub struct Inputs<'a> {
    pub config: &'a Config,
    /// For package paths relative to the repo root.
    pub repo_root: &'a Path,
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
    work_items: Vec<crate::template::WorkItem>,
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

/// Replaces each release's `changelog` with the template's output, and its
/// `pr_text` with a second render that leaves out the "Updated dependencies"
/// entry. Fails on the first release the template can't render, or whose
/// output would split its version section when the changelog is read back.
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
        let text = trim(&text);
        check_read_back(&text, inputs, release)?;
        if text.is_empty() && !ctx.entries.is_empty() {
            eprintln!(
                "warning: {}: the text for {} is empty, so its version heading has no notes",
                inputs.name,
                label(release)
            );
        }
        let pr_text = match without_dependency_list(&release.entries) {
            None => text.clone(),
            // Only the list: the version PR gives this release no details
            // section, so there's nothing to render.
            Some(own) if own.is_empty() => String::default(),
            Some(own) => {
                let own = PlannedRelease {
                    entries: own,
                    ..release.clone()
                };
                let ctx = context(&own, inputs, linker.as_ref(), tags);
                // The changelog text rendered fine; a template that can't
                // render with fewer entries only costs the version PR its
                // shorter text, never the release.
                compiled.render(Value::from(Serde(&ctx))).map_or_else(
                    |e| {
                        eprintln!(
                            "warning: {} failed without the \"Updated dependencies\" entry for {}, so the version PR shows the full text: {}",
                            inputs.name,
                            label(release),
                            template::error(&e)
                        );
                        text.clone()
                    },
                    |t| trim(&t),
                )
            }
        };
        rendered.push((text, pr_text));
    }
    for (release, (text, pr_text)) in plan.releases.iter_mut().zip(rendered) {
        release.changelog = text;
        release.pr_text = pr_text;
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
    // Under a `from` heading in a shared changelog, the default layout moves
    // entry headings a level down so they stay below it.
    let demote = inputs.nested && !config.changelog.is_grouped();
    let groups = shown_groups(&release.entries, config)
        .into_iter()
        .map(|(title, list)| {
            let below_heading = demote && title.is_some();
            GroupContext {
                entries: list
                    .into_iter()
                    .map(|e| {
                        let mut ctx = entry(e);
                        if below_heading {
                            ctx.text = demote_entry_headings(&ctx.text);
                        }
                        ctx
                    })
                    .collect(),
                title,
            }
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
            path: crate::cli::status::repo_relative(inputs.repo_root, &release.path),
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
        work_items: crate::template::work_items(origin, linker),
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

/// Blank lines at the start and whitespace at the end go; the first line's
/// indent stays, since an indented code block starts with it.
fn trim(text: &str) -> String {
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        if !line.trim().is_empty() {
            break;
        }
        start += line.len();
    }
    text[start..].trim_end().to_string()
}

fn label(release: &PlannedRelease) -> String {
    if release.name.is_empty() {
        release.version.to_string()
    } else {
        format!("{} {}", release.name, release.version)
    }
}

/// Release notes and the next run find a version's notes by its heading
/// and stop at the next version heading, Unreleased heading or version link
/// reference; tag notes in a shared changelog also stop at the next line
/// starting `### `. All of them trim trailing whitespace first, and none
/// knows about code blocks, so a line like that anywhere in the text would
/// cut the notes short.
fn check_read_back(text: &str, inputs: &Inputs, release: &PlannedRelease) -> anyhow::Result<()> {
    for (n, raw) in text.lines().enumerate() {
        let line = raw.trim_end_matches([' ', '\t', '\r']);
        let package_heading = inputs.nested && line.starts_with("### ");
        if !is_section_end(line) && !package_heading {
            continue;
        }
        let ends = if package_heading {
            "the package's notes"
        } else {
            "the version's section"
        };
        let source = release
            .entries
            .iter()
            .find(|e| e.raw().lines().chain(e.body().lines()).any(|l| l == raw))
            .filter(|e| !e.generated);
        let advice = match source {
            Some(e) => format!(
                "it comes from changeset {}.md; change or indent it there",
                e.changeset
            ),
            None if package_heading => {
                "change or indent it (use heading_level for headings inside a release)".to_string()
            }
            None => "change or indent it".to_string(),
        };
        anyhow::bail!(
            "{}: line {} of the text for {} is {line:?}, which would end {ends} when the \
             release notes are read back, even inside a code block; {advice}",
            inputs.name,
            n + 1,
            label(release),
        );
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
                work_items: std::collections::BTreeSet::default(),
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
            &[pkg("@d/ui", "/repo/packages/ui")],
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
                repo_root: Path::new("/repo"),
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
            "{{ forge }} {{ release.path }} {{ release.tag }} {{ release.previous_tag }} {{ date }} {{ heading_level }}\n\
             {% for e in entries %}{{ e.summary | upper_first }} {{ e.pr | pr_ref if e.pr else '-' }} {{ e.author }}\n{% endfor %}\
             {{ repo_url }}/compare/{{ release.previous_tag }}...{{ release.tag }}",
            true,
        )
        .unwrap();
        assert_eq!(
            out,
            "azure_devops packages/ui @d/ui@v1.1.0 @d/ui@v1.0.0 2026-12-08 4\n\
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
    fn blank_lines_around_the_output_go_and_the_first_indent_stays() {
        assert_eq!(
            render(&Config::default(), "\n \n    code  \n\n", false).unwrap(),
            "    code"
        );
    }

    #[test]
    fn a_line_that_ends_the_section_is_refused_even_in_code() {
        for text in [
            "ok\n## 1.2.0",
            "ok\n## Unreleased",
            "ok\n[1.0.0]: https://x",
            "```\n## 1.2.0\n```",
        ] {
            let err = render(&Config::default(), text, false)
                .unwrap_err()
                .to_string();
            assert!(err.contains("of the text for @d/ui 1.1.0"), "{err}");
            assert!(err.contains("the version's section"), "{err}");
        }
        assert_eq!(
            render(&Config::default(), "ok\n    ## 1.2.0", false).unwrap(),
            "ok\n    ## 1.2.0"
        );
    }

    #[test]
    fn a_package_heading_is_refused_only_in_a_shared_changelog() {
        let err = render(&Config::default(), "### Features\n\n- x", true)
            .unwrap_err()
            .to_string();
        assert!(err.contains("the package's notes"), "{err}");
        assert!(err.contains("heading_level"), "{err}");
        assert_eq!(
            render(&Config::default(), "- a\n### {{ '' }}\n- b", true).unwrap(),
            "- a\n### \n- b"
        );
        assert_eq!(
            render(&Config::default(), "### Features\n\n- x", false).unwrap(),
            "### Features\n\n- x"
        );
    }

    #[test]
    fn a_refused_line_from_a_changeset_names_it() {
        let config = Config::default();
        let mut plan = sample(&config);
        plan.releases[0].entries.push(
            ReleaseEntry::for_test("setup").with_body("Run:\n\n```sh\n### Install deps\n```"),
        );
        let err = apply(
            &mut plan,
            &Inputs {
                config: &config,
                repo_root: Path::new("/repo"),
                source: "{% for e in entries %}{{ e.text }}\n\n{% endfor %}",
                name: "changelog template",
                date: "d",
                nested: true,
                tags: &BTreeMap::new(),
            },
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("changeset setup.md"), "{err}");
        assert!(!err.contains("heading_level"), "{err}");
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
    fn entry_headings_under_a_from_group_move_down_in_a_shared_changelog() {
        let mut config = Config::default();
        config.changelog.groups = vec![ChangelogGroup {
            title: "From tokens".to_string(),
            types: Vec::new(),
            pattern: None,
            skip: false,
            from: Some("@d/tokens".to_string()),
        }];
        let mut plan = sample(&config);
        let mut copied = ReleaseEntry::for_test("copied").with_body("#### New colours");
        copied.inherited_from = Some("@d/tokens".to_string());
        copied.group = Some("From tokens".to_string());
        plan.releases[0].entries.push(copied);
        let expected = crate::release::plan::release_changelog_for_test(
            &plan.releases[0].entries,
            &config,
            true,
        );
        apply(
            &mut plan,
            &Inputs {
                config: &config,
                repo_root: Path::new("/repo"),
                source: DEFAULT_UNGROUPED,
                name: "changelog template",
                date: "d",
                nested: true,
                tags: &BTreeMap::new(),
            },
        )
        .unwrap();
        assert_eq!(plan.releases[0].changelog, expected);
        assert!(expected.contains("##### New colours"), "{expected}");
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
                repo_root: Path::new("/repo"),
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
        let docs = include_str!("../../docs/content/docs/configuration.mdx").replace("\r\n", "\n");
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
                "{{ 'a\nb' | split('\n') | first }} {{ items | selectattr('kind', 'eq', 'breaking') | list | length }}",
                minijinja::context! { items => vec![
                    minijinja::context! { kind => "breaking" },
                    minijinja::context! { kind => "fix" },
                ] },
            )
            .unwrap();
        assert_eq!(out, "a 1");
    }
}
