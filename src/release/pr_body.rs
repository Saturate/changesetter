//! The version PR's description: what merging it releases, written as the
//! changelog will read, for the person approving the release. It's rendered
//! from a minijinja template, and the length limit is applied here because a
//! template can't measure its own output.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::LazyLock;

use minijinja::Value;
use minijinja::value::Serde;
use serde::Serialize;

use crate::changelog::links::{Forge, Linker};
use crate::config::{Config, glob_match};
use crate::release::plan::{PlannedRelease, ReleaseEntry, ReleasePlan};
use crate::template;

/// Azure DevOps rejects a pull request description over 4000 characters.
pub const AZURE_LIMIT: usize = 4000;
/// GitHub's limit on a pull request body.
pub const GITHUB_LIMIT: usize = 65536;

/// Today's layout: a section per package, carried-along packages as one line each.
pub const SECTIONS: &str = include_str!("pr_body/sections.md.j2");
/// A table of every release, then details sections, which are what gets cut.
pub const TABLE: &str = include_str!("pr_body/table.md.j2");

const NO_ENTRY: &str = "_No changelog entry._";

/// How to render the description.
#[derive(Debug, Clone)]
pub struct Body<'a> {
    /// Names the template in error messages.
    pub name: &'a str,
    pub template: &'a str,
    pub forge: Forge,
    pub limit: usize,
    /// Release paths are matched relative to this.
    pub root: &'a Path,
    /// `[version_pr] priority`: globs whose details are kept longest, in order.
    pub priority: &'a [String],
    /// `[version_pr] concise`: globs for releases listed without details.
    pub concise: &'a [String],
    /// For each entry's `text` and links, as the changelog writes them.
    pub config: &'a Config,
}

/// The config `Body::sections` and `Body::table` start from.
static DEFAULT_CONFIG: LazyLock<Config> = LazyLock::new(Config::default);

impl Body<'static> {
    pub fn sections(forge: Forge, limit: usize) -> Self {
        Self {
            name: "sections preset",
            template: SECTIONS,
            forge,
            limit,
            root: Path::new(""),
            priority: &[],
            concise: &[],
            config: &DEFAULT_CONFIG,
        }
    }

    pub fn table(forge: Forge, limit: usize) -> Self {
        Self {
            name: "table preset",
            template: TABLE,
            forge,
            limit,
            root: Path::new(""),
            priority: &[],
            concise: &[],
            config: &DEFAULT_CONFIG,
        }
    }
}

/// What a template sees, and what `--print-context` prints.
#[derive(Debug, Clone, Serialize)]
pub struct Context {
    pub forge: &'static str,
    pub limit: usize,
    pub releases: Vec<ReleaseContext>,
    /// Details sections in plan order, one per distinct text without the
    /// dependency list, so packages with the same text share one. Cut
    /// sections are left out.
    pub details: Vec<DetailContext>,
    pub notes: Vec<NoteContext>,
    /// Names of packages whose details were cut to fit the limit.
    pub omitted: Vec<String>,
    /// Whether merging leaves pre mode, even with nothing to release.
    pub leaves_pre: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReleaseContext {
    pub name: String,
    /// `name`, or `path` when the release has no name.
    pub display_name: String,
    pub path: String,
    pub label: String,
    pub previous_version: String,
    pub version: String,
    pub bump: String,
    pub changelog: String,
    pub carried_along: bool,
    pub concise: bool,
    pub details_cut: bool,
    pub prs: Vec<u64>,
    pub entries: Vec<EntryContext>,
}

/// The same fields a changelog template's entries have, plus
/// `dependency_list` and `skip`, so a version PR template can lay out each
/// release from its entries instead of the finished text.
#[derive(Debug, Clone, Serialize)]
pub struct EntryContext {
    pub text: String,
    pub summary: String,
    pub body: String,
    pub kind: String,
    pub scope: Option<String>,
    pub bump: String,
    pub group: Option<String>,
    pub pr: Option<u64>,
    pub pr_url: Option<String>,
    pub work_items: Vec<crate::template::WorkItem>,
    pub commit: Option<String>,
    pub commit_url: Option<String>,
    pub author: Option<String>,
    pub inherited_from: Option<String>,
    pub generated: bool,
    /// The "Updated dependencies" list changesetter writes for a dependent.
    pub dependency_list: bool,
    /// Left out of the changelog by a `skip` group.
    pub skip: bool,
}

fn entry_context(e: &ReleaseEntry, config: &Config, linker: Option<&Linker>) -> EntryContext {
    let repo = linker.and_then(Linker::repo);
    let origin = e.origin.as_ref();
    let pr = origin.and_then(|o| o.pr);
    EntryContext {
        text: e.text(config, linker),
        summary: e.summary.clone(),
        body: e.body().to_string(),
        kind: e.kind.clone(),
        scope: e.scope.clone(),
        bump: e.bump.to_string(),
        group: e.group.clone(),
        pr,
        pr_url: repo.zip(pr).map(|(r, n)| r.pr_url(n)),
        work_items: crate::template::work_items(origin, linker),
        commit: origin.map(|o| o.commit.clone()),
        commit_url: repo.zip(origin).map(|(r, o)| r.commit_url(&o.commit)),
        author: origin.map(|o| o.author.clone()),
        inherited_from: e.inherited_from.clone(),
        generated: e.generated,
        dependency_list: e.is_dependency_list(),
        skip: e.skip,
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct DetailContext {
    pub names: Vec<String>,
    pub labels: Vec<String>,
    pub body: String,
    /// Every member's entries, each changeset once, without the dependency
    /// lists `body` leaves out. Members share `body`, which has no PRs or
    /// authors unless the changelog is grouped with links, so those can
    /// differ per member and only this list has them all. A member's own
    /// bump and dependency list are in its release.
    pub entries: Vec<EntryContext>,
}

#[derive(Debug, Clone, Serialize)]
pub struct NoteContext {
    pub title: String,
    pub summary: String,
    pub pr: Option<u64>,
}

/// Entries changesetter writes itself when a dependency bump cascades, or a
/// fixed group pulls a package along, rather than from a changeset.
fn is_carried_along(release: &PlannedRelease) -> bool {
    // Copied entries a `skip` group hides add nothing to read either.
    !release.entries.is_empty()
        && release
            .entries
            .iter()
            .all(|e| e.generated || (e.skip && e.inherited_from.is_some()))
}

fn label(release: &PlannedRelease) -> String {
    let name = if release.name.is_empty() {
        String::default()
    } else {
        format!("{} ", release.name)
    };
    format!("{name}{} → {}", release.previous_version, release.version)
}

/// The release's text without the dependency list, or with it when that's
/// all there is to read.
fn details_text(release: &PlannedRelease) -> String {
    [&release.pr_text, &release.changelog]
        .into_iter()
        .map(|t| t.trim())
        .find(|t| !t.is_empty())
        .unwrap_or(NO_ENTRY)
        .to_string()
}

/// A release's path relative to `root`, with `/` separators, `.` for the
/// root itself.
fn relative_path(release: &PlannedRelease, root: &Path) -> String {
    crate::cli::status::repo_relative(root, &release.path)
}

/// The name, or the path for a release without one, such as a Cargo
/// workspace root versioned through `[workspace.package]`.
fn display_name(release: &PlannedRelease, root: &Path) -> String {
    if release.name.is_empty() {
        relative_path(release, root)
    } else {
        release.name.clone()
    }
}

fn matches_any(patterns: &[String], release: &PlannedRelease, root: &Path) -> bool {
    let path = relative_path(release, root);
    patterns
        .iter()
        .any(|p| glob_match(p, &release.name) || glob_match(p, &path))
}

fn is_concise(release: &PlannedRelease, body: &Body) -> bool {
    matches_any(body.concise, release, body.root)
}

/// Releases that get a details section, grouped by identical text, as
/// indexes into `plan.releases`.
fn detail_groups(plan: &ReleasePlan, body: &Body) -> Vec<Vec<usize>> {
    let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
    for (i, r) in plan.releases.iter().enumerate() {
        if is_carried_along(r) || is_concise(r, body) {
            continue;
        }
        let text = details_text(r);
        match groups.iter_mut().find(|(t, _)| *t == text) {
            Some((_, members)) => members.push(i),
            None => groups.push((text, vec![i])),
        }
    }
    groups.into_iter().map(|(_, members)| members).collect()
}

/// Detail groups ordered so popping from the end cuts the last section of
/// the least important `priority` group first. Releases no glob matches rank after every group.
/// A group shared across priorities ranks with its most important member.
fn cut_order(plan: &ReleasePlan, body: &Body) -> Vec<Vec<usize>> {
    let rank = |i: usize| {
        let r = &plan.releases[i];
        body.priority
            .iter()
            .position(|p| matches_any(std::slice::from_ref(p), r, body.root))
            .unwrap_or(body.priority.len())
    };
    let mut groups = detail_groups(plan, body);
    groups.sort_by_key(|members| members.iter().map(|&i| rank(i)).min());
    groups
}

/// The template context with the releases in `cut` left out of the details.
pub fn context(plan: &ReleasePlan, body: &Body, cut: &BTreeSet<usize>) -> Context {
    let config = body.config;
    let linker = Linker::new(&config.changelog);
    let releases = plan
        .releases
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let mut prs: Vec<u64> = Vec::new();
            for pr in r.entries.iter().filter_map(|e| e.origin.as_ref()?.pr) {
                if !prs.contains(&pr) {
                    prs.push(pr);
                }
            }
            ReleaseContext {
                name: r.name.clone(),
                display_name: display_name(r, body.root),
                path: relative_path(r, body.root),
                label: label(r),
                previous_version: r.previous_version.to_string(),
                version: r.version.to_string(),
                bump: r.bump.to_string(),
                changelog: r.changelog.trim().to_string(),
                carried_along: is_carried_along(r),
                concise: is_concise(r, body),
                details_cut: cut.contains(&i),
                prs,
                entries: r
                    .entries
                    .iter()
                    .map(|e| entry_context(e, config, linker.as_ref()))
                    .collect(),
            }
        })
        .collect();
    let mut details = Vec::new();
    let mut omitted = Vec::new();
    for members in detail_groups(plan, body) {
        let names: Vec<String> = members
            .iter()
            .map(|&i| display_name(&plan.releases[i], body.root))
            .collect();
        if members.iter().any(|i| cut.contains(i)) {
            omitted.extend(names);
            continue;
        }
        let mut seen: Vec<(&str, Option<&str>)> = Vec::new();
        let mut entries = Vec::new();
        for e in members
            .iter()
            .flat_map(|&i| &plan.releases[i].entries)
            .filter(|e| !e.is_dependency_list())
        {
            let key = (e.changeset.as_str(), e.inherited_from.as_deref());
            if !seen.contains(&key) {
                seen.push(key);
                entries.push(entry_context(e, config, linker.as_ref()));
            }
        }
        details.push(DetailContext {
            names,
            labels: members.iter().map(|&i| label(&plan.releases[i])).collect(),
            body: details_text(&plan.releases[members[0]]),
            entries,
        });
    }
    let notes = plan
        .none_entries
        .iter()
        .filter(|n| !n.title.trim().is_empty())
        .map(|n| NoteContext {
            title: n.title.trim().to_string(),
            summary: n.summary.clone(),
            pr: n.origin.as_ref().and_then(|o| o.pr),
        })
        .collect();
    Context {
        forge: body.forge.name(),
        limit: body.limit,
        releases,
        details,
        notes,
        omitted,
        leaves_pre: plan.leaves_pre,
    }
}

/// Renders the description within `body.limit` UTF-16 code units. When it
/// doesn't fit, details sections are cut from the end, a section shared by
/// several packages as one, and rendered again; the template names what was
/// cut through `omitted`. Text still over the limit is truncated.
pub fn render(plan: &ReleasePlan, body: &Body) -> anyhow::Result<String> {
    let mut env = template::environment(Some(body.forge));
    // The changelog template has it, and its lines get copied here.
    let linker = Linker::new(&body.config.changelog);
    env.add_filter("linkify", move |text: &str| {
        linker
            .as_ref()
            .map_or_else(|| text.to_string(), |l| l.linkify(text))
    });
    let source = template::normalize(body.template);
    let compiled = env
        .template_from_named_str(body.name, &source)
        .map_err(|e| template::error(&e))?;
    let render_with = |cut: &BTreeSet<usize>| -> anyhow::Result<String> {
        let ctx = context(plan, body, cut);
        Ok(compiled
            .render(Value::from(Serde(&ctx)))
            .map_err(|e| template::error(&e))?
            .trim_end()
            .to_string())
    };
    let mut cut = BTreeSet::new();
    let full = render_with(&cut)?;
    if len(&full) <= body.limit {
        return Ok(full);
    }
    let mut cut_order = cut_order(plan, body);
    let everything: BTreeSet<usize> = cut_order.iter().flatten().copied().collect();
    if len(&render_with(&everything)?) > body.limit {
        return Ok(truncate(&full, body.limit));
    }
    while let Some(members) = cut_order.pop() {
        cut.extend(members);
        let out = render_with(&cut)?;
        if len(&out) <= body.limit {
            return Ok(out);
        }
    }
    unreachable!("cutting every details section fits, checked above")
}

const TRUNCATED: &str = "\n\n_Truncated to fit the description limit. The changelog files in this PR have every entry._";

/// Cuts `text` to `limit` units, at the end of a line where there is one,
/// closes a code block or HTML comment the cut leaves open, and says it was
/// truncated. Used when the parts no cut can shorten, like the list of
/// releases, are over the limit.
fn truncate(text: &str, limit: usize) -> String {
    let mut reserved = 0;
    loop {
        let room = limit.saturating_sub(len(TRUNCATED) + reserved);
        if room == 0 {
            return take_units(TRUNCATED.trim_start(), limit);
        }
        let taken = take_units(text, room);
        let kept = whole_lines(text, &taken);
        let mut close = crate::changelog::markdown::unclosed_fence(kept)
            .map(|(c, run)| format!("\n{}", c.to_string().repeat(run)));
        if let Some(closer) = crate::changelog::markdown::unclosed_html_comment(kept) {
            close
                .get_or_insert_default()
                .push_str(&format!("\n{closer}"));
        }
        if kept.is_empty() {
            return take_units(TRUNCATED.trim_start(), limit);
        }
        let needed = close.as_deref().map_or(0, len);
        if needed <= reserved {
            return format!("{kept}{}{TRUNCATED}", close.unwrap_or_default());
        }
        reserved = needed;
    }
}

/// `taken`, a prefix of `text`, cut back to the end of its last whole line,
/// and back past a code fence that would open on that line with nothing in it.
fn whole_lines<'a>(text: &str, taken: &'a str) -> &'a str {
    let ends_a_line = taken.len() == text.len() || text[taken.len()..].starts_with(['\n', '\r']);
    let mut kept = match taken.rfind('\n') {
        _ if ends_a_line => taken.trim_end(),
        Some(end) => taken[..end].trim_end(),
        None => taken,
    };
    loop {
        let (before, last) = kept.rsplit_once('\n').unwrap_or(("", kept));
        let opens_empty_block = crate::changelog::markdown::fence_marker(last).is_some()
            && crate::changelog::markdown::unclosed_fence(kept).is_some()
            && crate::changelog::markdown::unclosed_fence(before).is_none();
        if !opens_empty_block {
            return kept;
        }
        kept = before.trim_end();
    }
}

fn take_units(text: &str, limit: usize) -> String {
    let mut used = 0;
    text.chars()
        .take_while(|c| {
            used += c.len_utf16();
            used <= limit
        })
        .collect()
}

/// Length as Azure DevOps and GitHub count it: UTF-16 code units, so an
/// emoji counts twice.
fn len(text: &str) -> usize {
    text.encode_utf16().count()
}

#[cfg(test)]
mod tests {
    use super::*;

    const INTRO: &str = "This PR was opened by [changesetter](https://github.com/Saturate/changesetter). Merging it releases the packages below.";

    fn render(p: &ReleasePlan, limit: usize) -> String {
        super::render(p, &Body::sections(Forge::AzureDevOps, limit)).unwrap()
    }
    use crate::changeset::types::BumpLevel;
    use crate::package::types::Version;
    use crate::release::plan::NoneEntry;

    fn release(name: &str, from: &str, to: &str, changelog: &str, ids: &[&str]) -> PlannedRelease {
        PlannedRelease {
            name: name.to_string(),
            path: std::path::PathBuf::from("."),
            package_type: None,
            version: Version::parse(to).unwrap(),
            previous_version: Version::parse(from).unwrap(),
            bump: BumpLevel::Patch,
            changelog: changelog.to_string(),
            pr_text: changelog.to_string(),
            changesets: ids.iter().map(|s| s.to_string()).collect(),
            entries: ids
                .iter()
                .map(|id| crate::release::plan::ReleaseEntry::for_test(id))
                .collect(),
        }
    }

    fn plan(releases: Vec<PlannedRelease>, none: &[&str]) -> ReleasePlan {
        ReleasePlan {
            releases,
            none_entries: none
                .iter()
                .map(|t| NoneEntry {
                    title: t.to_string(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
    }

    fn custom(p: &ReleasePlan, template: &str, forge: Forge) -> anyhow::Result<String> {
        super::render(
            p,
            &Body {
                name: "version PR template",
                template,
                ..Body::sections(forge, GITHUB_LIMIT)
            },
        )
    }

    #[test]
    fn a_package_whose_own_entries_are_empty_shows_its_dependency_list() {
        let list = "#### Updated dependencies\n\n- @d/ui@1.0.1";
        let mut own_empty = release("@d/web", "1.0.0", "1.0.1", list, &["web"]);
        own_empty.pr_text = String::default();
        let body = super::render(
            &plan(vec![own_empty], &[]),
            &Body::sections(Forge::GitHub, GITHUB_LIMIT),
        )
        .unwrap();
        assert!(
            body.contains("## @d/web 1.0.0 → 1.0.1\n\n#### Updated dependencies"),
            "{body}"
        );
    }

    #[test]
    fn an_unclosed_html_comment_does_not_hide_the_next_package() {
        let pkg = |name: &str| crate::package::types::Package {
            name: name.to_string(),
            path: std::path::PathBuf::from(format!("/r/{name}")),
            package_type: crate::package::types::PackageType::Npm,
            version: Version::new(1, 0, 0),
        };
        let parse = |text: &str, id: &str| {
            crate::changeset::parser::parse(text, Some(id.to_string())).unwrap()
        };
        let changesets = [
            parse("---\na: minor\n---\n\nA change\n\n<!-- TODO: notes\n", "c1"),
            parse("---\nb: minor\n---\n\nB change\n", "c2"),
        ];
        let p = crate::release::plan::assemble(
            &changesets,
            &[pkg("a"), pkg("b")],
            &crate::config::Config::default(),
            None,
        );
        let body = super::render(&p, &Body::sections(Forge::GitHub, GITHUB_LIMIT)).unwrap();
        let comment = body.find("<!-- TODO").unwrap();
        let closed = body[comment..].find("-->").map(|i| comment + i);
        let next = body.find("B change").unwrap();
        assert!(closed.is_some_and(|c| c < next), "{body}");
    }

    #[test]
    fn a_template_named_like_html_is_not_escaped() {
        let p = plan(
            vec![release(
                "@d/a",
                "1.0.0",
                "1.0.1",
                "Fix <b> & \"quotes\"",
                &["a"],
            )],
            &[],
        );
        let out = super::render(
            &p,
            &Body {
                name: ".changeset/pr.html.j2",
                template: "{% for d in details %}{{ d.body }}{% endfor %}",
                ..Body::sections(Forge::GitHub, GITHUB_LIMIT)
            },
        )
        .unwrap();
        assert_eq!(out, "Fix <b> & \"quotes\"");
    }

    #[test]
    fn a_template_syntax_error_names_the_line() {
        let err = custom(&plan(vec![], &[]), "ok\n{% for %}", Forge::GitHub).unwrap_err();
        assert!(
            format!("{err:#}").contains("version PR template:2"),
            "{err:#}"
        );
    }

    #[test]
    fn a_shared_section_lists_every_members_entries_once() {
        // Same text from different PRs shares a section; the same changeset
        // in two packages is one entry.
        let p = plan(
            vec![
                release_with_prs("@d/a", "Updated translations.", &[1]),
                release_with_prs("@d/b", "Updated translations.", &[2]),
                release_with_prs("@d/c", "Updated translations.", &[1]),
            ],
            &[],
        );
        let body = custom(
            &p,
            "{% for d in details %}{{ d.names|join(',') }}:{% for e in d.entries %}{{ e.pr }} {% endfor %}{% endfor %}",
            Forge::GitHub,
        )
        .unwrap();
        assert_eq!(body, "@d/a,@d/b,@d/c:1 2");
    }

    #[test]
    fn a_version_pr_template_links_issues_as_the_changelog_does() {
        let p = plan(vec![release("@d/a", "1.0.0", "1.0.1", "Fix", &["a"])], &[]);
        let mut config = Config::default();
        config.changelog.links = true;
        config.changelog.repo_url = Some("https://github.com/o/r".to_string());
        let body = super::render(
            &p,
            &Body {
                name: "version PR template",
                template: "{{ 'see #4' | linkify }}",
                config: &config,
                ..Body::sections(Forge::GitHub, GITHUB_LIMIT)
            },
        )
        .unwrap();
        assert_eq!(body, "see [#4](https://github.com/o/r/issues/4)");
    }

    #[test]
    fn a_template_saved_with_crlf_renders_lf() {
        let p = plan(vec![release("@d/a", "1.0.0", "1.0.1", "Fix", &["a"])], &[]);
        let body = custom(
            &p,
            "Intro\r\n\r\n{% for r in releases %}\r\n- {{ r.name }}\r\n{% endfor %}\r\n",
            Forge::GitHub,
        )
        .unwrap();
        assert_eq!(body, "Intro\n\n- @d/a");
    }

    #[test]
    fn an_unknown_variable_is_an_error_not_blank_text() {
        let p = plan(vec![release("@d/a", "1.0.0", "1.0.1", "Fix", &["a"])], &[]);
        let err = custom(
            &p,
            "{% for r in releases %}{{ r.versoin }}{% endfor %}",
            Forge::GitHub,
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("undefined"), "{err:#}");
    }

    #[test]
    fn pr_ref_spells_pull_requests_for_the_forge() {
        let p = plan(vec![], &[]);
        assert_eq!(
            custom(&p, "{{ pr_ref(5) }}", Forge::AzureDevOps).unwrap(),
            "!5"
        );
        assert_eq!(custom(&p, "{{ pr_ref(5) }}", Forge::GitHub).unwrap(), "#5");
    }

    #[test]
    fn releases_list_their_pull_requests_once_each() {
        let mut r = release("@d/a", "1.0.0", "1.0.1", "Fix", &["a", "b", "c"]);
        for (e, pr) in r.entries.iter_mut().zip([Some(3), Some(3), Some(9)]) {
            e.origin = Some(crate::changeset::types::Origin {
                commit: "abc".into(),
                author: "Ada".into(),
                pr,
                work_items: std::collections::BTreeSet::default(),
            });
        }
        let body = custom(
            &plan(vec![r], &[]),
            "{% for r in releases %}{{ r.prs|map('string')|join(' ') }}{% endfor %}",
            Forge::GitHub,
        )
        .unwrap();
        assert_eq!(body, "3 9");
    }

    fn release_with_prs(name: &str, changelog: &str, prs: &[u64]) -> PlannedRelease {
        let ids: Vec<String> = prs.iter().map(|n| format!("cs-{n}")).collect();
        let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
        let mut r = release(name, "1.4.0", "1.5.0", changelog, &ids);
        for (e, n) in r.entries.iter_mut().zip(prs) {
            e.origin = Some(crate::changeset::types::Origin {
                commit: format!("{n:07}"),
                author: "Ada".into(),
                pr: Some(*n),
                work_items: std::collections::BTreeSet::default(),
            });
        }
        r
    }

    fn nineteen_releases() -> ReleasePlan {
        let mut releases = Vec::new();
        for i in 0..6 {
            let text = format!(
                "#### Checkout step {i}\n\n{}",
                "Reworked the form validation and error summary. ".repeat(8)
            );
            releases.push(release_with_prs(
                &format!("@d/app-{i}"),
                &text,
                &[4000 + i, 4010 + i],
            ));
        }
        for i in 0..7 {
            releases.push(release_with_prs(
                &format!("@d/lib-{i}"),
                &format!("#### Fix {i}\n\nFixed an edge case in the date parser."),
                &[4020 + i],
            ));
        }
        for i in 0..6 {
            releases.push(release(
                &format!("@d/site-{i}"),
                "2.0.0",
                "2.0.1",
                "#### Updated dependencies",
                &["dependency-cascade"],
            ));
        }
        plan(releases, &["Moved CI to a new pool"])
    }

    #[test]
    fn the_table_lists_every_release_while_details_are_cut() {
        let p = nineteen_releases();
        let body = super::render(&p, &Body::table(Forge::AzureDevOps, AZURE_LIMIT)).unwrap();
        assert!(len(&body) <= AZURE_LIMIT, "{}", len(&body));
        for r in &p.releases {
            assert!(
                body.contains(&format!("| {} |", r.name)),
                "{} missing\n{body}",
                r.name
            );
        }
        assert!(
            body.contains("| @d/app-0 | 1.4.0 → 1.5.0 | !4000 !4010 |"),
            "{body}"
        );
        assert!(
            body.contains("| @d/site-0 | 2.0.0 → 2.0.1 | dependencies only |"),
            "{body}"
        );
        assert!(body.contains("_Details cut to fit"), "{body}");
        insta::assert_snapshot!(body);
    }

    #[test]
    fn the_table_shows_all_details_when_they_fit() {
        let p = nineteen_releases();
        let body = super::render(&p, &Body::table(Forge::GitHub, GITHUB_LIMIT)).unwrap();
        assert!(
            body.contains("| @d/app-0 | 1.4.0 → 1.5.0 | #4000 #4010 |"),
            "{body}"
        );
        assert!(body.contains("\n## @d/lib-6 1.4.0 → 1.5.0\n"), "{body}");
        assert!(!body.contains("_Details cut"), "{body}");
    }

    fn at(mut r: PlannedRelease, root: &std::path::Path, rel: &str) -> PlannedRelease {
        r.path = root.join(rel);
        r
    }

    fn apps_and_libs(root: &std::path::Path) -> ReleasePlan {
        let long = "y".repeat(1500);
        plan(
            vec![
                at(
                    release("@d/lib-a", "1.0.0", "1.0.1", &format!("a{long}"), &["a"]),
                    root,
                    "packages/a",
                ),
                at(
                    release("@d/lib-b", "1.0.0", "1.0.1", &format!("b{long}"), &["b"]),
                    root,
                    "packages/b",
                ),
                at(
                    release("@d/web", "1.0.0", "1.1.0", &format!("w{long}"), &["w"]),
                    root,
                    "apps/web",
                ),
            ],
            &[],
        )
    }

    #[test]
    fn priority_cuts_later_groups_first() {
        let root = std::path::Path::new("/repo");
        let p = apps_and_libs(root);
        let priority = ["apps/*".to_string(), "packages/*".to_string()];
        let body = super::render(
            &p,
            &Body {
                root,
                priority: &priority,
                ..Body::sections(Forge::AzureDevOps, AZURE_LIMIT)
            },
        )
        .unwrap();
        assert!(body.contains("## @d/web 1.0.0 → 1.1.0"), "{body}");
        assert!(body.contains("Not shown: @d/lib-b."), "{body}");
    }

    #[test]
    fn without_priority_the_last_section_is_cut_first() {
        let root = std::path::Path::new("/repo");
        let body = super::render(
            &apps_and_libs(root),
            &Body {
                root,
                ..Body::sections(Forge::AzureDevOps, AZURE_LIMIT)
            },
        )
        .unwrap();
        assert!(body.contains("Not shown: @d/web."), "{body}");
    }

    #[test]
    fn concise_packages_get_no_details_and_are_never_cut() {
        let root = std::path::Path::new("/repo");
        let concise = ["packages/*".to_string()];
        let p = apps_and_libs(root);
        let body = super::render(
            &p,
            &Body {
                root,
                concise: &concise,
                ..Body::sections(Forge::AzureDevOps, AZURE_LIMIT)
            },
        )
        .unwrap();
        assert!(!body.contains("Not shown"), "{body}");
        assert!(!body.contains("## @d/lib-a"), "{body}");
        assert!(
            body.contains(
                "## Released without details\n\n- @d/lib-a 1.0.0 → 1.0.1\n- @d/lib-b 1.0.0 → 1.0.1"
            ),
            "{body}"
        );
        let table = super::render(
            &p,
            &Body {
                root,
                concise: &concise,
                ..Body::table(Forge::AzureDevOps, AZURE_LIMIT)
            },
        )
        .unwrap();
        assert!(table.contains("| @d/lib-a | 1.0.0 → 1.0.1 |"), "{table}");
        assert!(!table.contains("### @d/lib-a"), "{table}");
        let ctx = context(
            &p,
            &Body {
                root,
                concise: &concise,
                ..Body::table(Forge::GitHub, 1)
            },
            &BTreeSet::new(),
        );
        assert_eq!(ctx.releases[0].path, "packages/a");
        assert!(ctx.releases[0].concise && !ctx.releases[2].concise);
    }

    fn many_cascades_and_one_fix() -> ReleasePlan {
        let mut releases = vec![release(
            "@d/core",
            "1.0.0",
            "1.1.0",
            "One useful fix.",
            &["fix"],
        )];
        for i in 0..150 {
            releases.push(release(
                &format!("@d/site-with-long-name-{i}"),
                "2.0.0",
                "2.0.1",
                "#### Updated dependencies",
                &["dependency-cascade"],
            ));
        }
        plan(releases, &["Moved CI to a new pool"])
    }

    #[test]
    fn details_are_kept_when_cutting_them_cannot_make_it_fit() {
        let marker = "\n\n_Truncated to fit the description limit. The changelog files in this PR have every entry._";
        let sections = super::render(
            &many_cascades_and_one_fix(),
            &Body::sections(Forge::AzureDevOps, AZURE_LIMIT),
        )
        .unwrap();
        assert!(len(&sections) <= AZURE_LIMIT, "{}", len(&sections));
        assert!(sections.contains("One useful fix."), "{sections}");
        assert!(sections.ends_with(marker), "{sections}");
        let table = super::render(
            &many_cascades_and_one_fix(),
            &Body::table(Forge::AzureDevOps, AZURE_LIMIT),
        )
        .unwrap();
        assert!(len(&table) <= AZURE_LIMIT, "{}", len(&table));
        assert!(
            table.ends_with(&format!("dependencies only |{marker}")),
            "{table}"
        );
    }

    #[test]
    fn truncation_ends_on_a_whole_line() {
        let out = super::render(
            &many_cascades_and_one_fix(),
            &Body::sections(Forge::AzureDevOps, AZURE_LIMIT),
        )
        .unwrap();
        let kept = out.rsplit_once("\n\n_Truncated").unwrap().0;
        assert!(kept.ends_with("2.0.1"), "{kept}");
    }

    #[test]
    fn truncation_closes_a_code_block_it_cuts_into() {
        let code = format!("```rust\n{}```", "let x = 1;\n".repeat(500));
        let mut releases = vec![release("@d/core", "1.0.0", "1.1.0", &code, &["fix"])];
        for i in 0..120 {
            releases.push(release(
                &format!("@d/site-with-long-name-{i}"),
                "2.0.0",
                "2.0.1",
                "#### Updated dependencies",
                &["dependency-cascade"],
            ));
        }
        let out = render(&plan(releases, &[]), AZURE_LIMIT);
        assert!(len(&out) <= AZURE_LIMIT, "{}", len(&out));
        assert_eq!(out.matches("```").count() % 2, 0, "{out}");
        assert!(out.ends_with("```\n\n_Truncated to fit the description limit. The changelog files in this PR have every entry._"), "{out}");
    }

    #[test]
    fn truncation_with_a_long_fence_still_fits() {
        let fence = "`".repeat(40);
        let text = format!("{fence}\n{}", "let x = 1;\n".repeat(500));
        let out = truncate(&text, 300);
        assert!(len(&out) <= 300, "{}", len(&out));
        assert!(out.contains(&format!("\n{fence}\n\n_Truncated")), "{out}");
    }

    #[test]
    fn truncation_inside_an_html_comment_closes_it() {
        let text = format!("intro\n<!--\n{}-->\n", "a hidden line\n".repeat(50));
        let out = truncate(&text, 200);
        assert!(len(&out) <= 200, "{}", len(&out));
        assert!(out.contains("\n-->\n\n_Truncated"), "{out}");
    }

    #[test]
    fn inline_triple_backticks_do_not_open_a_code_block() {
        let text = format!(
            "intro\n```npm i x``` now works\n{}",
            "a line of filler text\n".repeat(50)
        );
        let out = truncate(&text, 200);
        assert!(!out.contains("\n```\n"), "{out}");
        assert!(out.ends_with("filler text\n\n_Truncated to fit the description limit. The changelog files in this PR have every entry._"), "{out}");
    }

    #[test]
    fn indented_code_does_not_open_a_code_block() {
        let text = format!("intro\n\n    ```\n{}", "a line of filler text\n".repeat(50));
        let out = truncate(&text, 200);
        assert!(!out.contains("\n```\n\n_Truncated"), "{out}");
    }

    #[test]
    fn truncation_keeps_a_line_that_ends_exactly_at_the_cut() {
        let text = format!("aaa\nbbb\n{}", "c".repeat(100));
        let out = truncate(&text, 7 + len(TRUNCATED));
        assert_eq!(out, format!("aaa\nbbb{TRUNCATED}"));
    }

    #[test]
    fn truncation_drops_a_code_block_it_would_leave_empty() {
        let text = format!("intro\n\n```\n{}", "x\n".repeat(200));
        let out = truncate(&text, len(TRUNCATED) + 15);
        assert_eq!(out, format!("intro{TRUNCATED}"));
    }

    #[test]
    fn truncation_keeps_a_crlf_line_that_ends_exactly_at_the_cut() {
        let out = truncate("aaaa\r\nbbbb\r\ncccc\r\ndddd", len(TRUNCATED) + 10);
        assert_eq!(out, format!("aaaa\r\nbbbb{TRUNCATED}"));
    }

    #[test]
    fn truncation_that_keeps_nothing_has_no_leading_blank_lines() {
        let text = format!("```\n{}", "x\n".repeat(200));
        let out = truncate(&text, len(TRUNCATED) + 3);
        assert_eq!(out, TRUNCATED.trim_start());
    }

    #[test]
    fn truncation_without_a_line_break_still_fits() {
        let out = truncate(&"x".repeat(5000), 200);
        assert!(len(&out) <= 200, "{}", len(&out));
        assert!(
            out.starts_with("xxx") && out.ends_with("every entry._"),
            "{out}"
        );
    }

    #[test]
    fn a_nameless_release_is_shown_by_its_path() {
        let mut root_release = release("", "0.1.0", "0.2.0", &"x".repeat(3000), &["a"]);
        root_release.path = std::path::PathBuf::from(".");
        let p = plan(
            vec![
                release("@d/ui", "1.0.0", "1.0.1", "Fix", &["b"]),
                root_release,
            ],
            &[],
        );
        let table = super::render(&p, &Body::table(Forge::GitHub, 1000)).unwrap();
        assert!(table.contains("| . | 0.1.0 → 0.2.0 |"), "{table}");
        assert!(table.contains("limit: .. The"), "{table}");
        let sections = render(&p, 1000);
        assert!(sections.contains("Not shown: .. The"), "{sections}");
    }

    #[test]
    fn groups_per_package_and_collapses_cascades() {
        let p = plan(
            vec![
                release(
                    "@d/ui",
                    "0.1.0",
                    "0.2.0",
                    "#### Added a button\n\nDetails.",
                    &["brave-fox"],
                ),
                release(
                    "@d/web",
                    "1.0.0",
                    "1.0.1",
                    "#### Updated dependencies\n\n- @d/ui@0.2.0",
                    &["dependency-cascade"],
                ),
                release(
                    "@d/admin",
                    "2.0.0",
                    "2.1.0",
                    "#### Login fix",
                    &["calm-cat", "dependency-cascade"],
                ),
            ],
            &["Moved CI to a new pool"],
        );
        let body = render(&p, GITHUB_LIMIT);
        assert_eq!(
            body,
            format!(
                "{INTRO}\n\n\
                 ## @d/ui 0.1.0 → 0.2.0\n\n#### Added a button\n\nDetails.\n\n\
                 ## @d/admin 2.0.0 → 2.1.0\n\n#### Login fix\n\n\
                 ## Dependency updates only\n\n- @d/web 1.0.0 → 1.0.1\n\n\
                 ## Not versioned\n\n- Moved CI to a new pool"
            )
        );
    }

    #[test]
    fn cuts_whole_sections_and_names_what_was_left_out() {
        let long = "x".repeat(1500);
        let p = plan(
            vec![
                release("@d/a", "1.0.0", "1.0.1", &format!("a{long}"), &["a"]),
                release("@d/b", "1.0.0", "1.0.1", &format!("b{long}"), &["b"]),
                release("@d/c", "1.0.0", "1.0.1", &format!("c{long}"), &["c"]),
            ],
            &[],
        );
        let body = render(&p, AZURE_LIMIT);
        assert!(len(&body) <= AZURE_LIMIT);
        assert!(body.contains("## @d/a") && body.contains("## @d/b"));
        assert!(!body.contains("## @d/c"));
        assert!(
            body.ends_with("Not shown: @d/c. The changelog files in this PR have every entry._"),
            "{body}"
        );
    }

    #[test]
    fn a_single_oversized_section_still_fits_the_limit() {
        let p = plan(
            vec![release("@d/a", "1.0.0", "1.0.1", &"é".repeat(5000), &["a"])],
            &[],
        );
        let body = render(&p, AZURE_LIMIT);
        assert!(len(&body) <= AZURE_LIMIT);
        assert!(body.contains("Not shown: @d/a"));
    }

    #[test]
    fn nothing_released() {
        let body = render(&plan(vec![], &[]), AZURE_LIMIT);
        assert!(body.contains("Nothing is released; merging only removes changesets"));
    }

    #[test]
    fn nothing_released_when_leaving_pre_mode() {
        let mut p = plan(vec![], &[]);
        p.leaves_pre = true;
        let body = render(&p, AZURE_LIMIT);
        assert!(
            body.contains("Nothing is released; merging leaves pre mode."),
            "{body}"
        );
    }

    #[test]
    fn counts_utf16_units_like_azure() {
        let p = plan(
            vec![release(
                "@d/a",
                "1.0.0",
                "1.0.1",
                &"🚀".repeat(3000),
                &["a"],
            )],
            &[],
        );
        let body = render(&p, AZURE_LIMIT);
        assert!(len(&body) <= AZURE_LIMIT, "{}", len(&body));
    }

    #[test]
    fn packages_with_the_same_changelog_share_a_section() {
        let p = plan(
            vec![
                release(
                    "@d/web",
                    "1.0.0",
                    "1.0.1",
                    "@d/ui: Fixed the focus ring.",
                    &["fix"],
                ),
                release(
                    "@d/admin",
                    "2.0.0",
                    "2.0.1",
                    "@d/ui: Fixed the focus ring.",
                    &["fix"],
                ),
                release("@d/ui", "0.1.0", "0.1.1", "Fixed the focus ring.", &["fix"]),
            ],
            &[],
        );
        let body = render(&p, GITHUB_LIMIT);
        assert!(
            body.contains(
                "## @d/web 1.0.0 → 1.0.1, @d/admin 2.0.0 → 2.0.1\n\n@d/ui: Fixed the focus ring."
            ),
            "{body}"
        );
        assert_eq!(
            body.matches("@d/ui: Fixed the focus ring.").count(),
            1,
            "{body}"
        );
    }

    #[test]
    fn merged_sections_are_cut_and_named_together() {
        let shared = "x".repeat(2500);
        let p = plan(
            vec![
                release("@d/own", "1.0.0", "1.1.0", &"y".repeat(2500), &["own"]),
                release("@d/web", "1.0.0", "1.0.1", &shared, &["fix"]),
                release("@d/admin", "1.0.0", "1.0.1", &shared, &["fix"]),
            ],
            &[],
        );
        let body = render(&p, AZURE_LIMIT);
        assert!(len(&body) <= AZURE_LIMIT);
        assert!(body.contains("Not shown: @d/web, @d/admin."), "{body}");
    }
}
