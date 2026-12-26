use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use crate::changelog::groups;
use crate::changelog::links::Linker;
use crate::changeset::types::{BumpLevel, Changeset, Origin};
use crate::config::Config;
use crate::package::adapter::DependencyKind;
use crate::package::range;
use crate::package::types::{Package, PackageType, Version};
use crate::release::deps::{Edge, RangeUpdate};
use crate::release::pre::PreState;

#[derive(Debug, Clone, Default)]
pub struct ReleasePlan {
    pub releases: Vec<PlannedRelease>,
    pub none_entries: Vec<NoneEntry>,
    /// Dependency ranges in dependents' manifests that move with this
    /// release.
    pub range_updates: Vec<RangeUpdate>,
    /// Whether the release leaves pre mode, which it does even with
    /// nothing to release.
    pub leaves_pre: bool,
}

#[derive(Debug, Clone)]
pub struct PlannedRelease {
    pub name: String,
    pub path: PathBuf,
    /// `None` for a changeset's package that isn't detected.
    pub package_type: Option<PackageType>,
    pub version: Version,
    pub previous_version: Version,
    pub bump: BumpLevel,
    pub changelog: String,
    /// `changelog` without the "Updated dependencies" list, for the version
    /// PR: its table or headings already show every new version, and the
    /// list would keep packages from one changeset apart there.
    pub pr_text: String,
    pub changesets: Vec<String>,
    /// The entries behind `changelog`: the package's own in changeset
    /// order, then any copied from dependencies, nearest dependency first.
    pub entries: Vec<ReleaseEntry>,
}

/// One changeset's entry in a release.
#[derive(Debug, Clone)]
pub struct ReleaseEntry {
    /// The changeset's file name without `.md`, or a name changesetter made
    /// up for an entry it wrote itself (`fixed-group`, `dependency-cascade`).
    pub changeset: String,
    /// The bump this changeset gives the package.
    pub bump: BumpLevel,
    pub kind: String,
    pub scope: Option<String>,
    pub summary: String,
    /// The group it's listed under in a grouped changelog: `None` when the
    /// changelog isn't grouped, or no group takes it.
    pub group: Option<String>,
    /// Left out of the changelog by a `skip` group.
    pub skip: bool,
    /// The body with its headings demoted, as the flat changelog has it.
    body: String,
    /// The body as written, which a grouped changelog renders from.
    raw: String,
    /// The commit and pull request that added the changeset.
    pub origin: Option<Origin>,
    /// The dependency this entry was copied from, for an entry a cascade
    /// brought in with `include_dependencies`.
    pub inherited_from: Option<String>,
    /// Written by changesetter itself (a fixed group or dependency bump)
    /// rather than taken from a changeset, whatever its id says.
    pub generated: bool,
}

#[derive(Debug, Clone, Default)]
pub struct NoneEntry {
    pub title: String,
    pub body: String,
    pub changesets: Vec<String>,
    /// Packages the changeset names, with `default` resolved, so per-package
    /// changelogs can pick out their own entries.
    pub packages: Vec<String>,
    pub kind: String,
    pub scope: Option<String>,
    pub summary: String,
    /// Its group in a grouped changelog, as for `ReleaseEntry::group`. It's
    /// still listed under the none-bump heading.
    pub group: Option<String>,
    /// Left out of the changelog by a `skip` group.
    pub skip: bool,
    /// The commit and pull request that added the changeset.
    pub origin: Option<Origin>,
}

type BumpMap = BTreeMap<String, (BumpLevel, Vec<ReleaseEntry>)>;

/// Where an entry goes in the changelog: its group (`None` when not grouped
/// or for the fallback group) and whether a `skip` group takes it.
fn place(config: &Config, kind: &str, summary: &str, from: Option<&str>) -> (Option<String>, bool) {
    if !config.changelog.is_grouped() {
        // Only `from` groups, if any: they take copied entries alone.
        let from_groups: Vec<_> = config
            .changelog
            .from_groups()
            .into_iter()
            .cloned()
            .collect();
        return match groups::find_group(&from_groups, kind, summary, from) {
            Some(g) => (Some(g.title.clone()), g.skip),
            None => (None, false),
        };
    }
    let groups = groups::groups(&config.changelog);
    match groups::find_group(&groups, kind, summary, from) {
        Some(g) => (Some(g.title.clone()), g.skip),
        None => (None, false),
    }
}

fn new_entry(
    changeset: &str,
    bump: BumpLevel,
    body: &str,
    kind: Option<&str>,
    scope: Option<&str>,
    origin: Option<&Origin>,
    config: &Config,
) -> ReleaseEntry {
    let c = groups::classify(body, kind, scope, bump, &config.changelog);
    let (group, skip) = place(config, &c.kind, &c.summary, None);
    ReleaseEntry {
        changeset: changeset.to_string(),
        bump,
        kind: c.kind,
        scope: c.scope,
        summary: c.summary,
        group,
        skip,
        body: crate::changelog::markdown::demote_headings(body),
        raw: body.to_string(),
        origin: origin.cloned(),
        inherited_from: None,
        generated: false,
    }
}

/// The made-up changeset id of a dependent's "Updated dependencies" entry.
const DEPENDENCY_LIST: &str = "dependency-cascade";

/// `entries` without the "Updated dependencies" entry, or `None` when there
/// is none to leave out, so callers can reuse the text they already have.
pub fn without_dependency_list(entries: &[ReleaseEntry]) -> Option<Vec<ReleaseEntry>> {
    if !entries.iter().any(ReleaseEntry::is_dependency_list) {
        return None;
    }
    Some(
        entries
            .iter()
            .filter(|e| !e.is_dependency_list())
            .cloned()
            .collect(),
    )
}

impl ReleaseEntry {
    /// The "Updated dependencies" list changesetter writes for a dependent.
    pub fn is_dependency_list(&self) -> bool {
        self.generated && self.changeset == DEPENDENCY_LIST
    }

    /// The body with its headings demoted, as the flat changelog has it.
    pub fn body(&self) -> &str {
        &self.body
    }

    /// The body as the changeset has it.
    pub fn raw(&self) -> &str {
        &self.raw
    }

    #[cfg(test)]
    pub(crate) fn with_body(mut self, body: &str) -> Self {
        self.raw = body.to_string();
        self.body = crate::changelog::markdown::demote_headings(body);
        self
    }

    #[cfg(test)]
    pub(crate) fn for_test(changeset: &str) -> Self {
        Self {
            changeset: changeset.to_string(),
            bump: BumpLevel::Patch,
            kind: "fix".to_string(),
            scope: None,
            summary: String::default(),
            group: None,
            skip: false,
            body: String::default(),
            raw: String::default(),
            origin: None,
            inherited_from: None,
            generated: changeset == DEPENDENCY_LIST || changeset == "fixed-group",
        }
    }

    /// The entry as the changelog has it: its body (with issue links when
    /// `links` is on), or in a grouped changelog a list item, which also
    /// gets its pull request and commit.
    pub(crate) fn text(&self, config: &Config, linker: Option<&Linker>) -> String {
        if !config.changelog.is_grouped() {
            return linker.map_or_else(|| self.body.clone(), |l| l.linkify(&self.body));
        }
        // A copied entry names its package in front of its own scope.
        let scope = match (&self.inherited_from, &self.scope) {
            (Some(package), Some(scope)) => Some(format!("{package} ({scope})")),
            (Some(package), None) => Some(package.clone()),
            (None, scope) => scope.clone(),
        };
        // A copied body that starts with a list would leave its other items
        // as siblings without the package name, reading as the dependent's
        // own; the whole list goes under the scoped item instead.
        if self.inherited_from.is_some() && groups::split_summary(&self.raw).list {
            // Links go in before the list is indented: a fence inside it
            // moves to 4 spaces, where the linker would no longer see code.
            // `body` is the raw text with its headings demoted, as everywhere
            // else; it isn't prefixed in a grouped changelog.
            let raw = linker.map_or_else(|| self.body.clone(), |l| l.linkify(&self.body));
            let suffix = linker.map(|l| l.origin_suffix(self.origin.as_ref(), &self.body));
            let head = groups::render_item("", "", scope.as_deref());
            let nested: Vec<String> = raw
                .trim()
                .lines()
                .map(|l| {
                    if l.trim().is_empty() {
                        String::default()
                    } else {
                        format!("  {l}")
                    }
                })
                .collect();
            return format!(
                "{head}{}\n{}",
                suffix.unwrap_or_default(),
                nested.join("\n")
            );
        }
        let item = groups::render_item(&self.raw, &self.summary, scope.as_deref());
        let Some(linker) = linker else {
            return item;
        };
        let suffix = linker.origin_suffix(self.origin.as_ref(), &item);
        let item = linker.linkify(&item);
        match item.split_once('\n') {
            Some((first, rest)) => format!("{first}{suffix}\n{rest}"),
            None => format!("{item}{suffix}"),
        }
    }
}

/// A release's changelog text: the bodies one after another, or in a grouped
/// changelog a list per group. Groups sit under a combined monorepo
/// changelog's package headings, so they go a level deeper there.
fn release_changelog(entries: &[ReleaseEntry], config: &Config, nested: bool) -> String {
    let linker = Linker::new(&config.changelog);
    let level = if nested { 4 } else { 3 };
    if !config.changelog.is_grouped() {
        // Entries no `from` group takes come first, as in any ungrouped
        // changelog; each `from` group follows under its own heading.
        let text = |list: Vec<&ReleaseEntry>| {
            list.iter()
                .map(|e| e.text(config, linker.as_ref()))
                .collect::<Vec<String>>()
                .join("\n\n")
        };
        let mut parts = Vec::new();
        let loose: Vec<&ReleaseEntry> = entries.iter().filter(|e| e.group.is_none()).collect();
        if !loose.is_empty() {
            parts.push(text(loose));
        }
        // Several groups may share a title (one per package glob); their
        // entries go under that heading once.
        let mut titles: Vec<&str> = Vec::new();
        for g in config.changelog.from_groups() {
            if !titles.contains(&g.title.as_str()) {
                titles.push(&g.title);
            }
        }
        for title in titles {
            let list: Vec<&ReleaseEntry> = entries
                .iter()
                .filter(|e| !e.skip && e.group.as_deref() == Some(title))
                .collect();
            if !list.is_empty() {
                let mut body = text(list);
                // In a shared monorepo changelog the group heading is ####,
                // the level of an entry's own heading, which then has to
                // sit one level below it.
                if nested {
                    body = demote_entry_headings(&body);
                }
                parts.push(format!("{} {title}\n\n{body}", "#".repeat(level)));
            }
        }
        return parts.join("\n\n");
    }
    let items: Vec<(Option<String>, String)> = entries
        .iter()
        .filter(|e| !e.skip && !e.raw.trim().is_empty())
        .map(|e| (e.group.clone(), e.text(config, linker.as_ref())))
        .collect();
    let groups = groups::groups(&config.changelog);
    groups::render_sections(&groups, &items, level)
}

#[cfg(test)]
pub(crate) fn release_changelog_for_test(
    entries: &[ReleaseEntry],
    config: &Config,
    nested: bool,
) -> String {
    release_changelog(entries, config, nested)
}

/// `#### ` entry headings as `##### `, outside fenced code.
pub(crate) fn demote_entry_headings(text: &str) -> String {
    let fenced = crate::changelog::markdown::fenced_lines(text);
    text.lines()
        .enumerate()
        .map(|(i, line)| match line.strip_prefix("#### ") {
            Some(rest) if !fenced.get(i).copied().unwrap_or(false) => format!("##### {rest}"),
            _ => line.to_string(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn assemble(
    changesets: &[Changeset],
    packages: &[Package],
    config: &Config,
    pre_state: Option<&PreState>,
) -> ReleasePlan {
    let mut bumps_per_package: BumpMap = BTreeMap::new();
    let mut none_entries = Vec::new();

    let is_single_package = packages.len() <= 1;

    for cs in changesets {
        let cs_name = cs.filename.clone().unwrap_or_else(|| "unknown".to_string());

        // A none-bump changeset goes under the none-bump heading even when the
        // package is released for other changesets, so internal notes never mix
        // into the release's changelog, tag message or release notes. When the
        // same changeset also bumps a package, its body is already in that
        // release, so it's not repeated as a none entry.
        let resolved: Vec<(String, BumpLevel)> = cs
            .packages
            .iter()
            .map(|(pkg_name, bump)| {
                let name = if pkg_name == "default" && is_single_package {
                    packages
                        .first()
                        .map_or_else(|| "default".to_string(), |p| p.name.clone())
                } else {
                    pkg_name.clone()
                };
                (name, *bump)
            })
            .collect();

        let has_real_bump = resolved.iter().any(|(_, b)| *b > BumpLevel::None);
        if !has_real_bump && !resolved.is_empty() {
            let e = new_entry(
                &cs_name,
                BumpLevel::None,
                &cs.body,
                cs.kind.as_deref(),
                cs.scope.as_deref(),
                cs.origin.as_ref(),
                config,
            );
            let body = if !config.changelog.is_grouped() || !e.raw.trim().is_empty() {
                e.text(config, Linker::new(&config.changelog).as_ref())
            } else {
                e.body.clone()
            };
            none_entries.push(NoneEntry {
                title: extract_title(&cs.body),
                body,
                changesets: vec![cs_name.clone()],
                packages: resolved.iter().map(|(n, _)| n.clone()).collect(),
                kind: e.kind,
                scope: e.scope,
                summary: e.summary,
                group: e.group,
                skip: e.skip,
                origin: e.origin,
            });
        }

        for (resolved_name, bump) in resolved {
            let entry = bumps_per_package
                .entry(resolved_name)
                .or_insert((BumpLevel::None, Vec::new()));

            if bump > entry.0 {
                entry.0 = bump;
            }

            if bump > BumpLevel::None {
                entry.1.push(new_entry(
                    &cs_name,
                    bump,
                    &cs.body,
                    cs.kind.as_deref(),
                    cs.scope.as_deref(),
                    cs.origin.as_ref(),
                    config,
                ));
            }
        }
    }

    apply_fixed_groups(&mut bumps_per_package, packages, config);
    apply_linked_groups(&mut bumps_per_package, config);
    release_left_pre_releases(&mut bumps_per_package, packages, config, pre_state);
    let cascade = apply_dependency_cascading(&mut bumps_per_package, packages, config, pre_state);
    add_dependency_entries(
        &mut bumps_per_package,
        &cascade,
        packages,
        config,
        pre_state,
    );
    let nested = packages.len() > 1 && !config.changelog.per_package;

    let mut releases = Vec::new();

    for (pkg_name, (bump, entries)) in &bumps_per_package {
        if *bump == BumpLevel::None {
            continue;
        }

        let changesets_names: Vec<String> = entries.iter().map(|e| e.changeset.clone()).collect();

        let pkg = packages.iter().find(|p| &p.name == pkg_name);
        let previous_version = pkg.map_or_else(|| Version::new(0, 0, 0), |p| p.version.clone());
        let pkg_path = pkg.map_or_else(|| PathBuf::from("."), |p| p.path.clone());

        let new_version = new_version(pkg_name, *bump, packages, pre_state);

        let changelog = release_changelog(entries, config, nested);
        let pr_text = match without_dependency_list(entries) {
            Some(own) => release_changelog(&own, config, nested),
            None => changelog.clone(),
        };

        releases.push(PlannedRelease {
            name: pkg_name.clone(),
            path: pkg_path,
            package_type: pkg.map(|p| p.package_type.clone()),
            version: new_version,
            previous_version,
            bump: *bump,
            changelog,
            pr_text,
            changesets: changesets_names,
            entries: entries.clone(),
        });
    }

    ReleasePlan {
        releases,
        none_entries,
        range_updates: cascade.range_updates,
        leaves_pre: pre_state.is_some_and(|s| s.mode == "exit"),
    }
}

pub fn check_version_file(
    repo_root: &std::path::Path,
    release: &PlannedRelease,
    version: &Version,
) -> anyhow::Result<()> {
    use crate::package::version_file;
    let file = release.path.join(version_file::MANIFEST);
    let shown = crate::cli::status::repo_relative(repo_root, &file);
    version_file::check_writable(&release.path, version, &shown)
}

/// Refuses a release whose `VERSION` file git ignores or tracks under another
/// case: the tagged commit would still have the old version.
pub fn check_version_files_committable(
    repo_root: &std::path::Path,
    plan: &ReleasePlan,
) -> anyhow::Result<()> {
    for release in plan.with_version_file() {
        let file = release.path.join(crate::package::version_file::MANIFEST);
        let shown = crate::cli::status::repo_relative(repo_root, &file);
        if crate::git::is_ignored(repo_root, &file)? {
            anyhow::bail!(
                "{shown} is ignored by git, so the new version of {} can't be committed. Nothing was changed. Remove it from .gitignore and commit it.",
                release.name
            );
        }
        if let Some(tracked) = crate::git::tracked_under_other_case(repo_root, &shown)? {
            anyhow::bail!(
                "git still tracks {shown} as {tracked}, so the new version of {} can't be committed. Nothing was changed. Run `git mv \"{tracked}\" \"{shown}\"` and commit it.",
                release.name
            );
        }
    }
    Ok(())
}

/// Refuses a manifest that is ignored or stored outside the repo, also when
/// the manifest is a symlink to such a file: git can't commit its new version, and undoing a
/// failed release wouldn't put the old one back.
pub fn check_manifests_restorable(
    repo_root: &std::path::Path,
    plan: &ReleasePlan,
) -> anyhow::Result<()> {
    let root = repo_root.canonicalize()?;
    for release in &plan.releases {
        let Some(package_type) = &release.package_type else {
            continue;
        };
        let manifest = super::deps::adapter_for(package_type).version_manifest(&release.path)?;
        let Ok(target) = manifest.canonicalize() else {
            continue;
        };
        let shown = crate::cli::status::repo_relative(repo_root, &manifest);
        if !target.starts_with(&root) {
            anyhow::bail!(
                "{shown} is stored outside the repository, in {}, so its new version can't be committed. Nothing was changed.",
                target.display()
            );
        }
        let (dir, written) = if manifest.is_symlink() {
            (root.as_path(), &target)
        } else {
            (repo_root, &manifest)
        };
        if crate::git::is_ignored(dir, written)? {
            anyhow::bail!(
                "{} is ignored by git, so the new version of {} can't be committed. Nothing was changed. Remove it from .gitignore and commit it.",
                crate::cli::status::repo_relative(dir, written),
                if release.name.is_empty() {
                    &shown
                } else {
                    &release.name
                }
            );
        }
    }
    Ok(())
}

/// Refuses to commit when a new version isn't what git staged. `git add` can
/// succeed and stage nothing, for one when the configured `path` differs from
/// the tracked directory in case, and the tag would then name the old version.
/// The path given to `git add` comes first: the directory on disk can have
/// another case than in git, and only git's is in the index. The real path
/// comes second, for a symlink the release wrote through.
pub fn check_versions_staged(
    repo_root: &std::path::Path,
    plan: &ReleasePlan,
) -> anyhow::Result<()> {
    use crate::cli::status::repo_relative;
    let root = repo_root.canonicalize()?;
    for release in &plan.releases {
        let Some(package_type) = &release.package_type else {
            continue;
        };
        let adapter = super::deps::adapter_for(package_type);
        let manifest = adapter.version_manifest(&release.path)?;
        let shown = repo_relative(repo_root, &manifest);
        let mut names = vec![
            shown.clone(),
            repo_relative(&root, &manifest.canonicalize()?),
        ];
        names.dedup();

        let mut found = Vec::new();
        for name in names {
            match crate::git::staged_text(repo_root, &name)? {
                None => found.push(format!("git has nothing staged as {name}")),
                Some(text) => match adapter.version_in(&text, &manifest) {
                    Ok(version) if version == release.version => {
                        found.clear();
                        break;
                    }
                    Ok(version) => found.push(format!("{name} is staged with version {version}")),
                    Err(e) => found.push(format!("the staged {name} can't be read: {e:#}")),
                },
            }
        }
        if !found.is_empty() {
            anyhow::bail!(
                "git didn't stage version {} in {shown}, so it wasn't released: {}. A `path` in the config needs the same upper and lower case as the directory in git, and a release doesn't stage what a symlinked manifest points to.",
                release.version,
                found.join("; ")
            );
        }
    }
    Ok(())
}

/// Fails when a changeset or a group names a package that wasn't detected,
/// with the message `check` gives, so a typo stops `version` before any
/// manifest is written and `status` never plans a release from 0.0.0. Also
/// fails when a dependent's range has to move and can't be moved, or its
/// manifest can't be edited, so a range never fails half-way through a
/// release.
pub fn check(
    repo_root: &std::path::Path,
    plan: &ReleasePlan,
    changesets: &[Changeset],
    packages: &[Package],
    config: &Config,
) -> anyhow::Result<()> {
    let known: BTreeSet<&str> = packages.iter().map(|p| p.name.as_str()).collect();
    // `default: none` in a monorepo is a repo-wide note, not a package.
    let resolves = |name: &str, bump: BumpLevel| {
        known.contains(name)
            || (name == "default" && (packages.len() == 1 || bump == BumpLevel::None))
    };
    let unknown: Vec<(String, &str)> = changesets
        .iter()
        .flat_map(|cs| {
            let file = format!(
                "{}/{}.md",
                config.changeset_dir_relative(),
                cs.filename.as_deref().unwrap_or_default()
            );
            cs.packages
                .iter()
                .filter(|(name, bump)| !resolves(name, **bump))
                .map(move |(name, _)| (file.clone(), name.as_str()))
        })
        .collect();
    if let Some((file, name)) = unknown.first() {
        for (file, name) in &unknown {
            eprintln!("{file}: unknown package \"{name}\"");
        }
        eprintln!(
            "Known packages: {}",
            known.iter().copied().collect::<Vec<_>>().join(", ")
        );
        anyhow::bail!(crate::errors::ChangesetterError::UnknownPackage {
            name: (*name).to_string(),
            path: file.into(),
        });
    }
    for release in plan.with_version_file() {
        check_version_file(repo_root, release, &release.version)?;
    }
    for release in &plan.releases {
        if known.contains(release.name.as_str()) {
            continue;
        }
        let group = config
            .groups
            .iter()
            .find(|(_, g)| g.fixed.contains(&release.name) || g.linked.contains(&release.name))
            .map_or_else(String::new, |(name, _)| format!(" in [groups.{name}]"));
        anyhow::bail!(
            "unknown package \"{}\"{group} in changesetter.toml",
            release.name
        );
    }
    crate::release::deps::check_ranges(&plan.range_updates, repo_root)
}

fn apply_fixed_groups(bumps: &mut BumpMap, packages: &[Package], config: &Config) {
    for group in config.groups.values() {
        if group.fixed.is_empty() {
            continue;
        }

        let highest_bump = group
            .fixed
            .iter()
            .filter_map(|name| bumps.get(name).map(|(b, _)| *b))
            .filter(|b| *b > BumpLevel::None)
            .max();

        let Some(highest_bump) = highest_bump else {
            continue;
        };

        for member in &group.fixed {
            let entry = bumps
                .entry(member.clone())
                .or_insert((BumpLevel::None, Vec::new()));

            if entry.0 < highest_bump {
                entry.0 = highest_bump;
            }

            if entry.1.is_empty() {
                let pkg_version = packages
                    .iter()
                    .find(|p| &p.name == member)
                    .map(|p| p.version.to_string())
                    .unwrap_or_default();
                entry.1.push(generated_entry(
                    "fixed-group",
                    highest_bump,
                    &format!("#### Bumped as part of fixed group (was {pkg_version})"),
                    config,
                ));
            }
        }
    }
}

fn apply_linked_groups(bumps: &mut BumpMap, config: &Config) {
    for group in config.groups.values() {
        if group.linked.is_empty() {
            continue;
        }

        let highest_bump = group
            .linked
            .iter()
            .filter_map(|name| bumps.get(name).map(|(b, _)| *b))
            .filter(|b| *b > BumpLevel::None)
            .max();

        let Some(highest_bump) = highest_bump else {
            continue;
        };

        for member in &group.linked {
            if let Some(entry) = bumps.get_mut(member)
                && entry.0 > BumpLevel::None
                && entry.0 < highest_bump
            {
                entry.0 = highest_bump;
            }
        }
    }
}

/// On the release that leaves pre mode, every package still on a
/// pre-release from this pre mode gets its stable version, changeset or
/// not, as changesets does: a dependent the cascade moved to a pre-release
/// would otherwise stay on it, requiring a version that's never published.
fn release_left_pre_releases(
    bumps: &mut BumpMap,
    packages: &[Package],
    config: &Config,
    pre_state: Option<&PreState>,
) {
    let Some(state) = pre_state.filter(|s| s.mode == "exit") else {
        return;
    };
    for pkg in packages {
        if pkg.version.pre.is_none() || !state.packages_released.contains_key(&pkg.name) {
            continue;
        }
        let entry = bumps
            .entry(pkg.name.clone())
            .or_insert((BumpLevel::None, Vec::new()));
        if entry.0 > BumpLevel::None {
            continue;
        }
        entry.0 = BumpLevel::Patch;
        entry.1.push(generated_entry(
            "pre-exit",
            BumpLevel::Patch,
            &format!(
                "#### Stable release of {}",
                Version {
                    pre: None,
                    ..pkg.version.clone()
                }
            ),
            config,
        ));
    }
}

/// What the dependency cascade did: each dependent with the bumped
/// packages it depends on, and the ranges that move.
#[derive(Default)]
struct Cascade {
    updated: BTreeMap<String, BTreeSet<String>>,
    range_updates: Vec<RangeUpdate>,
}

/// Gives the dependents of bumped packages a patch, transitively. A
/// dependent is updated when the new version leaves the range it declares,
/// whatever `update_internal_dependencies` says, since its manifest would
/// otherwise stop resolving; and when that setting asks for the bump's
/// level ("patch" for every bump, "minor" for minor and major ones). A
/// dev-dependency only has its range moved: it isn't part of what the
/// dependent ships, so it gets no release for it, as in changesets. The
/// changelog entry waits until the new versions are known, so it can name
/// them.
fn apply_dependency_cascading(
    bumps: &mut BumpMap,
    packages: &[Package],
    config: &Config,
    pre_state: Option<&PreState>,
) -> Cascade {
    let mut cascade = Cascade::default();
    let threshold = match config.update_internal_dependencies.as_deref() {
        Some("patch") => Some(BumpLevel::Patch),
        Some("minor") => Some(BumpLevel::Minor),
        _ => None,
    };
    let dependents_map = crate::release::deps::dependents(packages);
    let bumped = |bumps: &BumpMap| -> Vec<(String, BumpLevel, Version)> {
        bumps
            .iter()
            .filter(|(_, (b, _))| *b > BumpLevel::None)
            .map(|(name, (b, _))| (name.clone(), *b, new_version(name, *b, packages, pre_state)))
            .collect()
    };

    loop {
        let mut changed = false;
        for (name, bump, version) in bumped(bumps) {
            let Some(edges) = dependents_map.get(&name) else {
                continue;
            };
            for edge in edges.iter().filter(|e| e.dependent != name) {
                if edge.dependency.kind == DependencyKind::Dev
                    || !needs_update(edge, bump, &version, threshold, packages)
                {
                    continue;
                }
                let entry = bumps
                    .entry(edge.dependent.clone())
                    .or_insert((BumpLevel::None, Vec::new()));
                if entry.0 < BumpLevel::Patch {
                    entry.0 = BumpLevel::Patch;
                    changed = true;
                }
                cascade
                    .updated
                    .entry(edge.dependent.clone())
                    .or_default()
                    .insert(name.clone());
            }
        }
        if !changed {
            break;
        }
    }

    // Ranges once every version is final, each declaration once. A package
    // releasing a workspace version also moves the ranges its own crates
    // declare on each other and on it; the loop above never bumps it for them.
    let mut seen = BTreeSet::new();
    for (name, bump, version) in bumped(bumps) {
        for edge in dependents_map.get(&name).into_iter().flatten() {
            if !needs_update(edge, bump, &version, threshold, packages) {
                continue;
            }
            let Some(current) = &edge.dependency.range else {
                continue;
            };
            let flavor = crate::release::deps::flavor(&edge.package_type);
            let moved = range::rewrite(current, &version, bump, flavor);
            let admits = range::satisfies(&version, current, flavor) != Some(false);
            if moved.as_deref() == Some(current.as_str()) || (moved.is_none() && admits) {
                continue;
            }
            let d = &edge.dependency;
            if !seen.insert((d.manifest.clone(), d.table.clone(), d.key.clone())) {
                continue;
            }
            cascade.range_updates.push(RangeUpdate {
                dependent: edge.dependent.clone(),
                package_type: edge.package_type.clone(),
                dependency: edge.dependency.clone(),
                version: version.clone(),
                range: moved,
            });
        }
    }

    cascade
}

fn needs_update(
    edge: &Edge,
    bump: BumpLevel,
    version: &Version,
    threshold: Option<BumpLevel>,
    packages: &[Package],
) -> bool {
    let flavor = crate::release::deps::flavor(&edge.package_type);
    let leaves_range = effective_range(edge, packages)
        .and_then(|r| range::satisfies(version, &r, flavor))
        == Some(false);
    leaves_range || threshold.is_some_and(|t| bump >= t)
}

/// The range to check a new version against: the one written, or for a
/// `workspace:*`, `workspace:^` or `workspace:~` spec, the range it's
/// published as, built on the dependency's current version.
fn effective_range(edge: &Edge, packages: &[Package]) -> Option<String> {
    if let Some(range) = &edge.dependency.range {
        return Some(range.clone());
    }
    let op = edge.dependency.published_as?;
    let current = packages.iter().find(|p| p.name == edge.dependency.name)?;
    Some(format!("{op}{}", current.version))
}

fn new_version(
    pkg_name: &str,
    bump: BumpLevel,
    packages: &[Package],
    pre_state: Option<&PreState>,
) -> Version {
    let previous = packages
        .iter()
        .find(|p| p.name == pkg_name)
        .map_or_else(|| Version::new(0, 0, 0), |p| p.version.clone());
    apply_pre_version(apply_bump(&previous, bump), pkg_name, pre_state)
}

/// An "Updated dependencies" entry for each dependent, listing every bumped
/// package it depends on with its new version.
fn add_dependency_entries(
    bumps: &mut BumpMap,
    cascade: &Cascade,
    packages: &[Package],
    config: &Config,
    pre_state: Option<&PreState>,
) {
    let updated = &cascade.updated;
    let inline = config.changelog.include_dependencies;
    // Each package's entries from its own changesets, before any cascade
    // entry is added, so a package bumped only by the cascade adds nothing.
    let own: BTreeMap<String, Vec<ReleaseEntry>> = bumps
        .iter()
        .map(|(name, (_, entries))| {
            let real = entries.iter().filter(|e| !e.generated).cloned().collect();
            (name.clone(), real)
        })
        .collect();

    for (dependent, deps) in updated {
        // Dependencies with nothing to copy (moved by a fixed group, say)
        // are still listed with their versions, so no bump goes unmentioned.
        let mut listed: Vec<&String> = deps.iter().collect();
        if inline {
            let (inherited, silent) = inherited_entries(dependent, updated, &own, config);
            if !inherited.is_empty() {
                if let Some((_, entries)) = bumps.get_mut(dependent) {
                    entries.extend(inherited);
                }
                listed = deps
                    .iter()
                    .filter(|d| silent.contains(d.as_str()))
                    .collect();
                if listed.is_empty() {
                    continue;
                }
            }
        }
        let lines: Vec<String> = listed
            .into_iter()
            .filter_map(|dep| {
                let (bump, _) = bumps.get(dep)?;
                let version = new_version(dep, *bump, packages, pre_state);
                Some(format!("- {dep}@{version}"))
            })
            .collect();
        let Some((_, entries)) = bumps.get_mut(dependent) else {
            continue;
        };
        entries.push(generated_entry(
            DEPENDENCY_LIST,
            BumpLevel::Patch,
            &format!("#### Updated dependencies\n\n{}", lines.join("\n")),
            config,
        ));
    }
}

/// An entry changesetter writes itself, under a made-up changeset id.
fn generated_entry(id: &str, bump: BumpLevel, body: &str, config: &Config) -> ReleaseEntry {
    let mut e = new_entry(id, bump, body, Some(groups::DEPS_TYPE), None, None, config);
    e.generated = true;
    e
}

/// The changeset entries behind `dependent`'s cascade: those of every
/// package the cascade reaches from it, however many packages sit in
/// between, nearest first. Each changeset appears once, and not at all when
/// it already names `dependent`; entries with no text aren't copied. Also
/// returns the direct dependencies whose part of the cascade has no entry
/// to copy at all.
fn inherited_entries<'a>(
    dependent: &str,
    updated: &'a BTreeMap<String, BTreeSet<String>>,
    own: &'a BTreeMap<String, Vec<ReleaseEntry>>,
    config: &Config,
) -> (Vec<ReleaseEntry>, BTreeSet<&'a str>) {
    let copyable = |dep: &str| -> Vec<&'a ReleaseEntry> {
        own.get(dep)
            .into_iter()
            .flatten()
            .filter(|e| !e.raw.trim().is_empty())
            .collect()
    };
    let mut seen: BTreeSet<&str> = own
        .get(dependent)
        .into_iter()
        .flatten()
        .map(|e| e.changeset.as_str())
        .collect();
    let mut out = Vec::new();
    let mut silent = BTreeSet::new();
    for direct in updated.get(dependent).into_iter().flatten() {
        let mut visited: BTreeSet<&str> = BTreeSet::from([dependent]);
        let mut queue = std::collections::VecDeque::from([direct.as_str()]);
        let mut contributes = false;
        while let Some(dep) = queue.pop_front() {
            if !visited.insert(dep) {
                continue;
            }
            for entry in copyable(dep) {
                let copy = attribute(entry, dep, config);
                // A copy a `skip` group hides doesn't explain the bump.
                contributes |= !copy.skip;
                if seen.insert(entry.changeset.as_str()) {
                    out.push(copy);
                }
            }
            queue.extend(updated.get(dep).into_iter().flatten().map(String::as_str));
        }
        if !contributes {
            silent.insert(direct.as_str());
        }
    }
    (out, silent)
}

/// A copy of `entry` for a dependent's changelog, naming the package it
/// came from. The cascade gives the dependent a patch, whatever the entry
/// gave its own package.
fn attribute(entry: &ReleaseEntry, package: &str, config: &Config) -> ReleaseEntry {
    let mut e = entry.clone();
    e.bump = BumpLevel::Patch;
    e.inherited_from = Some(package.to_string());
    // The package name stays visible in every layout: in front of the text
    // here, or next to the scope when rendered as a grouped list item.
    if !config.changelog.is_grouped() {
        e.body = prefix_first_line(&entry.body, package);
    }
    (e.group, e.skip) = place(config, &e.kind, &e.summary, Some(package));
    e
}

/// `@s/ui: Fixed it.`, or `#### @s/ui: Fixed it` for a heading. A body that
/// starts with a list, code, a table or a quote keeps its first line as
/// written, under `@s/ui:` on a line of its own.
fn prefix_first_line(body: &str, package: &str) -> String {
    let Some(first) = body.lines().position(|l| !l.trim().is_empty()) else {
        return body.to_string();
    };
    let line = body.lines().nth(first).unwrap_or_default();
    let trimmed = line.trim_start();
    let indent = line.len() - line.trim_start_matches(' ').len();
    let starts_block = groups::list_item_text(line).is_some()
        || indent >= 4
        || line.starts_with('\t')
        || ["```", "~~~", "|", ">", "<"]
            .iter()
            .any(|m| trimmed.starts_with(m));
    if starts_block {
        let rest: Vec<&str> = body.lines().skip(first).collect();
        return format!("{package}:\n\n{}", rest.join("\n"));
    }
    body.lines()
        .enumerate()
        .map(|(i, line)| {
            if i != first {
                return line.to_string();
            }
            match crate::changelog::markdown::atx_heading(line) {
                Some((indent, level, after)) => {
                    format!(
                        "{indent}{} {package}: {}",
                        "#".repeat(level),
                        after.trim_start()
                    )
                }
                None => format!("{package}: {line}"),
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn apply_pre_version(version: Version, pkg_name: &str, pre_state: Option<&PreState>) -> Version {
    let Some(state) = pre_state else {
        return version;
    };

    if state.mode == "exit" {
        return Version {
            major: version.major,
            minor: version.minor,
            patch: version.patch,
            pre: None,
        };
    }

    if state.mode == "pre" {
        let counter = state.packages_released.get(pkg_name).copied().unwrap_or(0);
        return Version {
            major: version.major,
            minor: version.minor,
            patch: version.patch,
            pre: Some(format!("{}.{counter}", state.tag)),
        };
    }

    version
}

fn apply_bump(version: &Version, bump: BumpLevel) -> Version {
    match bump {
        BumpLevel::Major => version.bump_major(),
        BumpLevel::Minor => version.bump_minor(),
        BumpLevel::Patch => version.bump_patch(),
        BumpLevel::None => version.clone(),
    }
}

impl ReleaseEntry {
    /// The entry as `--output json` lists it.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "id": self.changeset,
            "bump": self.bump.to_string(),
            "type": self.kind,
            "scope": self.scope,
            "group": self.group,
            "skip": self.skip,
            "summary": self.summary,
            "commit": self.origin.as_ref().map(|o| &o.commit),
            "author": self.origin.as_ref().map(|o| &o.author),
            "pr": self.origin.as_ref().and_then(|o| o.pr),
            "work_items": self.origin.as_ref().map(|o| &o.work_items),
            "from": self.inherited_from,
        })
    }
}

impl NoneEntry {
    /// The entry as `--output json` lists it, besides its title and body.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "id": self.changesets.first(),
            "bump": BumpLevel::None.to_string(),
            "type": self.kind,
            "scope": self.scope,
            "group": self.group,
            "skip": self.skip,
            "summary": self.summary,
            "commit": self.origin.as_ref().map(|o| &o.commit),
            "author": self.origin.as_ref().map(|o| &o.author),
            "pr": self.origin.as_ref().and_then(|o| o.pr),
            "work_items": self.origin.as_ref().map(|o| &o.work_items),
            "title": self.title,
            "body": self.body,
        })
    }
}

impl ReleasePlan {
    pub fn with_version_file(&self) -> impl Iterator<Item = &PlannedRelease> {
        self.releases.iter().filter(|r| {
            r.package_type
                .as_ref()
                .is_some_and(PackageType::keeps_version_in_version_file)
        })
    }

    pub fn warnings(&self) -> Vec<String> {
        let go_modules = self
            .releases
            .iter()
            .filter(|r| r.package_type == Some(PackageType::Go))
            .filter_map(|r| crate::package::go::major_warning(&r.path, &r.name, &r.version));
        self.breaking_warnings()
            .into_iter()
            .chain(go_modules)
            .collect()
    }

    /// A warning per entry typed `breaking` whose bump isn't major.
    pub fn breaking_warnings(&self) -> Vec<String> {
        // An inherited entry was warned about in the package it came from.
        let releases = self.releases.iter().flat_map(|r| {
            r.entries
                .iter()
                .filter(|e| e.inherited_from.is_none())
                .map(move |e| {
                    (
                        e.changeset.as_str(),
                        e.kind.as_str(),
                        r.name.as_str(),
                        e.bump,
                    )
                })
        });
        let none = self.none_entries.iter().flat_map(|n| {
            let id = n.changesets.first().map_or("changeset", String::as_str);
            n.packages
                .iter()
                .map(move |p| (id, n.kind.as_str(), p.as_str(), BumpLevel::None))
        });
        releases
            .chain(none)
            .filter_map(|(id, kind, package, bump)| {
                groups::breaking_warning(&format!("{id}.md"), kind, package, bump)
            })
            .collect()
    }
}

fn extract_title(body: &str) -> String {
    body.lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim_start_matches('#')
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_pkg(name: &str, version: &str) -> Package {
        Package {
            name: name.to_string(),
            path: std::path::PathBuf::from("."),
            package_type: crate::package::types::PackageType::Cargo,
            version: Version::parse(version).unwrap(),
        }
    }

    fn make_cs(packages: &[(&str, BumpLevel)], body: &str, name: &str) -> Changeset {
        Changeset {
            packages: packages.iter().map(|(n, b)| (n.to_string(), *b)).collect(),
            body: body.to_string(),
            filename: Some(name.to_string()),
            kind: None,
            scope: None,
            origin: None,
        }
    }

    #[test]
    fn single_package_patch() {
        let packages = vec![make_pkg("mylib", "1.0.0")];
        let changesets = vec![make_cs(&[("mylib", BumpLevel::Patch)], "#### Fix", "cs1")];

        let plan = assemble(&changesets, &packages, &Config::default(), None);
        assert_eq!(plan.releases.len(), 1);
        assert_eq!(plan.releases[0].name, "mylib");
        assert_eq!(plan.releases[0].version, Version::new(1, 0, 1));
        assert_eq!(plan.releases[0].bump, BumpLevel::Patch);
    }

    #[test]
    fn highest_bump_wins() {
        let packages = vec![make_pkg("mylib", "1.0.0")];
        let changesets = vec![
            make_cs(&[("mylib", BumpLevel::Patch)], "#### Fix", "cs1"),
            make_cs(&[("mylib", BumpLevel::Minor)], "#### Feature", "cs2"),
        ];

        let plan = assemble(&changesets, &packages, &Config::default(), None);
        assert_eq!(plan.releases.len(), 1);
        assert_eq!(plan.releases[0].version, Version::new(1, 1, 0));
        assert_eq!(plan.releases[0].bump, BumpLevel::Minor);
    }

    #[test]
    fn none_bump_no_version_change() {
        let packages = vec![make_pkg("mylib", "1.0.0")];
        let changesets = vec![make_cs(
            &[("mylib", BumpLevel::None)],
            "#### CI update",
            "cs1",
        )];

        let plan = assemble(&changesets, &packages, &Config::default(), None);
        assert!(plan.releases.is_empty());
        assert_eq!(plan.none_entries.len(), 1);
        assert_eq!(plan.none_entries[0].title, "CI update");
    }

    #[test]
    fn none_plus_patch_equals_patch() {
        let packages = vec![make_pkg("mylib", "1.0.0")];
        let changesets = vec![
            make_cs(&[("mylib", BumpLevel::None)], "#### CI", "cs1"),
            make_cs(&[("mylib", BumpLevel::Patch)], "#### Fix", "cs2"),
        ];

        let plan = assemble(&changesets, &packages, &Config::default(), None);
        assert_eq!(plan.releases.len(), 1);
        assert_eq!(plan.releases[0].version, Version::new(1, 0, 1));
        assert!(!plan.releases[0].changelog.contains("CI"));
        assert_eq!(plan.releases[0].changesets, vec!["cs2".to_string()]);
        assert_eq!(plan.none_entries.len(), 1);
        assert_eq!(plan.none_entries[0].title, "CI");
    }

    #[test]
    fn none_bump_on_default_package_stays_out_of_release() {
        let packages = vec![make_pkg("mylib", "0.0.0")];
        let changesets = vec![
            make_cs(&[("default", BumpLevel::Minor)], "#### Feature", "cs1"),
            make_cs(
                &[("default", BumpLevel::None)],
                "#### CI: fail PRs whose changesets don't parse",
                "cs2",
            ),
        ];

        let plan = assemble(&changesets, &packages, &Config::default(), None);
        assert_eq!(plan.releases.len(), 1);
        assert_eq!(plan.releases[0].changelog, "#### Feature");
        assert_eq!(plan.none_entries.len(), 1);
        assert_eq!(plan.none_entries[0].changesets, vec!["cs2".to_string()]);
    }

    #[test]
    fn none_bump_listed_once_across_packages() {
        let packages = vec![make_pkg("a", "1.0.0"), make_pkg("b", "1.0.0")];
        let changesets = vec![make_cs(
            &[("a", BumpLevel::None), ("b", BumpLevel::None)],
            "#### CI",
            "cs1",
        )];

        let plan = assemble(&changesets, &packages, &Config::default(), None);
        assert!(plan.releases.is_empty());
        assert_eq!(plan.none_entries.len(), 1);
    }

    #[test]
    fn mixed_changeset_not_repeated_as_none_entry() {
        let packages = vec![make_pkg("a", "1.0.0"), make_pkg("b", "1.0.0")];
        let changesets = vec![make_cs(
            &[("a", BumpLevel::Patch), ("b", BumpLevel::None)],
            "#### Fix",
            "cs1",
        )];

        let plan = assemble(&changesets, &packages, &Config::default(), None);
        assert_eq!(plan.releases.len(), 1);
        assert_eq!(plan.releases[0].name, "a");
        assert!(plan.none_entries.is_empty());
    }

    #[test]
    fn default_maps_to_single_package() {
        let packages = vec![make_pkg("mylib", "1.0.0")];
        let changesets = vec![make_cs(&[("default", BumpLevel::Patch)], "#### Fix", "cs1")];

        let plan = assemble(&changesets, &packages, &Config::default(), None);
        assert_eq!(plan.releases.len(), 1);
        assert_eq!(plan.releases[0].name, "mylib");
    }

    #[test]
    fn monorepo_independent_bumps() {
        let packages = vec![make_pkg("backend", "1.0.0"), make_pkg("frontend", "2.0.0")];
        let changesets = vec![
            make_cs(&[("backend", BumpLevel::Minor)], "#### API", "cs1"),
            make_cs(&[("frontend", BumpLevel::Patch)], "#### UI fix", "cs2"),
        ];

        let plan = assemble(&changesets, &packages, &Config::default(), None);
        assert_eq!(plan.releases.len(), 2);

        let backend = plan.releases.iter().find(|r| r.name == "backend").unwrap();
        assert_eq!(backend.version, Version::new(1, 1, 0));

        let frontend = plan.releases.iter().find(|r| r.name == "frontend").unwrap();
        assert_eq!(frontend.version, Version::new(2, 0, 1));
    }

    #[test]
    fn multi_package_changeset() {
        let packages = vec![make_pkg("mylib", "1.0.0"), make_pkg("my-api", "2.0.0")];
        let changesets = vec![make_cs(
            &[("mylib", BumpLevel::Patch), ("my-api", BumpLevel::Minor)],
            "#### Shared fix",
            "cs1",
        )];

        let plan = assemble(&changesets, &packages, &Config::default(), None);
        assert_eq!(plan.releases.len(), 2);
    }

    #[test]
    fn changelog_combines_bodies() {
        let packages = vec![make_pkg("mylib", "1.0.0")];
        let changesets = vec![
            make_cs(&[("mylib", BumpLevel::Patch)], "#### Fix one", "cs1"),
            make_cs(&[("mylib", BumpLevel::Patch)], "#### Fix two", "cs2"),
        ];

        let plan = assemble(&changesets, &packages, &Config::default(), None);
        assert!(plan.releases[0].changelog.contains("Fix one"));
        assert!(plan.releases[0].changelog.contains("Fix two"));
    }

    #[test]
    fn major_bump() {
        let packages = vec![make_pkg("mylib", "1.2.3")];
        let changesets = vec![make_cs(
            &[("mylib", BumpLevel::Major)],
            "#### Breaking",
            "cs1",
        )];

        let plan = assemble(&changesets, &packages, &Config::default(), None);
        assert_eq!(plan.releases[0].version, Version::new(2, 0, 0));
    }

    #[test]
    fn empty_changesets() {
        let packages = vec![make_pkg("mylib", "1.0.0")];
        let plan = assemble(&[], &packages, &Config::default(), None);
        assert!(plan.releases.is_empty());
        assert!(plan.none_entries.is_empty());
    }

    fn make_config_with_fixed(group_name: &str, members: &[&str]) -> Config {
        let mut groups = BTreeMap::new();
        groups.insert(
            group_name.to_string(),
            crate::config::GroupConfig {
                fixed: members.iter().map(|s| s.to_string()).collect(),
                linked: vec![],
            },
        );
        Config {
            groups,
            ..Default::default()
        }
    }

    fn make_config_with_linked(group_name: &str, members: &[&str]) -> Config {
        let mut groups = BTreeMap::new();
        groups.insert(
            group_name.to_string(),
            crate::config::GroupConfig {
                fixed: vec![],
                linked: members.iter().map(|s| s.to_string()).collect(),
            },
        );
        Config {
            groups,
            ..Default::default()
        }
    }

    #[test]
    fn fixed_group_all_members_bump() {
        let packages = vec![
            make_pkg("core-lib", "1.0.0"),
            make_pkg("core-macros", "1.0.0"),
        ];
        let changesets = vec![make_cs(
            &[("core-lib", BumpLevel::Minor)],
            "#### Feature",
            "cs1",
        )];
        let config = make_config_with_fixed("core", &["core-lib", "core-macros"]);

        let plan = assemble(&changesets, &packages, &config, None);
        assert_eq!(plan.releases.len(), 2);

        let lib = plan.releases.iter().find(|r| r.name == "core-lib").unwrap();
        assert_eq!(lib.version, Version::new(1, 1, 0));
        assert_eq!(lib.bump, BumpLevel::Minor);

        let macros = plan
            .releases
            .iter()
            .find(|r| r.name == "core-macros")
            .unwrap();
        assert_eq!(macros.version, Version::new(1, 1, 0));
        assert_eq!(macros.bump, BumpLevel::Minor);
    }

    #[test]
    fn fixed_group_highest_bump_wins() {
        let packages = vec![make_pkg("a", "1.0.0"), make_pkg("b", "1.0.0")];
        let changesets = vec![
            make_cs(&[("a", BumpLevel::Patch)], "#### Fix", "cs1"),
            make_cs(&[("b", BumpLevel::Minor)], "#### Feature", "cs2"),
        ];
        let config = make_config_with_fixed("group", &["a", "b"]);

        let plan = assemble(&changesets, &packages, &config, None);
        assert_eq!(plan.releases.len(), 2);

        let a = plan.releases.iter().find(|r| r.name == "a").unwrap();
        assert_eq!(a.bump, BumpLevel::Minor);
        let b = plan.releases.iter().find(|r| r.name == "b").unwrap();
        assert_eq!(b.bump, BumpLevel::Minor);
    }

    #[test]
    fn fixed_group_no_changesets_no_bump() {
        let packages = vec![make_pkg("a", "1.0.0"), make_pkg("b", "1.0.0")];
        let config = make_config_with_fixed("group", &["a", "b"]);

        let plan = assemble(&[], &packages, &config, None);
        assert!(plan.releases.is_empty());
    }

    #[test]
    fn linked_group_only_changed_members_bump() {
        let packages = vec![make_pkg("util-a", "1.0.0"), make_pkg("util-b", "1.0.0")];
        let changesets = vec![make_cs(&[("util-a", BumpLevel::Patch)], "#### Fix", "cs1")];
        let config = make_config_with_linked("utils", &["util-a", "util-b"]);

        let plan = assemble(&changesets, &packages, &config, None);
        assert_eq!(plan.releases.len(), 1);
        assert_eq!(plan.releases[0].name, "util-a");
    }

    #[test]
    fn linked_group_both_bump_to_highest() {
        let packages = vec![make_pkg("util-a", "1.0.0"), make_pkg("util-b", "1.0.0")];
        let changesets = vec![
            make_cs(&[("util-a", BumpLevel::Patch)], "#### Fix", "cs1"),
            make_cs(&[("util-b", BumpLevel::Minor)], "#### Feature", "cs2"),
        ];
        let config = make_config_with_linked("utils", &["util-a", "util-b"]);

        let plan = assemble(&changesets, &packages, &config, None);
        assert_eq!(plan.releases.len(), 2);

        let a = plan.releases.iter().find(|r| r.name == "util-a").unwrap();
        assert_eq!(a.bump, BumpLevel::Minor);
        let b = plan.releases.iter().find(|r| r.name == "util-b").unwrap();
        assert_eq!(b.bump, BumpLevel::Minor);
    }

    #[test]
    fn linked_group_no_changesets_no_bump() {
        let packages = vec![make_pkg("a", "1.0.0"), make_pkg("b", "1.0.0")];
        let config = make_config_with_linked("group", &["a", "b"]);

        let plan = assemble(&[], &packages, &config, None);
        assert!(plan.releases.is_empty());
    }

    fn make_cascade_config(mode: &str) -> Config {
        Config {
            update_internal_dependencies: Some(mode.to_string()),
            ..Default::default()
        }
    }

    fn setup_cargo_dep_pair() -> (tempfile::TempDir, Package, Package) {
        let dir = tempfile::tempdir().unwrap();

        let a_dir = dir.path().join("a");
        std::fs::create_dir_all(&a_dir).unwrap();
        std::fs::write(
            a_dir.join("Cargo.toml"),
            "[package]\nname = \"a\"\nversion = \"1.0.0\"\n",
        )
        .unwrap();

        let b_dir = dir.path().join("b");
        std::fs::create_dir_all(&b_dir).unwrap();
        std::fs::write(
            b_dir.join("Cargo.toml"),
            "[package]\nname = \"b\"\nversion = \"1.0.0\"\n\n[dependencies]\na = \"1\"\n",
        )
        .unwrap();

        let pkg_a = Package {
            name: "a".to_string(),
            path: a_dir,
            package_type: crate::package::types::PackageType::Cargo,
            version: Version::parse("1.0.0").unwrap(),
        };
        let pkg_b = Package {
            name: "b".to_string(),
            path: b_dir,
            package_type: crate::package::types::PackageType::Cargo,
            version: Version::parse("1.0.0").unwrap(),
        };

        (dir, pkg_a, pkg_b)
    }

    #[test]
    fn cascade_patch_to_dependent() {
        let (_dir, pkg_a, pkg_b) = setup_cargo_dep_pair();
        let packages = vec![pkg_a, pkg_b];
        let changesets = vec![make_cs(&[("a", BumpLevel::Patch)], "#### Fix", "cs1")];
        let config = make_cascade_config("patch");

        let plan = assemble(&changesets, &packages, &config, None);
        assert_eq!(plan.releases.len(), 2);

        let a = plan.releases.iter().find(|r| r.name == "a").unwrap();
        assert_eq!(a.version, Version::new(1, 0, 1));

        let b = plan.releases.iter().find(|r| r.name == "b").unwrap();
        assert_eq!(b.version, Version::new(1, 0, 1));
        assert_eq!(b.bump, BumpLevel::Patch);
    }

    #[test]
    fn cascade_disabled_by_default() {
        let (_dir, pkg_a, pkg_b) = setup_cargo_dep_pair();
        let packages = vec![pkg_a, pkg_b];
        let changesets = vec![make_cs(&[("a", BumpLevel::Patch)], "#### Fix", "cs1")];
        let config = Config::default();

        let plan = assemble(&changesets, &packages, &config, None);
        assert_eq!(plan.releases.len(), 1);
        assert_eq!(plan.releases[0].name, "a");
    }

    #[test]
    fn cascade_none_mode_disabled() {
        let (_dir, pkg_a, pkg_b) = setup_cargo_dep_pair();
        let packages = vec![pkg_a, pkg_b];
        let changesets = vec![make_cs(&[("a", BumpLevel::Patch)], "#### Fix", "cs1")];
        let config = make_cascade_config("none");

        let plan = assemble(&changesets, &packages, &config, None);
        assert_eq!(plan.releases.len(), 1);
        assert_eq!(plan.releases[0].name, "a");
    }

    #[test]
    fn cascade_does_not_override_higher_bump() {
        let (_dir, pkg_a, pkg_b) = setup_cargo_dep_pair();
        let packages = vec![pkg_a, pkg_b];
        let changesets = vec![
            make_cs(&[("a", BumpLevel::Patch)], "#### Fix", "cs1"),
            make_cs(&[("b", BumpLevel::Minor)], "#### Feature", "cs2"),
        ];
        let config = make_cascade_config("patch");

        let plan = assemble(&changesets, &packages, &config, None);
        assert_eq!(plan.releases.len(), 2);

        let b = plan.releases.iter().find(|r| r.name == "b").unwrap();
        assert_eq!(b.bump, BumpLevel::Minor);
    }

    #[test]
    fn cascade_transitive_three_deep() {
        let dir = tempfile::tempdir().unwrap();

        let a_dir = dir.path().join("a");
        std::fs::create_dir_all(&a_dir).unwrap();
        std::fs::write(
            a_dir.join("Cargo.toml"),
            "[package]\nname = \"a\"\nversion = \"1.0.0\"\n",
        )
        .unwrap();

        let b_dir = dir.path().join("b");
        std::fs::create_dir_all(&b_dir).unwrap();
        std::fs::write(
            b_dir.join("Cargo.toml"),
            "[package]\nname = \"b\"\nversion = \"1.0.0\"\n\n[dependencies]\na = \"1\"\n",
        )
        .unwrap();

        let c_dir = dir.path().join("c");
        std::fs::create_dir_all(&c_dir).unwrap();
        std::fs::write(
            c_dir.join("Cargo.toml"),
            "[package]\nname = \"c\"\nversion = \"1.0.0\"\n\n[dependencies]\nb = \"1\"\n",
        )
        .unwrap();

        let packages = vec![
            Package {
                name: "a".to_string(),
                path: a_dir,
                package_type: crate::package::types::PackageType::Cargo,
                version: Version::parse("1.0.0").unwrap(),
            },
            Package {
                name: "b".to_string(),
                path: b_dir,
                package_type: crate::package::types::PackageType::Cargo,
                version: Version::parse("1.0.0").unwrap(),
            },
            Package {
                name: "c".to_string(),
                path: c_dir,
                package_type: crate::package::types::PackageType::Cargo,
                version: Version::parse("1.0.0").unwrap(),
            },
        ];
        let changesets = vec![make_cs(&[("a", BumpLevel::Patch)], "#### Fix", "cs1")];
        let config = make_cascade_config("patch");

        let plan = assemble(&changesets, &packages, &config, None);
        assert_eq!(plan.releases.len(), 3);
        assert!(plan.releases.iter().any(|r| r.name == "c"));
    }

    fn npm_pkg(root: &std::path::Path, name: &str, version: &str, deps: &[&str]) -> Package {
        let dir = root.join(name.replace('/', "_"));
        std::fs::create_dir_all(&dir).unwrap();
        let deps: serde_json::Map<String, serde_json::Value> = deps
            .iter()
            .map(|d| (d.to_string(), serde_json::json!("workspace:*")))
            .collect();
        let manifest = serde_json::json!({"name": name, "version": version, "dependencies": deps});
        std::fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
        Package {
            name: name.to_string(),
            path: dir,
            package_type: crate::package::types::PackageType::Npm,
            version: Version::parse(version).unwrap(),
        }
    }

    #[test]
    fn cascade_entry_lists_every_bumped_dependency_with_its_version() {
        let dir = tempfile::tempdir().unwrap();
        let packages = vec![
            npm_pkg(dir.path(), "@s/ui", "0.0.0", &[]),
            npm_pkg(dir.path(), "@s/auth", "0.1.0", &[]),
            npm_pkg(dir.path(), "@s/web", "0.1.0", &["@s/ui", "@s/auth"]),
        ];
        let changesets = vec![
            make_cs(&[("@s/ui", BumpLevel::Patch)], "Fix the button", "cs1"),
            make_cs(&[("@s/auth", BumpLevel::Minor)], "New login", "cs2"),
        ];
        let plan = assemble(&changesets, &packages, &make_cascade_config("patch"), None);

        let web = plan.releases.iter().find(|r| r.name == "@s/web").unwrap();
        assert_eq!(web.version, Version::new(0, 1, 1));
        assert_eq!(web.changesets, vec!["dependency-cascade"]);
        assert_eq!(
            web.changelog,
            "#### Updated dependencies\n\n- @s/auth@0.2.0\n- @s/ui@0.0.1"
        );
    }

    #[test]
    fn cascade_entry_follows_its_own_changeset_and_names_transitive_versions() {
        let dir = tempfile::tempdir().unwrap();
        let packages = vec![
            npm_pkg(dir.path(), "a", "1.0.0", &[]),
            npm_pkg(dir.path(), "b", "1.0.0", &["a"]),
            npm_pkg(dir.path(), "c", "2.0.0", &["b"]),
        ];
        let changesets = vec![
            make_cs(&[("a", BumpLevel::Minor)], "Feature", "cs1"),
            make_cs(&[("c", BumpLevel::Minor)], "Own change", "cs2"),
        ];
        let plan = assemble(&changesets, &packages, &make_cascade_config("patch"), None);

        let c = plan.releases.iter().find(|r| r.name == "c").unwrap();
        assert_eq!(c.version, Version::new(2, 1, 0));
        assert_eq!(c.changesets, vec!["cs2", "dependency-cascade"]);
        assert!(c.changelog.starts_with("Own change"), "{}", c.changelog);
        assert!(c.changelog.ends_with("- b@1.0.1"), "{}", c.changelog);
        let cascade = c.entries.last().unwrap();
        assert_eq!(cascade.bump, BumpLevel::Patch);
    }

    #[test]
    fn pre_release_adds_tag_and_counter() {
        let packages = vec![make_pkg("mylib", "0.5.0")];
        let changesets = vec![make_cs(
            &[("mylib", BumpLevel::Minor)],
            "#### Feature",
            "cs1",
        )];
        let pre = PreState {
            mode: "pre".to_string(),
            tag: "rc".to_string(),
            packages_released: BTreeMap::new(),
        };

        let plan = assemble(&changesets, &packages, &Config::default(), Some(&pre));
        assert_eq!(plan.releases.len(), 1);
        assert_eq!(plan.releases[0].version.to_string(), "0.6.0-rc.0");
    }

    #[test]
    fn pre_release_increments_counter() {
        let packages = vec![make_pkg("mylib", "0.5.0")];
        let changesets = vec![make_cs(
            &[("mylib", BumpLevel::Minor)],
            "#### Feature",
            "cs1",
        )];
        let pre = PreState {
            mode: "pre".to_string(),
            tag: "rc".to_string(),
            packages_released: BTreeMap::from([("mylib".to_string(), 2)]),
        };

        let plan = assemble(&changesets, &packages, &Config::default(), Some(&pre));
        assert_eq!(plan.releases[0].version.to_string(), "0.6.0-rc.2");
    }

    #[test]
    fn pre_exit_produces_stable_version() {
        let packages = vec![make_pkg("mylib", "0.5.0")];
        let changesets = vec![make_cs(
            &[("mylib", BumpLevel::Minor)],
            "#### Feature",
            "cs1",
        )];
        let pre = PreState {
            mode: "exit".to_string(),
            tag: "rc".to_string(),
            packages_released: BTreeMap::from([("mylib".to_string(), 3)]),
        };

        let plan = assemble(&changesets, &packages, &Config::default(), Some(&pre));
        assert_eq!(plan.releases[0].version.to_string(), "0.6.0");
        assert!(plan.releases[0].version.pre.is_none());
    }

    fn pre(mode: &str, released: u64) -> PreState {
        PreState {
            mode: mode.to_string(),
            tag: "beta".to_string(),
            packages_released: BTreeMap::from([("mylib".to_string(), released)]),
        }
    }

    fn released(version: &str, bump: BumpLevel, pre_state: Option<&PreState>) -> String {
        let packages = vec![make_pkg("mylib", version)];
        let changesets = vec![make_cs(&[("mylib", bump)], "#### Change", "cs1")];
        let plan = assemble(&changesets, &packages, &Config::default(), pre_state);
        plan.releases[0].version.to_string()
    }

    #[test]
    fn pre_release_patch_after_patch_keeps_the_base_version() {
        let state = pre("pre", 1);
        assert_eq!(
            released("1.0.1-beta.0", BumpLevel::Patch, Some(&state)),
            "1.0.1-beta.1"
        );
    }

    #[test]
    fn pre_release_higher_bump_moves_the_base_version() {
        let state = pre("pre", 2);
        assert_eq!(
            released("1.0.1-beta.1", BumpLevel::Minor, Some(&state)),
            "1.1.0-beta.2"
        );
        assert_eq!(
            released("1.1.0-beta.2", BumpLevel::Minor, Some(&pre("pre", 3))),
            "1.1.0-beta.3"
        );
        assert_eq!(
            released("1.1.0-beta.3", BumpLevel::Major, Some(&pre("pre", 4))),
            "2.0.0-beta.4"
        );
    }

    #[test]
    fn pre_exit_releases_the_pre_release_without_another_bump() {
        let state = pre("exit", 2);
        assert_eq!(
            released("1.0.1-beta.1", BumpLevel::Patch, Some(&state)),
            "1.0.1"
        );
        assert_eq!(
            released("1.0.1-beta.1", BumpLevel::Minor, Some(&state)),
            "1.1.0"
        );
    }

    #[test]
    fn bump_outside_pre_mode_releases_a_pre_release_version() {
        assert_eq!(released("2.0.0-rc.1", BumpLevel::Patch, None), "2.0.0");
        assert_eq!(released("2.0.0-rc.1", BumpLevel::Minor, None), "2.0.0");
        assert_eq!(released("2.0.0-rc.1", BumpLevel::Major, None), "2.0.0");
        assert_eq!(released("1.2.3-rc.0", BumpLevel::Minor, None), "1.3.0");
        assert_eq!(released("1.2.0-rc.0", BumpLevel::Major, None), "2.0.0");
    }

    #[test]
    fn no_pre_state_produces_stable_version() {
        let packages = vec![make_pkg("mylib", "1.0.0")];
        let changesets = vec![make_cs(&[("mylib", BumpLevel::Patch)], "#### Fix", "cs1")];

        let plan = assemble(&changesets, &packages, &Config::default(), None);
        assert_eq!(plan.releases[0].version.to_string(), "1.0.1");
        assert!(plan.releases[0].version.pre.is_none());
    }

    fn grouped() -> Config {
        let mut config = Config::default();
        config.changelog.group = true;
        config
    }

    fn typed(mut cs: Changeset, kind: &str) -> Changeset {
        cs.kind = Some(kind.to_string());
        cs
    }

    #[test]
    fn flat_changelog_is_unchanged_but_entries_are_typed() {
        let packages = vec![make_pkg("mylib", "1.0.0")];
        let changesets = vec![
            make_cs(
                &[("mylib", BumpLevel::Patch)],
                "#### fix(ui): Button",
                "cs1",
            ),
            make_cs(&[("mylib", BumpLevel::Minor)], "Biomes", "cs2"),
        ];
        let plan = assemble(&changesets, &packages, &Config::default(), None);
        let r = &plan.releases[0];
        assert_eq!(r.changelog, "#### fix(ui): Button\n\nBiomes");
        assert_eq!(r.entries[0].kind, "fix");
        assert_eq!(r.entries[0].scope.as_deref(), Some("ui"));
        assert_eq!(r.entries[0].summary, "Button");
        assert_eq!(r.entries[0].group, None);
        assert_eq!(r.entries[1].kind, "feat");
        assert_eq!(r.entries[1].bump, BumpLevel::Minor);
    }

    #[test]
    fn grouped_changelog_lists_by_type() {
        let packages = vec![make_pkg("mylib", "1.0.0")];
        let changesets = vec![
            make_cs(&[("mylib", BumpLevel::Patch)], "Fix the crash", "cs1"),
            make_cs(
                &[("mylib", BumpLevel::Minor)],
                "#### feat(world): Biomes\n\nThree of them.",
                "cs2",
            ),
            typed(
                make_cs(&[("mylib", BumpLevel::Patch)], "Faster saves", "cs3"),
                "perf",
            ),
            typed(
                make_cs(&[("mylib", BumpLevel::Patch)], "Odd one", "cs4"),
                "wat",
            ),
        ];
        let plan = assemble(&changesets, &packages, &grouped(), None);
        assert_eq!(
            plan.releases[0].changelog,
            "### Features\n\n- **world:** Biomes\n\n  Three of them.\n\n\
             ### Fixes\n\n- Fix the crash\n\n\
             ### Performance\n\n- Faster saves\n\n\
             ### Other changes\n\n- Odd one"
        );
        assert_eq!(plan.releases[0].bump, BumpLevel::Minor);
        assert_eq!(
            plan.releases[0].entries[1].group.as_deref(),
            Some("Features")
        );
        assert_eq!(plan.releases[0].entries[3].group, None);
    }

    #[test]
    fn grouped_skip_drops_from_changelog_but_still_bumps() {
        let packages = vec![make_pkg("mylib", "1.0.0")];
        let mut config = Config::default();
        config.changelog.groups = vec![
            crate::config::ChangelogGroup {
                title: "Hidden".into(),
                types: vec!["test".into()],
                pattern: None,
                skip: true,
                from: None,
            },
            crate::config::ChangelogGroup {
                title: "Changes".into(),
                types: vec![],
                pattern: None,
                skip: false,
                from: None,
            },
        ];
        let changesets = vec![
            typed(
                make_cs(&[("mylib", BumpLevel::Minor)], "More tests", "cs1"),
                "test",
            ),
            make_cs(&[("mylib", BumpLevel::Patch)], "A fix", "cs2"),
            typed(
                make_cs(&[("mylib", BumpLevel::None)], "Test CI", "cs3"),
                "test",
            ),
        ];
        let plan = assemble(&changesets, &packages, &config, None);
        assert_eq!(plan.releases[0].version, Version::new(1, 1, 0));
        assert_eq!(plan.releases[0].changelog, "### Changes\n\n- A fix");
        assert!(plan.releases[0].entries[0].skip);
        assert!(plan.none_entries[0].skip);
    }

    #[test]
    fn grouped_none_entries_are_list_items() {
        let packages = vec![make_pkg("mylib", "1.0.0")];
        let changesets = vec![make_cs(
            &[("mylib", BumpLevel::None)],
            "ci(actions): Cache cargo",
            "cs1",
        )];
        let plan = assemble(&changesets, &packages, &grouped(), None);
        let n = &plan.none_entries[0];
        assert_eq!(n.body, "- **actions:** Cache cargo");
        assert_eq!(n.kind, "ci");
        assert_eq!(n.group.as_deref(), Some("Under the hood"));
    }

    #[test]
    fn grouped_combined_monorepo_nests_groups_under_packages() {
        let packages = vec![make_pkg("a", "1.0.0"), make_pkg("b", "1.0.0")];
        let changesets = vec![make_cs(&[("a", BumpLevel::Patch)], "Fix", "cs1")];
        let plan = assemble(&changesets, &packages, &grouped(), None);
        assert_eq!(plan.releases[0].changelog, "#### Fixes\n\n- Fix");
    }

    #[test]
    fn breaking_type_below_major_warns() {
        let packages = vec![make_pkg("mylib", "1.0.0")];
        let changesets = vec![
            make_cs(&[("mylib", BumpLevel::Minor)], "feat!: New saves", "cs1"),
            make_cs(&[("mylib", BumpLevel::Major)], "Drop old saves", "cs2"),
        ];
        let plan = assemble(&changesets, &packages, &Config::default(), None);
        let warnings = plan.breaking_warnings();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("cs1.md"), "{}", warnings[0]);
    }

    fn linked(grouped: bool) -> Config {
        let mut config = Config::default();
        config.changelog.group = grouped;
        config.changelog.links = true;
        config.changelog.repo_url = Some("git@github.com:o/r.git".to_string());
        config
    }

    fn from_pr(mut cs: Changeset, pr: Option<u64>) -> Changeset {
        cs.origin = Some(Origin {
            commit: "a1b2c3d4e5f60718".into(),
            author: "Ada".into(),
            pr,
            work_items: std::collections::BTreeSet::default(),
        });
        cs
    }

    #[test]
    fn grouped_links_show_pr_commit_and_issues() {
        let packages = vec![make_pkg("mylib", "1.0.0")];
        let changesets = vec![
            from_pr(
                make_cs(
                    &[("mylib", BumpLevel::Patch)],
                    "Fix #12\n\nMore on #13.",
                    "cs1",
                ),
                Some(24),
            ),
            make_cs(&[("mylib", BumpLevel::Patch)], "Local fix", "cs2"),
        ];
        let plan = assemble(&changesets, &packages, &linked(true), None);
        assert_eq!(
            plan.releases[0].changelog,
            "### Fixes\n\n\
             - Fix [#12](https://github.com/o/r/issues/12) \
             ([#24](https://github.com/o/r/pull/24), [a1b2c3d](https://github.com/o/r/commit/a1b2c3d4e5f60718))\n\n  \
             More on [#13](https://github.com/o/r/issues/13).\n\n\
             - Local fix"
        );
        let json = plan.releases[0].entries[0].to_json();
        assert_eq!(json["pr"], 24);
        assert_eq!(json["work_items"], serde_json::json!([]));
        assert_eq!(json["commit"], "a1b2c3d4e5f60718");
        assert_eq!(json["author"], "Ada");
        assert_eq!(
            plan.releases[0].entries[1].to_json()["pr"],
            serde_json::Value::Null
        );
    }

    #[test]
    fn flat_links_only_link_issues() {
        let packages = vec![make_pkg("mylib", "1.0.0")];
        let changesets = vec![from_pr(
            make_cs(&[("mylib", BumpLevel::Patch)], "#### Fix #12", "cs1"),
            Some(24),
        )];
        let plan = assemble(&changesets, &packages, &linked(false), None);
        assert_eq!(
            plan.releases[0].changelog,
            "#### Fix [#12](https://github.com/o/r/issues/12)"
        );
    }

    #[test]
    fn links_off_leave_text_alone() {
        let packages = vec![make_pkg("mylib", "1.0.0")];
        let changesets = vec![from_pr(
            make_cs(&[("mylib", BumpLevel::Patch)], "Fix #12", "cs1"),
            Some(24),
        )];
        let plan = assemble(&changesets, &packages, &grouped(), None);
        assert_eq!(plan.releases[0].changelog, "### Fixes\n\n- Fix #12");
    }

    #[test]
    fn grouped_none_entries_get_links_too() {
        let packages = vec![make_pkg("mylib", "1.0.0")];
        let changesets = vec![from_pr(
            make_cs(&[("mylib", BumpLevel::None)], "ci: Cache", "cs1"),
            None,
        )];
        let plan = assemble(&changesets, &packages, &linked(true), None);
        assert_eq!(
            plan.none_entries[0].body,
            "- Cache ([a1b2c3d](https://github.com/o/r/commit/a1b2c3d4e5f60718))"
        );
    }

    fn inline_config(group: bool) -> Config {
        let mut config = make_cascade_config("patch");
        config.changelog.include_dependencies = true;
        config.changelog.per_package = true;
        config.changelog.group = group;
        config
    }

    /// web → shell → forms → ui, plus web → ui directly; only ui and admin
    /// have changesets.
    fn app_chain(dir: &std::path::Path) -> Vec<Package> {
        vec![
            npm_pkg(dir, "@d/ui", "0.0.0", &[]),
            npm_pkg(dir, "@d/forms", "0.1.0", &["@d/ui"]),
            npm_pkg(dir, "@d/shell", "0.1.0", &["@d/forms"]),
            npm_pkg(dir, "@d/web", "0.1.0", &["@d/shell", "@d/ui"]),
            npm_pkg(dir, "@d/admin", "1.0.0", &["@d/ui"]),
        ]
    }

    #[test]
    fn inline_entries_follow_the_cascade_and_name_their_package() {
        let dir = tempfile::tempdir().unwrap();
        let changesets = vec![make_cs(
            &[("@d/ui", BumpLevel::Patch)],
            "Fixed the focus ring on buttons in Safari. AB#1234",
            "focus",
        )];
        let plan = assemble(
            &changesets,
            &app_chain(dir.path()),
            &inline_config(false),
            None,
        );

        let web = plan.releases.iter().find(|r| r.name == "@d/web").unwrap();
        assert_eq!(web.version, Version::new(0, 1, 1));
        // Once, though the cascade reaches ui both directly and via shell.
        assert_eq!(
            web.changelog,
            "@d/ui: Fixed the focus ring on buttons in Safari. AB#1234"
        );
        assert_eq!(web.entries.len(), 1);
        assert_eq!(web.entries[0].inherited_from.as_deref(), Some("@d/ui"));
        assert_eq!(web.entries[0].bump, BumpLevel::Patch);
        assert_eq!(web.entries[0].to_json()["from"], "@d/ui");

        // Packages bumped only by the cascade add nothing of their own.
        let shell = plan.releases.iter().find(|r| r.name == "@d/shell").unwrap();
        assert_eq!(shell.changelog, web.changelog);
        let ui = plan.releases.iter().find(|r| r.name == "@d/ui").unwrap();
        assert_eq!(
            ui.changelog,
            "Fixed the focus ring on buttons in Safari. AB#1234"
        );
    }

    #[test]
    fn inline_entries_skip_a_changeset_that_also_names_the_dependent() {
        let dir = tempfile::tempdir().unwrap();
        let changesets = vec![
            make_cs(
                &[("@d/ui", BumpLevel::Minor), ("@d/admin", BumpLevel::Patch)],
                "#### New date picker",
                "picker",
            ),
            make_cs(&[("@d/ui", BumpLevel::Patch)], "Fixed tabs", "tabs"),
        ];
        let plan = assemble(
            &changesets,
            &app_chain(dir.path()),
            &inline_config(false),
            None,
        );

        let admin = plan.releases.iter().find(|r| r.name == "@d/admin").unwrap();
        assert_eq!(admin.changesets, vec!["picker", "tabs"]);
        assert_eq!(admin.changelog, "#### New date picker\n\n@d/ui: Fixed tabs");
    }

    #[test]
    fn inline_headings_keep_their_level() {
        assert_eq!(
            prefix_first_line("\n##### Fixed it\n\nDetails", "@d/ui"),
            "\n##### @d/ui: Fixed it\n\nDetails"
        );
        assert_eq!(prefix_first_line("Plain", "@d/ui"), "@d/ui: Plain");
        assert_eq!(
            prefix_first_line("#hashtag first", "x"),
            "x: #hashtag first"
        );
    }

    #[test]
    fn inline_entries_in_a_grouped_changelog_use_the_package_as_scope() {
        let dir = tempfile::tempdir().unwrap();
        let mut cs = make_cs(
            &[("@d/ui", BumpLevel::Patch)],
            "Fixed the focus ring",
            "focus",
        );
        cs.kind = Some("fix".to_string());
        let plan = assemble(&[cs], &app_chain(dir.path()), &inline_config(true), None);
        let web = plan.releases.iter().find(|r| r.name == "@d/web").unwrap();
        assert!(
            web.changelog.contains("- **@d/ui:** Fixed the focus ring"),
            "{}",
            web.changelog
        );
    }

    #[test]
    fn inline_falls_back_to_the_list_without_changesets_to_copy() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = inline_config(false);
        config.groups.insert(
            "core".to_string(),
            crate::config::GroupConfig {
                fixed: vec!["@d/ui".to_string(), "@d/forms".to_string()],
                linked: vec![],
            },
        );
        // A changeset for forms moves ui through the fixed group only.
        let changesets = vec![make_cs(&[("@d/forms", BumpLevel::Patch)], "Forms fix", "f")];
        let plan = assemble(&changesets, &app_chain(dir.path()), &config, None);
        let admin = plan.releases.iter().find(|r| r.name == "@d/admin").unwrap();
        assert_eq!(
            admin.changelog,
            "#### Updated dependencies\n\n- @d/ui@0.0.1"
        );
    }

    #[test]
    fn inline_breaking_entries_warn_only_in_their_own_package() {
        let dir = tempfile::tempdir().unwrap();
        let mut cs = make_cs(
            &[("@d/ui", BumpLevel::Major)],
            "Removed Button.size",
            "drop",
        );
        cs.kind = Some("breaking".to_string());
        let plan = assemble(&[cs], &app_chain(dir.path()), &inline_config(false), None);
        assert!(
            plan.breaking_warnings().is_empty(),
            "{:?}",
            plan.breaking_warnings()
        );
    }

    fn from_group(
        title: &str,
        from: &str,
        types: &[&str],
        skip: bool,
    ) -> crate::config::ChangelogGroup {
        crate::config::ChangelogGroup {
            title: title.to_string(),
            types: types.iter().map(|t| t.to_string()).collect(),
            pattern: None,
            skip,
            from: Some(from.to_string()),
        }
    }

    /// web has a changeset of its own; ui and forms each have one that
    /// cascades into web.
    fn web_with_own_and_inherited(config: &Config) -> ReleasePlan {
        let dir = tempfile::tempdir().unwrap();
        let packages = vec![
            npm_pkg(dir.path(), "@d/ui", "0.0.0", &[]),
            npm_pkg(dir.path(), "@d/forms", "0.1.0", &[]),
            npm_pkg(dir.path(), "@d/web", "0.1.0", &["@d/ui", "@d/forms"]),
        ];
        let mut own = make_cs(
            &[("@d/web", BumpLevel::Minor)],
            "Added a search page",
            "search",
        );
        own.kind = Some("feat".to_string());
        let mut ui = make_cs(
            &[("@d/ui", BumpLevel::Patch)],
            "Fixed the focus ring",
            "focus",
        );
        ui.kind = Some("fix".to_string());
        let mut forms = make_cs(
            &[("@d/forms", BumpLevel::Patch)],
            "Fixed date parsing",
            "dates",
        );
        forms.kind = Some("fix".to_string());
        assemble(&[own, ui, forms], &packages, config, None)
    }

    fn web(plan: &ReleasePlan) -> &PlannedRelease {
        plan.releases.iter().find(|r| r.name == "@d/web").unwrap()
    }

    #[test]
    fn a_from_group_alone_puts_copied_entries_under_a_heading() {
        let mut config = inline_config(false);
        config.changelog.groups = vec![from_group("From shared packages", "*", &[], false)];
        assert!(!config.changelog.is_grouped());
        let plan = web_with_own_and_inherited(&config);
        assert_eq!(
            web(&plan).changelog,
            "Added a search page\n\n### From shared packages\n\n@d/forms: Fixed date parsing\n\n@d/ui: Fixed the focus ring"
        );
    }

    #[test]
    fn a_from_glob_takes_only_matching_packages() {
        let mut config = inline_config(false);
        config.changelog.groups = vec![from_group("From the design system", "@d/ui", &[], false)];
        let plan = web_with_own_and_inherited(&config);
        assert_eq!(
            web(&plan).changelog,
            "Added a search page\n\n@d/forms: Fixed date parsing\n\n### From the design system\n\n@d/ui: Fixed the focus ring"
        );
    }

    #[test]
    fn from_and_type_groups_combine_first_match_wins() {
        let mut config = inline_config(false);
        config.changelog.groups = vec![
            from_group("Fixes from the design system", "@d/ui", &["fix"], false),
            crate::config::ChangelogGroup {
                title: "Features".into(),
                types: vec!["feat".into()],
                pattern: None,
                skip: false,
                from: None,
            },
            crate::config::ChangelogGroup {
                title: "Fixes".into(),
                types: vec!["fix".into()],
                pattern: None,
                skip: false,
                from: None,
            },
        ];
        assert!(config.changelog.is_grouped());
        let plan = web_with_own_and_inherited(&config);
        assert_eq!(
            web(&plan).changelog,
            "### Fixes from the design system\n\n- **@d/ui:** Fixed the focus ring\n\n### Features\n\n- Added a search page\n\n### Fixes\n\n- **@d/forms:** Fixed date parsing"
        );
    }

    #[test]
    fn a_skip_from_group_leaves_copied_entries_out() {
        let mut config = inline_config(false);
        config.changelog.groups = vec![from_group("Hidden", "@d/forms", &[], true)];
        let plan = web_with_own_and_inherited(&config);
        assert_eq!(
            web(&plan).changelog,
            "Added a search page\n\n@d/ui: Fixed the focus ring\n\n#### Updated dependencies\n\n- @d/forms@0.1.1"
        );
    }

    #[test]
    fn a_from_group_in_a_shared_changelog_nests_entry_headings_below_it() {
        let mut config = inline_config(false);
        config.changelog.per_package = false;
        config.changelog.groups = vec![from_group("From shared packages", "*", &[], false)];
        let dir = tempfile::tempdir().unwrap();
        let packages = vec![
            npm_pkg(dir.path(), "@d/forms", "0.1.0", &[]),
            npm_pkg(dir.path(), "@d/web", "0.1.0", &["@d/forms"]),
        ];
        let cs = make_cs(
            &[("@d/forms", BumpLevel::Patch)],
            "#### Fixed dates\n\nDetails",
            "d",
        );
        let plan = assemble(&[cs], &packages, &config, None);
        assert_eq!(
            web(&plan).changelog,
            "#### From shared packages\n\n##### @d/forms: Fixed dates\n\nDetails"
        );
    }

    #[test]
    fn bodies_that_start_a_block_get_the_package_on_its_own_line() {
        for body in [
            "- first fix\n- second fix",
            "```js\nconst a = 1;\n```\n\nFixed the sample.",
            "| a | b |\n|---|---|",
            "> Quoted note",
            "    indented code",
            "1. numbered",
        ] {
            assert_eq!(
                prefix_first_line(body, "@d/ui"),
                format!("@d/ui:\n\n{body}"),
                "{body}"
            );
        }
        assert_eq!(prefix_first_line("", "@d/ui"), "");
    }

    #[test]
    fn a_copied_list_body_stays_a_list_in_the_changelog() {
        let dir = tempfile::tempdir().unwrap();
        let changesets = vec![make_cs(
            &[("@d/ui", BumpLevel::Patch)],
            "- first fix\n- second fix",
            "list",
        )];
        let plan = assemble(
            &changesets,
            &app_chain(dir.path()),
            &inline_config(false),
            None,
        );
        let admin = plan.releases.iter().find(|r| r.name == "@d/admin").unwrap();
        assert_eq!(admin.changelog, "@d/ui:\n\n- first fix\n- second fix");
    }

    #[test]
    fn an_empty_body_is_not_copied_and_the_version_list_stays() {
        let dir = tempfile::tempdir().unwrap();
        let changesets = vec![make_cs(&[("@d/ui", BumpLevel::Patch)], "", "empty")];
        let plan = assemble(
            &changesets,
            &app_chain(dir.path()),
            &inline_config(false),
            None,
        );
        let admin = plan.releases.iter().find(|r| r.name == "@d/admin").unwrap();
        assert_eq!(
            admin.changelog,
            "#### Updated dependencies\n\n- @d/ui@0.0.1"
        );
    }

    #[test]
    fn a_dependency_with_nothing_to_copy_is_still_listed() {
        let dir = tempfile::tempdir().unwrap();
        let packages = vec![
            npm_pkg(dir.path(), "@d/ui", "0.1.0", &[]),
            npm_pkg(dir.path(), "@d/core", "0.1.0", &[]),
            npm_pkg(dir.path(), "@d/forms", "0.1.0", &[]),
            npm_pkg(dir.path(), "@d/web", "0.1.0", &["@d/forms", "@d/ui"]),
        ];
        let mut config = inline_config(false);
        config.groups.insert(
            "core".to_string(),
            crate::config::GroupConfig {
                fixed: vec!["@d/ui".to_string(), "@d/core".to_string()],
                linked: vec![],
            },
        );
        let changesets = vec![
            make_cs(&[("@d/core", BumpLevel::Patch)], "Core fix", "core"),
            make_cs(&[("@d/forms", BumpLevel::Patch)], "Forms fix", "forms"),
        ];
        let plan = assemble(&changesets, &packages, &config, None);
        assert_eq!(
            web(&plan).changelog,
            "@d/forms: Forms fix\n\n#### Updated dependencies\n\n- @d/ui@0.1.1"
        );
    }

    #[test]
    fn from_groups_sharing_a_title_list_each_entry_once() {
        let mut config = inline_config(false);
        config.changelog.groups = vec![
            from_group("Shared", "@d/ui", &[], false),
            from_group("Shared", "@d/forms", &[], false),
        ];
        let plan = web_with_own_and_inherited(&config);
        assert_eq!(
            web(&plan).changelog,
            "Added a search page\n\n### Shared\n\n@d/forms: Fixed date parsing\n\n@d/ui: Fixed the focus ring"
        );
    }

    #[test]
    fn a_copied_entry_keeps_its_own_scope_in_json() {
        let dir = tempfile::tempdir().unwrap();
        let mut cs = make_cs(&[("@d/ui", BumpLevel::Patch)], "Fixed the ring", "focus");
        cs.kind = Some("fix".to_string());
        cs.scope = Some("button".to_string());
        let plan = assemble(&[cs], &app_chain(dir.path()), &inline_config(true), None);
        let admin = plan.releases.iter().find(|r| r.name == "@d/admin").unwrap();
        assert_eq!(admin.entries[0].to_json()["scope"], "button");
        assert!(
            admin
                .changelog
                .contains("- **@d/ui (button):** Fixed the ring"),
            "{}",
            admin.changelog
        );
    }

    #[test]
    fn a_dependency_cycle_ends() {
        let dir = tempfile::tempdir().unwrap();
        let packages = vec![
            npm_pkg(dir.path(), "a", "1.0.0", &["b"]),
            npm_pkg(dir.path(), "b", "1.0.0", &["a"]),
            npm_pkg(dir.path(), "app", "1.0.0", &["a"]),
        ];
        let changesets = vec![make_cs(&[("b", BumpLevel::Patch)], "B fix", "b")];
        let plan = assemble(&changesets, &packages, &inline_config(false), None);
        let app = plan.releases.iter().find(|r| r.name == "app").unwrap();
        assert_eq!(app.changelog, "b: B fix");
    }

    #[test]
    fn none_bump_changesets_of_a_dependency_are_not_copied() {
        let dir = tempfile::tempdir().unwrap();
        let changesets = vec![
            make_cs(&[("@d/ui", BumpLevel::Patch)], "Ui fix", "fix"),
            make_cs(&[("@d/ui", BumpLevel::None)], "Ui CI tweak", "ci"),
        ];
        let plan = assemble(
            &changesets,
            &app_chain(dir.path()),
            &inline_config(false),
            None,
        );
        let admin = plan.releases.iter().find(|r| r.name == "@d/admin").unwrap();
        assert_eq!(admin.changelog, "@d/ui: Ui fix");
    }

    #[test]
    fn copied_entries_get_issue_links() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = inline_config(false);
        config.changelog.links = true;
        config.changelog.repo_url = Some("https://github.com/o/r".to_string());
        let changesets = vec![make_cs(&[("@d/ui", BumpLevel::Patch)], "Fixed #12", "fix")];
        let plan = assemble(&changesets, &app_chain(dir.path()), &config, None);
        let admin = plan.releases.iter().find(|r| r.name == "@d/admin").unwrap();
        assert_eq!(
            admin.changelog,
            "@d/ui: Fixed [#12](https://github.com/o/r/issues/12)"
        );
    }

    #[test]
    fn a_copied_list_body_stays_under_its_package_when_grouped() {
        let dir = tempfile::tempdir().unwrap();
        let mut cs = make_cs(
            &[("@d/ui", BumpLevel::Patch)],
            "- Fixed the focus ring\n- Removed the legacy theme",
            "ui",
        );
        cs.kind = Some("fix".to_string());
        let plan = assemble(&[cs], &app_chain(dir.path()), &inline_config(true), None);
        let admin = plan.releases.iter().find(|r| r.name == "@d/admin").unwrap();
        assert_eq!(
            admin.changelog,
            "### Fixes\n\n- **@d/ui:**\n  - Fixed the focus ring\n  - Removed the legacy theme"
        );
    }

    #[test]
    fn group_true_with_only_from_groups_still_groups_own_entries_by_type() {
        let mut config = inline_config(true);
        config.changelog.groups = vec![from_group("From shared", "*", &[], false)];
        let plan = web_with_own_and_inherited(&config);
        assert_eq!(
            web(&plan).changelog,
            "### From shared\n\n- **@d/forms:** Fixed date parsing\n- **@d/ui:** Fixed the focus ring\n\n### Features\n\n- Added a search page"
        );
    }

    #[test]
    fn indented_headings_and_html_keep_their_markup() {
        assert_eq!(
            prefix_first_line("  #### Indented", "@d/ui"),
            "  #### @d/ui: Indented"
        );
        assert_eq!(
            prefix_first_line("<details>\n<summary>x</summary>", "@d/ui"),
            "@d/ui:\n\n<details>\n<summary>x</summary>"
        );
    }

    #[test]
    fn a_changeset_named_like_a_generated_entry_is_still_copied() {
        let dir = tempfile::tempdir().unwrap();
        let changesets = vec![make_cs(
            &[("@d/ui", BumpLevel::Patch)],
            "Ui fix",
            "fixed-group",
        )];
        let plan = assemble(
            &changesets,
            &app_chain(dir.path()),
            &inline_config(false),
            None,
        );
        let admin = plan.releases.iter().find(|r| r.name == "@d/admin").unwrap();
        assert_eq!(admin.changelog, "@d/ui: Ui fix");
    }

    #[test]
    fn copied_entries_follow_pre_release_versions() {
        let dir = tempfile::tempdir().unwrap();
        let pre = crate::release::pre::PreState {
            mode: "pre".to_string(),
            tag: "beta".to_string(),
            packages_released: std::collections::BTreeMap::default(),
        };
        let changesets = vec![make_cs(&[("@d/ui", BumpLevel::Patch)], "Ui fix", "fix")];
        let plan = assemble(
            &changesets,
            &app_chain(dir.path()),
            &inline_config(false),
            Some(&pre),
        );
        let admin = plan.releases.iter().find(|r| r.name == "@d/admin").unwrap();
        assert_eq!(admin.version.pre.as_deref(), Some("beta.0"));
        assert_eq!(admin.changelog, "@d/ui: Ui fix");
    }

    #[test]
    fn the_version_pr_body_shows_copied_entries_once_for_many_apps() {
        let dir = tempfile::tempdir().unwrap();
        let changesets = vec![make_cs(&[("@d/ui", BumpLevel::Patch)], "Ui fix", "fix")];
        let plan = assemble(
            &changesets,
            &app_chain(dir.path()),
            &inline_config(false),
            None,
        );
        let body = crate::release::pr_body::render(
            &plan,
            &crate::release::pr_body::Body::sections(
                crate::changelog::links::Forge::GitHub,
                crate::release::pr_body::GITHUB_LIMIT,
            ),
        )
        .unwrap();
        assert_eq!(body.matches("@d/ui: Ui fix").count(), 1, "{body}");
        assert!(body.contains("@d/admin 1.0.0 → 1.0.1"), "{body}");
        assert!(body.contains("@d/web 0.1.0 → 0.1.1"), "{body}");
    }

    #[test]
    fn a_copied_list_keeps_issue_references_in_its_code_unlinked() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = inline_config(true);
        config.changelog.links = true;
        config.changelog.repo_url = Some("https://github.com/o/r".to_string());
        let mut cs = make_cs(
            &[("@d/ui", BumpLevel::Patch)],
            "- Fix one\n\n  ```sh\n  echo #5\n  ```\n- Fix two #6",
            "ui",
        );
        cs.kind = Some("fix".to_string());
        let plan = assemble(&[cs], &app_chain(dir.path()), &config, None);
        let admin = plan.releases.iter().find(|r| r.name == "@d/admin").unwrap();
        assert!(
            admin.changelog.contains("    echo #5\n"),
            "{}",
            admin.changelog
        );
        assert!(
            admin
                .changelog
                .contains("Fix two [#6](https://github.com/o/r/issues/6)"),
            "{}",
            admin.changelog
        );
        assert!(
            admin.changelog.contains("- **@d/ui:**\n  - Fix one"),
            "{}",
            admin.changelog
        );
    }

    #[test]
    fn a_copied_list_demotes_its_headings_like_any_entry() {
        let dir = tempfile::tempdir().unwrap();
        let mut cs = make_cs(
            &[("@d/ui", BumpLevel::Patch)],
            "- Feature\n\n# Heading in body",
            "ui",
        );
        cs.kind = Some("fix".to_string());
        let plan = assemble(&[cs], &app_chain(dir.path()), &inline_config(true), None);
        let admin = plan.releases.iter().find(|r| r.name == "@d/admin").unwrap();
        assert!(
            admin.changelog.contains("  ##### Heading in body"),
            "{}",
            admin.changelog
        );
        assert!(
            !admin.changelog.contains("  # Heading"),
            "{}",
            admin.changelog
        );
    }

    #[test]
    fn the_version_pr_body_collapses_packages_whose_copies_are_all_hidden() {
        let mut config = inline_config(false);
        config.changelog.groups = vec![from_group("Hidden", "*", &[], true)];
        let dir = tempfile::tempdir().unwrap();
        let changesets = vec![
            make_cs(&[("@d/ui", BumpLevel::Patch)], "Ui fix", "fix"),
            make_cs(&[("@d/admin", BumpLevel::Minor)], "Admin feature", "feat"),
        ];
        let plan = assemble(&changesets, &app_chain(dir.path()), &config, None);
        let body = crate::release::pr_body::render(
            &plan,
            &crate::release::pr_body::Body::sections(
                crate::changelog::links::Forge::GitHub,
                crate::release::pr_body::GITHUB_LIMIT,
            ),
        )
        .unwrap();
        // web only has a hidden copy: one line. admin has its own entry: a section.
        assert!(body.contains("## Dependency updates only"), "{body}");
        assert!(body.contains("- @d/web 0.1.0 → 0.1.1"), "{body}");
        assert!(body.contains("## @d/admin 1.0.0 → 1.1.0"), "{body}");
    }
}
