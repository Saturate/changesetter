use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::Context;

use crate::changelog::generator;
use crate::changelog::template::{self, Inputs, Tags};
use crate::changeset::reader;
use crate::config::{ChangelogTemplate, Config};
use crate::errors::ChangesetterError;
use crate::package::types::{PackageType, Version};
use crate::release::plan::{self, ReleasePlan};

pub struct ExecuteOptions<'a> {
    pub dry_run: bool,
    pub no_commit: bool,
    pub snapshot: Option<String>,
    /// Read where each changeset came from in git, for `--output json`.
    /// Always done when `[changelog] links` is on.
    pub origins: bool,
    /// Fail before anything is written when a release's tag already exists
    /// or two releases format to the same tag. `release` tags after it
    /// commits, and with `--no-commit` the caller tags from the JSON.
    pub check_tags: bool,
    /// Asked for the pull request behind each commit whose message names
    /// none, when history is read. `version-pr` passes its forge client.
    pub pr_lookup: Option<&'a dyn crate::forge::Forge>,
}

pub struct ExecuteResult {
    pub plan: ReleasePlan,
    pub date: String,
    pub config: Config,
    pub is_monorepo: bool,
}

pub fn execute_version(repo_root: &Path, opts: &ExecuteOptions) -> anyhow::Result<ExecuteResult> {
    let config = Config::load(repo_root)?;
    let changeset_dir = config.changeset_dir(repo_root);
    let changesets = read_changesets(repo_root, &config, opts)?;

    if changesets.is_empty() && !crate::release::pre::exit_pending(&changeset_dir) {
        eprintln!("No pending changesets, nothing to release.");
        return Ok(ExecuteResult {
            plan: ReleasePlan::default(),
            date: String::default(),
            is_monorepo: false,
            config,
        });
    }

    let packages = crate::package::detector::detect_packages(repo_root, &config)?;
    let is_monorepo = packages.len() > 1;
    let pre_state = crate::release::pre::read_pre_state(&changeset_dir);
    let mut release_plan = plan_release(
        repo_root,
        &config,
        &changesets,
        &packages,
        pre_state.as_ref(),
        opts,
    )?;

    if release_plan.releases.is_empty() && release_plan.none_entries.is_empty() {
        consume_empty_changesets(repo_root, &changesets, &release_plan, &config, opts)?;
        return Ok(ExecuteResult {
            plan: release_plan,
            date: String::default(),
            is_monorepo,
            config,
        });
    }

    if opts.check_tags && opts.snapshot.is_none() {
        check_planned_tags(repo_root, &release_plan, &config, is_monorepo)?;
    }

    let date = today();
    if opts.snapshot.is_none() {
        apply_changelog_template(repo_root, &config, &mut release_plan, &date, is_monorepo)?;
    }

    if opts.dry_run {
        print_dry_run(&release_plan, &date);
        return Ok(ExecuteResult {
            plan: release_plan,
            date,
            is_monorepo,
            config,
        });
    }

    let inputs = WriteInputs {
        packages: &packages,
        changesets: &changesets,
        pre_state: pre_state.as_ref(),
        date: &date,
        is_monorepo,
    };
    write_or_snapshot(repo_root, &mut release_plan, &config, &inputs, opts)?;

    Ok(ExecuteResult {
        plan: release_plan,
        date,
        is_monorepo,
        config,
    })
}

fn plan_release(
    repo_root: &Path,
    config: &Config,
    changesets: &[crate::changeset::types::Changeset],
    packages: &[crate::package::types::Package],
    pre_state: Option<&crate::release::pre::PreState>,
    opts: &ExecuteOptions,
) -> anyhow::Result<ReleasePlan> {
    let pre_ref = if opts.snapshot.is_some() {
        None
    } else {
        pre_state
    };
    let release_plan = plan::assemble(changesets, packages, config, pre_ref);
    plan::check(repo_root, &release_plan, changesets, packages, config)?;
    if opts.snapshot.is_none() {
        plan::check_version_files_committable(repo_root, &release_plan)?;
        if !opts.no_commit {
            plan::check_manifests_restorable(repo_root, &release_plan)?;
        }
    }
    for warning in release_plan.warnings() {
        eprintln!("{warning}");
    }
    Ok(release_plan)
}

fn write_or_snapshot(
    repo_root: &Path,
    release_plan: &mut ReleasePlan,
    config: &Config,
    inputs: &WriteInputs,
    opts: &ExecuteOptions,
) -> anyhow::Result<()> {
    if !opts.no_commit && !crate::git::is_working_tree_clean(repo_root)? {
        anyhow::bail!(ChangesetterError::DirtyWorkingTree);
    }
    if let Some(tag) = &opts.snapshot {
        return apply_snapshot(repo_root, release_plan, tag, inputs.packages);
    }
    if opts.no_commit {
        write_release(repo_root, release_plan, config, inputs, opts)
    } else {
        restoring_on_error(repo_root, || {
            write_release(repo_root, release_plan, config, inputs, opts)
        })
    }
}

/// What writing a release needs besides the plan and config.
struct WriteInputs<'a> {
    packages: &'a [crate::package::types::Package],
    changesets: &'a [crate::changeset::types::Changeset],
    pre_state: Option<&'a crate::release::pre::PreState>,
    date: &'a str,
    is_monorepo: bool,
}

/// Bumps the manifests, runs the hooks, writes the changelogs, consumes
/// the changesets and commits, in that order.
fn write_release(
    repo_root: &Path,
    release_plan: &mut ReleasePlan,
    config: &Config,
    inputs: &WriteInputs,
    opts: &ExecuteOptions,
) -> anyhow::Result<()> {
    for release in &release_plan.releases {
        apply_version_bump(repo_root, &release.name, &release.version, inputs.packages)?;
    }
    crate::release::deps::write_ranges(&release_plan.range_updates, repo_root)?;
    run_post_bump_hooks(repo_root, config)?;

    let writes = write_changelogs(
        repo_root,
        release_plan,
        inputs.packages,
        config,
        inputs.date,
        inputs.is_monorepo,
    )?;
    // Tag messages and the JSON output read `changelog`, so it has to carry
    // what landed in the version section, absorbed Unreleased notes included.
    writes.apply_to(release_plan);

    let changeset_dir = config.changeset_dir(repo_root);
    remove_changesets(&changeset_dir, inputs.changesets)?;
    if let Some(state) = inputs.pre_state {
        update_pre_state(&changeset_dir, state, release_plan)?;
    }

    if !opts.no_commit {
        commit_version_changes(repo_root, release_plan, config, &writes.paths)?;
    }

    for release in &release_plan.releases {
        eprintln!(
            "{} {} -> {}",
            release.name, release.previous_version, release.version
        );
    }
    Ok(())
}

/// Only empty changesets: nothing to bump or write, but they are consumed
/// like any other, or they'd sit there forever.
fn consume_empty_changesets(
    repo_root: &Path,
    changesets: &[crate::changeset::types::Changeset],
    release_plan: &ReleasePlan,
    config: &Config,
    opts: &ExecuteOptions,
) -> anyhow::Result<()> {
    let changeset_dir = config.changeset_dir(repo_root);
    let empty = changesets.iter().filter(|c| c.packages.is_empty()).count();
    // Leaving pre mode with nothing left on a pre-release still has to end
    // pre mode, or the next run plans the same empty exit again.
    let leave_pre = release_plan.leaves_pre;
    if (empty == 0 && !leave_pre) || opts.snapshot.is_some() {
        eprintln!("No pending changesets, nothing to release.");
        return Ok(());
    }
    if opts.dry_run {
        if leave_pre {
            eprintln!("Would leave pre mode; nothing to release.");
        }
        if empty > 0 {
            eprintln!("Would remove {empty} empty changeset(s); nothing to release.");
        }
        return Ok(());
    }
    if !opts.no_commit && !crate::git::is_working_tree_clean(repo_root)? {
        anyhow::bail!(ChangesetterError::DirtyWorkingTree);
    }
    let clean_up = || -> anyhow::Result<()> {
        remove_changesets(&changeset_dir, changesets)?;
        if leave_pre {
            crate::release::pre::remove_pre_state(&changeset_dir)?;
        }
        Ok(())
    };
    if opts.no_commit {
        clean_up()?;
    } else {
        restoring_on_error(repo_root, || {
            clean_up()?;
            commit_version_changes(repo_root, release_plan, config, &[])
        })?;
    }
    if leave_pre {
        eprintln!("Left pre mode; nothing to release.");
    }
    if empty > 0 {
        eprintln!("Removed {empty} empty changeset(s); nothing to release.");
    }
    Ok(())
}

/// Runs `write` on a clean tree and puts the tree back if it fails. The
/// changesets are deleted before the commit, so a failed commit (no
/// identity, commit.gpgSign without a key, a failing pre-commit hook) that
/// kept the deletions would make a rerun find nothing to release. Only
/// files that weren't there before are removed: a tree that `status` calls
/// clean can still hold untracked files under status.showUntrackedFiles=no.
fn restoring_on_error<T>(
    repo_root: &Path,
    write: impl FnOnce() -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    let before = untracked_files(repo_root)?;
    write().map_err(|e| {
        let restored = restore_tree(repo_root, &before);
        let what = match restored {
            Ok(()) => "Nothing was released: the working tree is back as it was, so a rerun releases the same changesets.".to_string(),
            Err(r) => format!("Nothing was released, but putting the working tree back failed ({r:#}); run `git reset --hard HEAD` before a rerun."),
        };
        anyhow::anyhow!("{}\n{what}", format!("{e:#}").trim_end())
    })
}

fn untracked_files(repo_root: &Path) -> anyhow::Result<std::collections::BTreeSet<String>> {
    let out = crate::git::run_git(
        repo_root,
        &["ls-files", "-z", "--others", "--exclude-standard"],
    )?
    .ok_or_else(|| anyhow::anyhow!("git ls-files failed"))?;
    Ok(out
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect())
}

fn restore_tree(
    repo_root: &Path,
    before: &std::collections::BTreeSet<String>,
) -> anyhow::Result<()> {
    crate::git::run_git(repo_root, &["reset", "-q", "--hard", "HEAD"])?
        .ok_or_else(|| anyhow::anyhow!("git reset --hard failed"))?;
    for path in untracked_files(repo_root)?.difference(before) {
        std::fs::remove_file(repo_root.join(path))?;
    }
    Ok(())
}

/// Renders each release's changelog text from `[changelog] template` or
/// `template_file`, when one is set, before anything is written: a broken
/// template stops the run with every file as it was.
fn apply_changelog_template(
    repo_root: &Path,
    config: &Config,
    release_plan: &mut ReleasePlan,
    date: &str,
    is_monorepo: bool,
) -> anyhow::Result<()> {
    let Some(template) = config.changelog.template() else {
        return Ok(());
    };
    if release_plan.releases.is_empty() {
        return Ok(());
    }
    let (name, source) = match template {
        ChangelogTemplate::Inline(text) => ("changelog template".to_string(), text.to_string()),
        ChangelogTemplate::File(file) => {
            let source = std::fs::read_to_string(repo_root.join(file))
                .with_context(|| format!("[changelog] template_file {file}"))?;
            if source.trim().is_empty() {
                anyhow::bail!("[changelog] template_file {file} is empty");
            }
            (file.to_string(), source)
        }
    };
    let mut tags = BTreeMap::new();
    for release in &release_plan.releases {
        let tag = release_tag(repo_root, config, is_monorepo, release);
        let previous = match &tag {
            Some(_) => {
                let previous = config.tag.format_tag(
                    &release.name,
                    &crate::cli::status::repo_relative(repo_root, &release.path),
                    release.package_type.as_ref(),
                    &release.previous_version.to_string(),
                    is_monorepo,
                );
                let distinct = tag.as_deref() != Some(previous.as_str());
                (distinct && crate::git::tag_exists(repo_root, &previous)?).then_some(previous)
            }
            None => None,
        };
        tags.insert(release.name.clone(), Tags { tag, previous });
    }
    template::apply(
        release_plan,
        &Inputs {
            config,
            repo_root,
            source: &source,
            name: &name,
            date,
            nested: is_monorepo && !config.changelog.per_package,
            tags: &tags,
        },
    )
}

/// The tag `release` creates for a planned release, or `None` when
/// `[tag] skip` covers the package.
pub fn release_tag(
    repo_root: &Path,
    config: &Config,
    is_monorepo: bool,
    release: &plan::PlannedRelease,
) -> Option<String> {
    config.tag.tag_for(
        &release.name,
        &crate::cli::status::repo_relative(repo_root, &release.path),
        release.package_type.as_ref(),
        &release.version.to_string(),
        is_monorepo,
    )
}

fn check_planned_tags(
    repo_root: &Path,
    release_plan: &ReleasePlan,
    config: &Config,
    is_monorepo: bool,
) -> anyhow::Result<()> {
    let mut by_tag: std::collections::BTreeMap<String, Vec<&str>> =
        std::collections::BTreeMap::new();
    for release in &release_plan.releases {
        if let Some(tag) = release_tag(repo_root, config, is_monorepo, release) {
            by_tag.entry(tag).or_default().push(&release.name);
        }
    }
    let shared: Vec<String> = by_tag
        .iter()
        .filter(|(_, names)| names.len() > 1)
        .map(|(tag, names)| format!("{tag} ({})", names.join(", ")))
        .collect();
    if !shared.is_empty() {
        anyhow::bail!(
            "More than one release maps to the same tag: {}. Nothing was changed. Put {{name}} in [tag] format, or [tag] skip all but one.",
            shared.join("; ")
        );
    }
    let invalid: Vec<&str> = by_tag
        .keys()
        .filter(|tag| {
            // `git tag` refuses these on top of the ref format rules.
            if tag.starts_with('-') || *tag == "HEAD" {
                return true;
            }
            let ok = crate::git::run_git(
                repo_root,
                &["check-ref-format", &format!("refs/tags/{tag}")],
            );
            !matches!(ok, Ok(Some(_)))
        })
        .map(String::as_str)
        .collect();
    if !invalid.is_empty() {
        anyhow::bail!(
            "Not a valid git tag name: {}. Nothing was changed. Change [tag] format, or the package name if it has spaces or other characters git rejects.",
            invalid.join(", ")
        );
    }
    // Tags are stored as paths, so `ui/v1.0.1` can't sit next to a tag `ui`,
    // or `ui` next to `ui/v1.0.1`.
    let mut existing = Vec::new();
    for tag in by_tag.keys() {
        if crate::git::tag_exists(repo_root, tag)? {
            existing.push(tag.clone());
            continue;
        }
        let mut prefixes = tag.match_indices('/').map(|(i, _)| &tag[..i]);
        if let Some(prefix) =
            prefixes.find(|p| matches!(crate::git::tag_exists(repo_root, p), Ok(true)))
        {
            existing.push(format!("{prefix} (blocks {tag})"));
            continue;
        }
        let below = crate::git::run_git(
            repo_root,
            &[
                "for-each-ref",
                "--count=1",
                "--format=%(refname:strip=2)",
                &format!("refs/tags/{tag}/"),
            ],
        )?
        .unwrap_or_default();
        if !below.trim().is_empty() {
            existing.push(format!("{} (blocks {tag})", below.trim()));
            continue;
        }
        if let Some(other) = by_tag.keys().find(|o| o.starts_with(&format!("{tag}/"))) {
            anyhow::bail!(
                "Tags {tag} and {other} can't both exist, since git stores tags as paths. Nothing was changed. Change [tag] format."
            );
        }
    }
    if !existing.is_empty() {
        anyhow::bail!(
            "Tag already exists: {}. Nothing was changed. If that version was already released, add a changeset that bumps past it; if the tag is wrong, or a run whose push failed left it here and the remote doesn't have it, delete the local tag (`git tag -d`).",
            existing.join(", ")
        );
    }
    Ok(())
}

/// The pending changesets, with where each came from in git when the JSON
/// output, `[changelog] links` or a changelog template will use it.
fn read_changesets(
    repo_root: &Path,
    config: &Config,
    opts: &ExecuteOptions,
) -> anyhow::Result<Vec<crate::changeset::types::Changeset>> {
    let mut changesets = reader::read_changesets(&config.changeset_dir(repo_root))?;
    let template = config.changelog.template().is_some() && opts.snapshot.is_none();
    if opts.origins || config.changelog.links || template {
        crate::release::origin::annotate(
            repo_root,
            config.changeset_dir_relative(),
            &mut changesets,
        )?;
        if let Some(forge) = opts.pr_lookup {
            fill_prs_from_forge(forge, &mut changesets);
            fill_work_items_from_forge(forge, &mut changesets);
        }
    }
    Ok(changesets)
}

/// Fills in the pull request for changesets whose commit message named
/// none. A failed lookup only warns: the release is right without the
/// numbers, and a forge hiccup shouldn't hold it up.
fn fill_prs_from_forge(
    forge: &dyn crate::forge::Forge,
    changesets: &mut [crate::changeset::types::Changeset],
) {
    let mut commits: Vec<String> = changesets
        .iter()
        .filter_map(|c| c.origin.as_ref())
        .filter(|o| o.pr.is_none())
        .map(|o| o.commit.to_lowercase())
        .collect();
    commits.sort();
    commits.dedup();
    if commits.is_empty() {
        return;
    }
    let prs = match forge.prs_merged_as(&commits) {
        Ok(prs) => prs,
        Err(e) => {
            eprintln!(
                "warning: couldn't look up the pull requests of {} commit(s), so they're listed without one: {e:#}",
                commits.len()
            );
            return;
        }
    };
    for origin in changesets.iter_mut().filter_map(|c| c.origin.as_mut()) {
        if origin.pr.is_none() {
            origin.pr = prs.get(&origin.commit.to_lowercase()).copied();
        }
    }
}

/// Adds the work items each changeset's pull request is linked to or names.
/// A failed lookup only warns, keeping those the commit messages name.
fn fill_work_items_from_forge(
    forge: &dyn crate::forge::Forge,
    changesets: &mut [crate::changeset::types::Changeset],
) {
    let mut prs: Vec<u64> = changesets
        .iter()
        .filter_map(|c| c.origin.as_ref()?.pr)
        .collect();
    prs.sort_unstable();
    prs.dedup();
    if prs.is_empty() {
        return;
    }
    let found = match forge.work_items_of(&prs) {
        Ok(Some(found)) => found,
        Ok(None) => return,
        Err(e) => {
            eprintln!(
                "warning: couldn't look up the work items of {} pull request(s), so only those named in commit messages are listed: {e:#}",
                prs.len()
            );
            return;
        }
    };
    let missing: Vec<String> = prs
        .iter()
        .filter(|n| !found.contains_key(n))
        .map(u64::to_string)
        .collect();
    if !missing.is_empty() {
        eprintln!(
            "warning: the forge has no pull request {}, so its work items come only from commit messages",
            missing.join(", ")
        );
    }
    for origin in changesets.iter_mut().filter_map(|c| c.origin.as_mut()) {
        if let Some(ids) = origin.pr.and_then(|n| found.get(&n)) {
            origin.work_items.extend(ids);
        }
    }
}

fn run_post_bump_hooks(repo_root: &Path, config: &Config) -> anyhow::Result<()> {
    for hook in &config.hooks.post_bump {
        eprintln!("Running post-bump hook: {hook}");
        // Hook output goes to stderr: stdout is reserved for `--output json`,
        // and an `npm install` printing there would break the caller's parse
        // after tags and releases were already pushed. The CI tokens are in
        // the environment for `version-pr`'s API calls; repo-defined hooks
        // don't need them.
        let status = std::process::Command::new("sh")
            .args(["-c", hook])
            .current_dir(repo_root)
            .stdout(std::process::Stdio::from(std::io::stderr()))
            .env_remove("SYSTEM_ACCESSTOKEN")
            .env_remove("GITHUB_TOKEN")
            .env_remove("GH_TOKEN")
            .status()?;
        if !status.success() {
            anyhow::bail!("post-bump hook failed: {hook}");
        }
    }
    Ok(())
}

fn write_changelogs(
    repo_root: &Path,
    plan: &ReleasePlan,
    packages: &[crate::package::types::Package],
    config: &Config,
    date: &str,
    is_monorepo: bool,
) -> anyhow::Result<generator::ChangelogWrites> {
    if config.changelog.per_package && is_monorepo {
        generator::write_per_package_changelogs(plan, packages, &config.changelog, date)
    } else {
        generator::write_root_changelog(repo_root, plan, &config.changelog, date, is_monorepo)
    }
}

fn remove_changesets(
    changeset_dir: &Path,
    changesets: &[crate::changeset::types::Changeset],
) -> anyhow::Result<()> {
    for name in changesets.iter().filter_map(|cs| cs.filename.as_ref()) {
        let path = changeset_dir.join(format!("{name}.md"));
        if path.exists() {
            std::fs::remove_file(&path)?;
        }
    }
    Ok(())
}

/// Counts this release in pre mode, or leaves pre mode after an exit release.
fn update_pre_state(
    changeset_dir: &Path,
    state: &crate::release::pre::PreState,
    plan: &ReleasePlan,
) -> anyhow::Result<()> {
    match state.mode.as_str() {
        "pre" => {
            let mut updated = state.clone();
            for release in &plan.releases {
                *updated
                    .packages_released
                    .entry(release.name.clone())
                    .or_insert(0) += 1;
            }
            crate::release::pre::write_pre_state(changeset_dir, &updated)
        }
        "exit" => crate::release::pre::remove_pre_state(changeset_dir),
        _ => Ok(()),
    }
}

fn apply_version_bump(
    _repo_root: &Path,
    pkg_name: &str,
    new_version: &Version,
    packages: &[crate::package::types::Package],
) -> anyhow::Result<()> {
    let pkg = packages
        .iter()
        .find(|p| p.name == pkg_name)
        .ok_or_else(|| anyhow::anyhow!("package not found: {pkg_name}"))?;

    let adapter = super::deps::adapter_for(&pkg.package_type);
    adapter.write_version(&pkg.path, new_version)?;
    Ok(())
}

fn apply_snapshot(
    repo_root: &Path,
    plan: &ReleasePlan,
    tag: &str,
    packages: &[crate::package::types::Package],
) -> anyhow::Result<()> {
    let timestamp = chrono_lite_timestamp();

    let snapshot_version = Version {
        major: 0,
        minor: 0,
        patch: 0,
        pre: Some(format!("{tag}-{timestamp}")),
    };
    for release in plan.with_version_file() {
        plan::check_version_file(repo_root, release, &snapshot_version)?;
    }

    for release in &plan.releases {
        apply_version_bump(repo_root, &release.name, &snapshot_version, packages)?;
        if release.name.is_empty() {
            eprintln!("{snapshot_version}");
        } else {
            eprintln!("{} -> {snapshot_version}", release.name);
        }
    }

    Ok(())
}

const LOCKFILE_NAMES: [&str; 6] = [
    "Cargo.lock",
    "package-lock.json",
    "pnpm-lock.yaml",
    "yarn.lock",
    "bun.lockb",
    "bun.lock",
];

fn modified_workspace_lockfiles(
    repo_root: &Path,
    plan: &ReleasePlan,
) -> anyhow::Result<Vec<String>> {
    let released = plan.releases.iter().map(|r| r.path.as_path());
    let range_updated = plan
        .range_updates
        .iter()
        .filter_map(|u| u.dependency.manifest.parent());
    let candidates: BTreeSet<String> = released
        .chain(range_updated)
        .filter_map(|dir| dir.strip_prefix(repo_root).ok())
        .flat_map(Path::ancestors)
        .flat_map(|dir| LOCKFILE_NAMES.iter().map(move |name| dir.join(name)))
        .filter(|rel| repo_root.join(rel).exists())
        .map(|rel| rel.to_string_lossy().into_owned())
        .collect();
    crate::git::modified_tracked_files(repo_root, &candidates)
}

fn commit_version_changes(
    repo_root: &Path,
    plan: &ReleasePlan,
    config: &Config,
    changelogs: &[std::path::PathBuf],
) -> anyhow::Result<()> {
    let mut paths_to_stage: Vec<String> = Vec::new();

    paths_to_stage.push(format!("{}/", config.changeset_dir_relative()));

    let manifest_names = [
        "Cargo.toml",
        "package.json",
        "pyproject.toml",
        "Chart.yaml",
        "project.godot",
    ];
    for release in &plan.releases {
        let rel_path = release
            .path
            .strip_prefix(repo_root)
            .unwrap_or(&release.path);
        for name in &manifest_names {
            let full = repo_root.join(rel_path).join(name);
            if full.exists() {
                paths_to_stage.push(rel_path.join(name).to_string_lossy().to_string());
            }
        }

        for name in &LOCKFILE_NAMES {
            let full = repo_root.join(rel_path).join(name);
            if full.exists() {
                paths_to_stage.push(rel_path.join(name).to_string_lossy().to_string());
            }
        }

        if release
            .package_type
            .as_ref()
            .is_some_and(PackageType::keeps_version_in_version_file)
        {
            let version_file = rel_path.join(crate::package::version_file::MANIFEST);
            paths_to_stage.push(version_file.to_string_lossy().to_string());
        }

        // .csproj files have variable names
        if let Ok(entries) = std::fs::read_dir(repo_root.join(rel_path)) {
            for entry in entries.flatten() {
                if entry.path().extension().is_some_and(|ext| ext == "csproj") {
                    let csproj_rel = rel_path.join(entry.file_name());
                    paths_to_stage.push(csproj_rel.to_string_lossy().to_string());
                }
            }
        }
    }

    paths_to_stage.extend(modified_workspace_lockfiles(repo_root, plan)?);

    for update in &plan.range_updates {
        let manifest = &update.dependency.manifest;
        let rel = manifest.strip_prefix(repo_root).unwrap_or(manifest);
        paths_to_stage.push(rel.to_string_lossy().to_string());
    }

    // Only the changelogs that were written: a none-only run touches
    // changelogs of packages that aren't released, and `omit` may write none.
    for path in changelogs {
        let rel = path.strip_prefix(repo_root).unwrap_or(path);
        paths_to_stage.push(rel.to_string_lossy().to_string());
    }

    let path_refs: Vec<&str> = paths_to_stage.iter().map(|s| s.as_str()).collect();
    crate::git::git_add(repo_root, &path_refs)?;
    plan::check_versions_staged(repo_root, plan)?;

    let versions: Vec<String> = plan
        .releases
        .iter()
        // A Cargo workspace root versioned through [workspace.package] has no
        // name, and "@0.1.0" reads like a typo in the release commit.
        .map(|r| {
            if r.name.is_empty() {
                r.version.to_string()
            } else {
                format!("{}@{}", r.name, r.version)
            }
        })
        .collect();
    let versions_str = versions.join(", ");

    // A run with only none-bump changesets releases nothing, and the
    // "{versions}" template would leave "chore: release " with nothing after it.
    let message = if plan.releases.is_empty() && plan.none_entries.is_empty() && plan.leaves_pre {
        "chore: leave pre mode".to_string()
    } else if plan.releases.is_empty() && plan.none_entries.is_empty() {
        "chore: remove empty changesets".to_string()
    } else if plan.releases.is_empty() && changelogs.is_empty() {
        "chore: remove none-bump changesets".to_string()
    } else if plan.releases.is_empty() {
        "chore: add unreleased changelog notes".to_string()
    } else {
        config
            .release
            .commit_message
            .replace("{versions}", &versions_str)
    };

    crate::git::git_commit(repo_root, &message)?;
    Ok(())
}

fn print_dry_run(plan: &ReleasePlan, date: &str) {
    eprintln!("Dry run - the following changes would be made:\n");

    for release in &plan.releases {
        eprintln!(
            "  {} {} -> {} ({})",
            release.name, release.previous_version, release.version, release.bump
        );
    }

    for entry in &plan.none_entries {
        eprintln!("  {} (no version change)", entry.title);
    }

    eprintln!("\nChangelog date: {date}");
}

fn today() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    date_from_epoch_secs(secs)
}

fn date_from_epoch_secs(secs: u64) -> String {
    let days = secs / 86400;
    let mut y = 1970i64;
    let mut remaining = days as i64;

    loop {
        let days_in_year = if is_leap(y) { 366 } else { 365 };
        if remaining < days_in_year {
            break;
        }
        remaining -= days_in_year;
        y += 1;
    }

    let months = if is_leap(y) {
        [31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31]
    } else {
        [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31]
    };

    let mut m = 0;
    for days_in_month in months {
        if remaining < days_in_month {
            break;
        }
        remaining -= days_in_month;
        m += 1;
    }

    format!("{y}-{:02}-{:02}", m + 1, remaining + 1)
}

fn chrono_lite_timestamp() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let date = date_from_epoch_secs(now);
    let time_secs = now % 86400;
    let h = time_secs / 3600;
    let m = (time_secs % 3600) / 60;
    let s = time_secs % 60;
    format!("{}T{:02}{:02}{:02}", date.replace('-', ""), h, m, s)
}

fn is_leap(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package::adapter::Adapter;
    use crate::package::cargo::CargoAdapter;
    use std::process::Command;

    fn setup_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        Command::new("git")
            .args(["init", "-q", "-b", "main"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        Command::new("git")
            .args(["config", "user.email", "test@test.com"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        Command::new("git")
            .args(["config", "user.name", "Test"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        Command::new("git")
            .args(["config", "commit.gpgsign", "false"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"testpkg\"\nversion = \"1.0.0\"\nedition = \"2024\"\n",
        )
        .unwrap();
        Command::new("git")
            .args(["add", "."])
            .current_dir(dir.path())
            .output()
            .unwrap();
        Command::new("git")
            .args(["commit", "-q", "-m", "init"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        dir
    }

    fn add_changeset(dir: &Path, name: &str, content: &str) {
        let changeset_dir = dir.join(".changeset");
        std::fs::create_dir_all(&changeset_dir).unwrap();
        std::fs::write(changeset_dir.join(format!("{name}.md")), content).unwrap();
    }

    #[test]
    fn version_no_changesets() {
        let dir = setup_repo();
        let opts = ExecuteOptions {
            dry_run: false,
            no_commit: true,
            snapshot: None,
            origins: false,
            check_tags: false,
            pr_lookup: None,
        };
        let result = execute_version(dir.path(), &opts).unwrap();
        assert!(result.plan.releases.is_empty());
    }

    #[test]
    fn version_dry_run() {
        let dir = setup_repo();
        add_changeset(
            dir.path(),
            "test",
            "---\ntestpkg: minor\n---\n\n#### Feature\n",
        );

        let opts = ExecuteOptions {
            dry_run: true,
            no_commit: false,
            snapshot: None,
            origins: false,
            check_tags: false,
            pr_lookup: None,
        };
        let result = execute_version(dir.path(), &opts).unwrap();
        assert_eq!(result.plan.releases.len(), 1);

        // Verify no files changed
        let v = CargoAdapter.read_version(dir.path()).unwrap();
        assert_eq!(v, Version::new(1, 0, 0));
    }

    #[test]
    fn version_bumps_and_writes_changelog() {
        let dir = setup_repo();
        add_changeset(
            dir.path(),
            "test",
            "---\ntestpkg: patch\n---\n\n#### Bug fix\n",
        );

        let opts = ExecuteOptions {
            dry_run: false,
            no_commit: true,
            snapshot: None,
            origins: false,
            check_tags: false,
            pr_lookup: None,
        };
        let result = execute_version(dir.path(), &opts).unwrap();
        assert_eq!(result.plan.releases.len(), 1);
        assert_eq!(result.plan.releases[0].version, Version::new(1, 0, 1));

        // Verify version bumped in manifest
        let v = CargoAdapter.read_version(dir.path()).unwrap();
        assert_eq!(v, Version::new(1, 0, 1));

        // Verify changelog created
        let changelog = std::fs::read_to_string(dir.path().join("CHANGELOG.md")).unwrap();
        assert!(changelog.contains("## 1.0.1"));
        assert!(changelog.contains("Bug fix"));

        // Verify changeset removed
        assert!(!dir.path().join(".changeset/test.md").exists());
    }

    #[test]
    fn version_commits_changes() {
        let dir = setup_repo();
        add_changeset(
            dir.path(),
            "test",
            "---\ntestpkg: minor\n---\n\n#### Feature\n",
        );

        // Stage the changeset first so working tree is clean for the version command
        Command::new("git")
            .args(["add", "."])
            .current_dir(dir.path())
            .output()
            .unwrap();
        Command::new("git")
            .args(["commit", "-q", "-m", "add changeset"])
            .current_dir(dir.path())
            .output()
            .unwrap();

        let opts = ExecuteOptions {
            dry_run: false,
            no_commit: false,
            snapshot: None,
            origins: false,
            check_tags: false,
            pr_lookup: None,
        };
        execute_version(dir.path(), &opts).unwrap();

        // Verify commit was made
        let output = Command::new("git")
            .args(["log", "--oneline", "-1"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        let msg = String::from_utf8_lossy(&output.stdout);
        assert!(msg.contains("release"));
    }

    #[test]
    fn version_snapshot() {
        let dir = setup_repo();
        add_changeset(
            dir.path(),
            "test",
            "---\ntestpkg: minor\n---\n\n#### Feature\n",
        );

        let opts = ExecuteOptions {
            dry_run: false,
            no_commit: true,
            snapshot: Some("canary".to_string()),
            origins: false,
            check_tags: false,
            pr_lookup: None,
        };
        execute_version(dir.path(), &opts).unwrap();

        let v = CargoAdapter.read_version(dir.path()).unwrap();
        assert_eq!(v.major, 0);
        assert_eq!(v.minor, 0);
        assert_eq!(v.patch, 0);
        assert!(v.pre.as_ref().unwrap().starts_with("canary-"));

        // Changeset should NOT be consumed
        assert!(dir.path().join(".changeset/test.md").exists());
    }

    fn write_opts() -> ExecuteOptions<'static> {
        ExecuteOptions {
            dry_run: false,
            no_commit: true,
            snapshot: None,
            origins: false,
            check_tags: false,
            pr_lookup: None,
        }
    }

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn config(dir: &Path, toml: &str) {
        std::fs::write(dir.join("changesetter.toml"), toml).unwrap();
    }

    const TEMPLATE: &str = "\
{% for e in entries %}
- {{ e.summary | upper_first }} ({{ release.previous_tag or 'first' }} → {{ release.tag }})
{% endfor %}";

    #[test]
    fn a_changelog_template_writes_the_version_section() {
        let dir = setup_repo();
        config(
            dir.path(),
            "[changelog]\ntemplate_file = \".changeset/changelog.md.j2\"\n",
        );
        add_changeset(dir.path(), "a", "---\ntestpkg: minor\n---\n\nadd a thing\n");
        add_changeset(
            dir.path(),
            "b",
            "---\ntestpkg: none\n---\n\n#### CI tweak\n",
        );
        std::fs::write(
            dir.path().join(".changeset/changelog.md.j2"),
            TEMPLATE.replace('\n', "\r\n"),
        )
        .unwrap();
        git(dir.path(), &["add", "."]);
        git(dir.path(), &["commit", "-q", "-m", "changesets"]);
        git(
            dir.path(),
            &["-c", "tag.gpgsign=false", "tag", "-m", "v1.0.0", "v1.0.0"],
        );

        let result = execute_version(dir.path(), &write_opts()).unwrap();

        let changelog = std::fs::read_to_string(dir.path().join("CHANGELOG.md")).unwrap();
        let notes = crate::changelog::generator::version_notes(&changelog, "1.1.0").unwrap();
        assert_eq!(
            notes,
            "- Add a thing (v1.0.0 → v1.1.0)\n\n### Internal\n\n#### CI tweak"
        );
        assert_eq!(result.plan.releases[0].changelog, notes);
    }

    #[test]
    fn previous_tag_is_none_before_the_first_tag() {
        let dir = setup_repo();
        config(
            dir.path(),
            &format!("[changelog]\ntemplate = '''{TEMPLATE}'''\n"),
        );
        add_changeset(dir.path(), "a", "---\ntestpkg: patch\n---\n\nfix it\n");
        let result = execute_version(dir.path(), &write_opts()).unwrap();
        assert_eq!(
            result.plan.releases[0].changelog,
            "- Fix it (first → v1.0.1)"
        );
    }

    #[test]
    fn a_broken_changelog_template_changes_nothing() {
        for (template, message) in [
            ("{% for %}", "changelog template:1"),
            ("{{ entries[0].sumary }}", "undefined"),
            ("## 2.0.0", "would end the version's section"),
        ] {
            for dry_run in [false, true] {
                let dir = setup_repo();
                config(
                    dir.path(),
                    &format!("[changelog]\ntemplate = '''{template}'''\n"),
                );
                add_changeset(dir.path(), "a", "---\ntestpkg: patch\n---\n\nfix it\n");
                let opts = ExecuteOptions {
                    dry_run,
                    ..write_opts()
                };
                let err = execute_version(dir.path(), &opts).err().unwrap();
                assert!(format!("{err:#}").contains(message), "{template}: {err:#}");
                assert_eq!(
                    CargoAdapter.read_version(dir.path()).unwrap(),
                    Version::new(1, 0, 0)
                );
                assert!(!dir.path().join("CHANGELOG.md").exists());
                assert!(dir.path().join(".changeset/a.md").exists());
            }
        }
    }

    #[test]
    fn a_snapshot_never_reads_the_changelog_template() {
        let dir = setup_repo();
        config(dir.path(), "[changelog]\ntemplate_file = \"nope.j2\"\n");
        add_changeset(dir.path(), "a", "---\ntestpkg: patch\n---\n\nfix it\n");
        let opts = ExecuteOptions {
            snapshot: Some("canary".to_string()),
            ..write_opts()
        };
        execute_version(dir.path(), &opts).unwrap();
    }

    #[test]
    fn previous_tag_is_none_when_the_tag_has_no_version() {
        let dir = setup_repo();
        config(
            dir.path(),
            &format!("[tag]\nformat = \"latest\"\n[changelog]\ntemplate = '''{TEMPLATE}'''\n"),
        );
        add_changeset(dir.path(), "a", "---\ntestpkg: patch\n---\n\nfix it\n");
        git(dir.path(), &["add", "."]);
        git(dir.path(), &["commit", "-q", "-m", "changesets"]);
        git(
            dir.path(),
            &["-c", "tag.gpgsign=false", "tag", "-m", "latest", "latest"],
        );
        let result = execute_version(dir.path(), &write_opts()).unwrap();
        assert_eq!(
            result.plan.releases[0].changelog,
            "- Fix it (first → latest)"
        );
    }

    #[test]
    fn a_missing_template_file_is_named() {
        let dir = setup_repo();
        config(dir.path(), "[changelog]\ntemplate_file = \"nope.j2\"\n");
        add_changeset(dir.path(), "a", "---\ntestpkg: patch\n---\n\nfix it\n");
        let err = execute_version(dir.path(), &write_opts()).err().unwrap();
        assert!(
            format!("{err:#}").contains("template_file nope.j2"),
            "{err:#}"
        );
    }

    #[test]
    fn today_returns_valid_date() {
        let d = today();
        assert!(d.len() == 10);
        assert!(d.starts_with("20"));
    }
}
