use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use clap::Args;

use crate::cli::status::repo_relative;
use crate::config::Config;
use crate::package::detector;

#[derive(Args)]
pub struct TagArgs {
    /// Only tag packages whose version differs from this commit, such as the
    /// first parent of a version PR merge. A tag for such a version that
    /// already points at another commit is then a version collision.
    #[arg(long)]
    pub since: Option<String>,

    /// Check tags on the remote instead of locally, and push new tags to it
    /// in one atomic push
    #[arg(long)]
    pub push: bool,

    /// Remote that --push checks and pushes to
    #[arg(long, default_value = "origin")]
    pub remote: String,

    /// Show which tags would be created without creating them
    #[arg(long)]
    pub dry_run: bool,

    /// Output format (json for CI consumption)
    #[arg(long)]
    pub output: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagResult {
    pub name: String,
    pub version: String,
    pub tag: String,
    /// False when the tag already pointed at HEAD.
    pub created: bool,
    /// The version's section from the package's changelog, when it has one.
    pub notes: Option<String>,
}

pub fn run(args: &TagArgs) -> anyhow::Result<()> {
    let repo_root = crate::git::find_repo_root()?;
    let results = run_in(&repo_root, args)?;
    if args.output.as_deref() == Some("json") {
        println!("{}", serde_json::to_string_pretty(&to_json(&results))?);
    }
    Ok(())
}

pub fn to_json(results: &[TagResult]) -> serde_json::Value {
    let tags: Vec<_> = results
        .iter()
        .map(|r| {
            serde_json::json!({
                "name": r.name,
                "version": r.version,
                "tag": r.tag,
                "created": r.created,
                "changelog": r.notes.clone().unwrap_or_default(),
            })
        })
        .collect();
    serde_json::json!({ "tags": tags })
}

pub(super) struct Candidate {
    name: String,
    version: String,
    tag: String,
    changelog: PathBuf,
    /// The changelog is shared by every package, with a `### <name>`
    /// subsection per package under each version.
    shared_changelog: bool,
}

/// Creates the tags missing for the current package versions at HEAD and
/// returns them along with the ones that already pointed at HEAD.
pub fn run_in(repo_root: &Path, args: &TagArgs) -> anyhow::Result<Vec<TagResult>> {
    let config = Config::load(repo_root)?;
    let packages = detector::detect_packages(repo_root, &config)?;
    let is_monorepo = packages.len() > 1;
    let head = resolve_commit(repo_root, "HEAD")?;

    let previous = match &args.since {
        Some(rev) => Some(versions_at(repo_root, rev)?),
        None => None,
    };

    let candidates = candidates(
        repo_root,
        &config,
        &packages,
        previous.as_ref(),
        is_monorepo,
    );
    ensure_unique_tags(&candidates)?;

    let tag_names: Vec<&str> = candidates.iter().map(|c| c.tag.as_str()).collect();
    let existing = if args.push {
        remote_tag_commits(repo_root, &args.remote, &tag_names)?
    } else {
        local_tag_commits(repo_root, &tag_names)?
    };
    let location = if args.push {
        args.remote.as_str()
    } else {
        "this repository"
    };
    let results = classify(candidates, &existing, &head, previous.is_some(), location)?;

    let created: Vec<&TagResult> = results.iter().filter(|r| r.created).collect();
    if args.dry_run {
        for r in &created {
            eprintln!("Would tag {}", r.tag);
        }
        return Ok(results);
    }

    for r in &created {
        let message = tag_message(&config, is_monorepo, r);
        // -f in push mode: a local tag left by an earlier run that never got
        // pushed isn't on the remote, so it's replaced rather than trusted.
        create_tag(repo_root, &r.tag, &head, message.as_deref(), args.push)?;
        eprintln!("Tagged {}", r.tag);
    }

    if args.push && !created.is_empty() {
        let refs: Vec<String> = created
            .iter()
            .map(|r| format!("refs/tags/{}", r.tag))
            .collect();
        push_tags(repo_root, &args.remote, &refs)?;
        eprintln!("Pushed {} tag(s) to {}", created.len(), args.remote);
    }

    Ok(results)
}

pub(super) fn candidates(
    repo_root: &Path,
    config: &Config,
    packages: &[crate::package::Package],
    previous: Option<&BTreeMap<String, String>>,
    is_monorepo: bool,
) -> Vec<Candidate> {
    packages
        .iter()
        .filter_map(|p| {
            let version = p.version.to_string();
            if let Some(prev) = previous
                && prev.get(&p.name) == Some(&version)
            {
                return None;
            }
            if p.package_type == crate::package::PackageType::Go
                && !p
                    .path
                    .join(crate::package::version_file::MANIFEST)
                    .is_file()
            {
                return None;
            }
            let path = repo_relative(repo_root, &p.path);
            let tag =
                config
                    .tag
                    .tag_for(&p.name, &path, Some(&p.package_type), &version, is_monorepo)?;
            // Where `version` wrote this package's section, as `status` reports it.
            let changelog = if is_monorepo && config.changelog.per_package {
                p.path.join(&config.changelog.file)
            } else {
                repo_root.join(&config.changelog.file)
            };
            Some(Candidate {
                name: p.name.clone(),
                version,
                tag,
                changelog,
                shared_changelog: is_monorepo && !config.changelog.per_package,
            })
        })
        .collect()
}

// Two packages formatting to one tag (`format = "v{version}"` on
// packages released in lockstep) would tag one and then fail, or
// overwrite one with the other, so neither is tagged.
fn ensure_unique_tags(candidates: &[Candidate]) -> anyhow::Result<()> {
    let mut by_tag: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for c in candidates {
        by_tag.entry(&c.tag).or_default().push(&c.name);
    }
    let clashes: Vec<String> = by_tag
        .iter()
        .filter(|(_, names)| names.len() > 1)
        .map(|(tag, names)| format!("{tag} ({})", names.join(", ")))
        .collect();
    if !clashes.is_empty() {
        anyhow::bail!(
            "More than one package maps to the same tag: {}. Put {{name}} in [tag] format, or [tag] skip all but one.",
            clashes.join("; ")
        );
    }
    Ok(())
}

fn classify(
    candidates: Vec<Candidate>,
    existing: &BTreeMap<String, String>,
    head: &str,
    since: bool,
    location: &str,
) -> anyhow::Result<Vec<TagResult>> {
    let mut results = Vec::new();
    let mut collisions = Vec::new();
    for c in candidates {
        let created = match existing.get(&c.tag) {
            Some(commit) if commit == head => {
                eprintln!("{} already exists at {head}", c.tag);
                false
            }
            // Without --since every package is a candidate, and an older
            // release's tag sitting on an older commit is the normal case.
            Some(_) if !since => continue,
            Some(commit) => {
                collisions.push(format!(
                    "tag {} already exists on {location} at {commit}, not at {head}",
                    c.tag
                ));
                continue;
            }
            None => true,
        };
        results.push(TagResult {
            notes: notes_for(&c),
            name: c.name,
            version: c.version,
            tag: c.tag,
            created,
        });
    }

    // Another commit already shipped as this version. Tagging the rest would
    // release part of the merge, so nothing is tagged.
    if !collisions.is_empty() {
        anyhow::bail!(
            "Version collision: {}. Bump the version in a new version PR, or move the tag if it is wrong.",
            collisions.join("; ")
        );
    }
    Ok(results)
}

/// The version's changelog section, as `release` writes into its tags.
fn tag_message(config: &Config, is_monorepo: bool, r: &TagResult) -> Option<String> {
    if !config.release.tag_annotated {
        return None;
    }
    Some(r.notes.clone().unwrap_or_else(|| {
        if is_monorepo && !r.name.is_empty() {
            format!("Release {}@{}", r.name, r.version)
        } else {
            format!("Release {}", r.version)
        }
    }))
}

/// Tags missing for the versions that changed between `rev` and HEAD, as
/// `tag --since <rev>` would create them.
pub fn missing_since(repo_root: &Path, rev: &str) -> anyhow::Result<Vec<String>> {
    // Reading the versions at `rev` checks out a whole worktree, so only do
    // it when a manifest changed.
    // -z, because without it git quotes a path with non-ASCII in it, and
    // the quoted name no longer ends in the manifest's file name.
    let changed = crate::git::run_git(repo_root, &["diff", "--name-only", "-z", rev, "HEAD"])?
        .unwrap_or_default();
    let manifest_changed = changed.split('\0').any(|line| {
        Path::new(line)
            .file_name()
            .and_then(|f| f.to_str())
            .is_some_and(|name| {
                detector::is_manifest(name) || name == crate::package::version_file::MANIFEST
            })
    });
    if !manifest_changed {
        return Ok(Vec::new());
    }
    let config = Config::load(repo_root)?;
    let packages = detector::detect_packages(repo_root, &config)?;
    let is_monorepo = packages.len() > 1;
    let previous = versions_at(repo_root, rev)?;
    let mut missing = Vec::new();
    for p in &packages {
        let version = p.version.to_string();
        // A package new since `rev`, or renamed, wasn't bumped by a release.
        match previous.get(&p.name) {
            Some(prev) if *prev != version => {}
            _ => continue,
        }
        let path = repo_relative(repo_root, &p.path);
        let Some(tag) =
            config
                .tag
                .tag_for(&p.name, &path, Some(&p.package_type), &version, is_monorepo)
        else {
            continue;
        };
        if !crate::git::tag_exists(repo_root, &tag)? {
            missing.push(tag);
        }
    }
    Ok(missing)
}

fn notes_for(c: &Candidate) -> Option<String> {
    let text = std::fs::read_to_string(&c.changelog).ok()?;
    if !c.shared_changelog {
        return crate::changelog::generator::version_notes(&text, &c.version);
    }
    // Another package can reach the same version number later, so the
    // newest section with this version isn't necessarily this package's.
    crate::changelog::generator::version_sections(&text, &c.version)
        .iter()
        .find_map(|section| package_subsection(section, &c.name))
}

/// A package's `### <name>` part of a shared monorepo changelog's version
/// section, so its tag doesn't carry the other packages' notes.
fn package_subsection(section: &str, name: &str) -> Option<String> {
    let heading = format!("### {name}");
    let mut lines = section.lines().skip_while(|l| l.trim_end() != heading);
    lines.next()?;
    let body: Vec<&str> = lines.take_while(|l| !l.starts_with("### ")).collect();
    let body = body.join("\n").trim().to_string();
    (!body.is_empty()).then_some(body)
}

/// What git says, before sending anything, when the remote doesn't
/// advertise atomic pushes. Azure Repos is such a remote.
const NO_ATOMIC_PUSH: &str = "does not support --atomic push";

/// One atomic push where the remote supports it, so a rejected tag leaves
/// the remote as it was. Otherwise a plain push: a rerun checks the remote
/// and creates only the tags that didn't make it.
fn push_tags(repo_root: &Path, remote: &str, refs: &[String]) -> anyhow::Result<()> {
    let push = |atomic: bool| {
        let mut push_args = vec!["push"];
        if atomic {
            push_args.push("--atomic");
        }
        push_args.push(remote);
        push_args.extend(refs.iter().map(String::as_str));
        // The C locale keeps NO_ATOMIC_PUSH in English on a translated git.
        run_checked_with(repo_root, &push_args, &[("LC_ALL", "C")])
    };
    match push(true) {
        Err(e) if e.to_string().contains(NO_ATOMIC_PUSH) => {
            eprintln!("{remote} doesn't support atomic pushes; pushing the tags without it");
            push(false).map(drop)
        }
        other => other.map(drop),
    }
}

fn run_checked(repo_root: &Path, args: &[&str]) -> anyhow::Result<String> {
    run_checked_with(repo_root, args, &[])
}

fn run_checked_with(
    repo_root: &Path,
    args: &[&str],
    envs: &[(&str, &str)],
) -> anyhow::Result<String> {
    let output = std::process::Command::new("git")
        .args(args)
        .envs(envs.iter().copied())
        .current_dir(repo_root)
        .output()
        .map_err(|_| crate::errors::ChangesetterError::GitNotFound)?;
    checked_output(args, &output)
}

/// Runs git with `input` on stdin.
fn run_checked_input(repo_root: &Path, args: &[&str], input: &str) -> anyhow::Result<String> {
    let output = crate::git::output_with_input(repo_root, args, input)?;
    checked_output(args, &output)
}

fn checked_output(args: &[&str], output: &std::process::Output) -> anyhow::Result<String> {
    if !output.status.success() {
        // The subcommand, not a leading `-c key=value`.
        let mut rest = args.iter().copied();
        let sub = loop {
            match rest.next() {
                Some("-c") => {
                    rest.next();
                }
                other => break other.unwrap_or_default(),
            }
        };
        anyhow::bail!(
            "git {sub} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub(crate) fn resolve_commit(repo_root: &Path, rev: &str) -> anyhow::Result<String> {
    let spec = format!("{rev}^{{commit}}");
    match crate::git::run_git(repo_root, &["rev-parse", "--verify", "-q", &spec])? {
        Some(sha) => Ok(sha.trim().to_lowercase()),
        None => anyhow::bail!("{rev} isn't a commit in this repository; fetch it first"),
    }
}

fn create_tag(
    repo_root: &Path,
    tag: &str,
    commit: &str,
    message: Option<&str>,
    force: bool,
) -> anyhow::Result<()> {
    // An annotated tag needs a tagger, which a fresh CI agent may not have.
    let identity = crate::git::identity_fallback(repo_root)?;
    let mut args: Vec<&str> = identity.iter().map(String::as_str).collect();
    args.push("tag");
    if force {
        args.push("-f");
    }
    // With --cleanup=verbatim a message without a final newline runs into
    // the signature git appends for tag.gpgSign, and the tag won't verify.
    let message = message.map(|m| {
        if m.ends_with('\n') {
            m.to_string()
        } else {
            format!("{m}\n")
        }
    });
    // The message goes on stdin: a long changelog section passed as an
    // argument overruns the command line limit, 32767 characters on Windows.
    match &message {
        Some(_) => args.extend(["-a", "-F", "-", "--cleanup=verbatim"]),
        // tag.gpgSign would turn this into a signed tag that needs a message.
        None => args.push("--no-sign"),
    }
    args.extend([tag, commit]);
    run_checked_input(repo_root, &args, message.as_deref().unwrap_or_default())?;
    Ok(())
}

fn local_tag_commits(repo_root: &Path, tags: &[&str]) -> anyhow::Result<BTreeMap<String, String>> {
    let mut found = BTreeMap::new();
    for tag in tags {
        let spec = format!("refs/tags/{tag}^{{commit}}");
        if let Some(sha) = crate::git::run_git(repo_root, &["rev-parse", "--verify", "-q", &spec])?
        {
            found.insert((*tag).to_string(), sha.trim().to_lowercase());
        }
    }
    Ok(found)
}

/// The commit each tag points at on the remote. Asks the remote rather than
/// trusting local tags, which a self-hosted agent can keep from earlier runs.
fn remote_tag_commits(
    repo_root: &Path,
    remote: &str,
    tags: &[&str],
) -> anyhow::Result<BTreeMap<String, String>> {
    if tags.is_empty() {
        return Ok(BTreeMap::new());
    }
    // The `^{}` pattern is what makes ls-remote list an annotated tag's
    // commit; without it only the tag object's id comes back.
    let refs: Vec<String> = tags
        .iter()
        .flat_map(|t| [format!("refs/tags/{t}"), format!("refs/tags/{t}^{{}}")])
        .collect();
    let mut args = vec!["ls-remote", "--tags", remote];
    args.extend(refs.iter().map(String::as_str));
    let out = run_checked(repo_root, &args)?;
    Ok(parse_ls_remote(&out, tags))
}

/// Maps each wanted tag to its commit: the peeled `^{}` line for an
/// annotated tag, the plain line for a lightweight one. ls-remote matches
/// patterns by suffix, so only exact refs count.
fn parse_ls_remote(out: &str, tags: &[&str]) -> BTreeMap<String, String> {
    let mut plain = BTreeMap::new();
    let mut peeled = BTreeMap::new();
    for line in out.lines() {
        let Some((sha, reference)) = line.split_once(char::is_whitespace) else {
            continue;
        };
        let reference = reference.trim();
        let Some(name) = reference.strip_prefix("refs/tags/") else {
            continue;
        };
        match name.strip_suffix("^{}") {
            Some(name) => peeled.insert(name.to_string(), sha.to_lowercase()),
            None => plain.insert(name.to_string(), sha.to_lowercase()),
        };
    }
    tags.iter()
        .filter_map(|t| {
            let sha = peeled.get(*t).or_else(|| plain.get(*t))?;
            Some(((*t).to_string(), sha.clone()))
        })
        .collect()
}

/// Each package's version at `rev`, read from a temporary worktree so every
/// adapter and the config at that commit apply as they did then.
fn versions_at(repo_root: &Path, rev: &str) -> anyhow::Result<BTreeMap<String, String>> {
    Ok(packages_at(repo_root, rev)?
        .packages
        .into_iter()
        .map(|p| (p.name, p.version))
        .collect())
}

/// The packages at a commit and the config that applied to them.
pub(crate) struct Snapshot {
    pub commit: String,
    pub config: Config,
    pub packages: Vec<SnapshotPackage>,
}

pub(crate) struct SnapshotPackage {
    pub name: String,
    /// Relative to the repo root, as `status` prints it.
    pub path: String,
    pub package_type: crate::package::PackageType,
    pub version: String,
}

pub(crate) fn packages_at(repo_root: &Path, rev: &str) -> anyhow::Result<Snapshot> {
    let commit = resolve_commit(repo_root, rev)?;
    let worktree = TempWorktree::add(repo_root, &commit)?;
    let config = Config::load(&worktree.path)?;
    let packages = detector::detect_packages(&worktree.path, &config)?
        .into_iter()
        .map(|p| SnapshotPackage {
            path: repo_relative(&worktree.path, &p.path),
            version: p.version.to_string(),
            package_type: p.package_type,
            name: p.name,
        })
        .collect();
    Ok(Snapshot {
        commit,
        config,
        packages,
    })
}

/// How the temporary worktrees' directories are named, to tell them apart
/// from the user's own.
const TEMP_WORKTREE_PREFIX: &str = "changesetter-since-";

/// Unregisters the temporary worktrees of runs cancelled before Drop, whose
/// directory CI cleaned up while the registration stayed. Not a plain
/// `git worktree prune`: that would also drop a user's worktree whose
/// directory is only missing for now, such as one on an unmounted disk.
fn remove_stale_worktrees(repo_root: &Path) -> anyhow::Result<()> {
    // Newline-separated, not `-z`, which needs git 2.36: only our own
    // directories are removed, and their names never hold a newline.
    let list = run_checked(repo_root, &["worktree", "list", "--porcelain"])?;
    let missing: Vec<&str> = list
        .lines()
        .filter_map(|field| field.strip_prefix("worktree "))
        .filter(|path| !Path::new(path).exists())
        .collect();
    let ours = |path: &str| {
        Path::new(path)
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with(TEMP_WORKTREE_PREFIX))
    };
    if missing.is_empty() {
        return Ok(());
    }
    if missing.iter().all(|p| ours(p)) {
        run_checked(repo_root, &["worktree", "prune"])?;
        return Ok(());
    }
    for path in missing.iter().filter(|p| ours(p)) {
        run_checked(repo_root, &["worktree", "remove", "--force", path])?;
    }
    Ok(())
}

pub(crate) struct TempWorktree {
    repo_root: PathBuf,
    pub path: PathBuf,
}

/// Numbers the worktrees one process makes: two made in the same clock tick
/// would otherwise share a path.
static WORKTREES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl TempWorktree {
    pub(crate) fn add(repo_root: &Path, commit: &str) -> anyhow::Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let n = WORKTREES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "{TEMP_WORKTREE_PREFIX}{}-{n}-{nanos}",
            std::process::id()
        ));
        let path_str = path.to_string_lossy().into_owned();
        // Cleanup only, so a failure here doesn't stop the run.
        let _ = remove_stale_worktrees(repo_root);
        // Hooks off: a post-checkout hook (husky, LFS) has no business in a
        // throwaway checkout, and a failing one would fail the command. No
        // LFS download either: manifests and changelogs aren't LFS files,
        // and a checkout without LFS credentials or quota would fail.
        let added = run_checked_with(
            repo_root,
            &[
                "-c",
                "core.hooksPath=/dev/null",
                "worktree",
                "add",
                "--quiet",
                "--detach",
                &path_str,
                commit,
            ],
            &[("GIT_LFS_SKIP_SMUDGE", "1")],
        );
        if let Err(e) = added {
            // A half-made worktree stays registered unless removed.
            let _ = run_checked(repo_root, &["worktree", "remove", "--force", &path_str]);
            let _ = run_checked(repo_root, &["worktree", "prune"]);
            return Err(e);
        }
        Ok(Self {
            repo_root: repo_root.to_path_buf(),
            path,
        })
    }
}

impl Drop for TempWorktree {
    fn drop(&mut self) {
        let path = self.path.to_string_lossy().into_owned();
        if let Err(e) = run_checked(&self.repo_root, &["worktree", "remove", "--force", &path]) {
            eprintln!("warning: could not remove worktree {path}: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn write_pkg(dir: &Path, rel: &str, name: &str, version: &str) {
        let pkg = dir.join(rel);
        std::fs::create_dir_all(&pkg).unwrap();
        std::fs::write(
            pkg.join("package.json"),
            format!(r#"{{"name":"{name}","version":"{version}"}}"#),
        )
        .unwrap();
    }

    fn commit(dir: &Path, msg: &str) -> String {
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-q", "-m", msg]);
        git(dir, &["rev-parse", "HEAD"])
    }

    /// apps/web and packages/ui at 1.0.0, then a commit bumping both to 1.0.1.
    fn monorepo() -> (tempfile::TempDir, String, String) {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        git(p, &["init", "-q", "-b", "main"]);
        for (k, v) in [
            ("user.email", "t@t"),
            ("user.name", "T"),
            ("commit.gpgsign", "false"),
            ("tag.gpgsign", "false"),
        ] {
            git(p, &["config", k, v]);
        }
        std::fs::write(
            p.join("changesetter.toml"),
            "[tag]\nskip = [\"packages/*\"]\n",
        )
        .unwrap();
        write_pkg(p, "apps/web", "@s/web", "1.0.0");
        write_pkg(p, "apps/admin", "@s/admin", "1.0.0");
        write_pkg(p, "packages/ui", "@s/ui", "1.0.0");
        let base = commit(p, "base");
        write_pkg(p, "apps/web", "@s/web", "1.0.1");
        write_pkg(p, "packages/ui", "@s/ui", "1.0.1");
        let head = commit(p, "version packages");
        (dir, base, head)
    }

    fn args(since: Option<&str>) -> TagArgs {
        TagArgs {
            since: since.map(str::to_string),
            push: false,
            remote: "origin".to_string(),
            dry_run: false,
            output: None,
        }
    }

    fn tags(dir: &Path) -> Vec<String> {
        let out = git(dir, &["tag", "-l"]);
        out.lines().map(str::to_string).collect()
    }

    #[test]
    fn since_tags_only_changed_unskipped_packages() {
        let (dir, base, head) = monorepo();
        let results = run_in(dir.path(), &args(Some(&base))).unwrap();
        assert_eq!(
            results,
            vec![TagResult {
                name: "@s/web".into(),
                version: "1.0.1".into(),
                tag: "@s/web@v1.0.1".into(),
                created: true,
                notes: None,
            }]
        );
        assert_eq!(tags(dir.path()), vec!["@s/web@v1.0.1"]);
        assert_eq!(
            git(dir.path(), &["rev-parse", "@s/web@v1.0.1^{commit}"]),
            head
        );
        let worktrees = git(dir.path(), &["worktree", "list"]);
        assert_eq!(worktrees.lines().count(), 1, "{worktrees}");
    }

    #[test]
    fn rerun_reports_existing_tag_at_head_without_creating() {
        let (dir, base, _) = monorepo();
        run_in(dir.path(), &args(Some(&base))).unwrap();
        let again = run_in(dir.path(), &args(Some(&base))).unwrap();
        assert_eq!(again.len(), 1);
        assert!(!again[0].created);
    }

    #[test]
    fn without_since_tags_every_untagged_version_and_skips_older_tags() {
        let (dir, base, _) = monorepo();
        git(dir.path(), &["tag", "@s/admin@v1.0.0", &base]);
        let results = run_in(dir.path(), &args(None)).unwrap();
        let names: Vec<&str> = results.iter().map(|r| r.tag.as_str()).collect();
        assert_eq!(names, vec!["@s/web@v1.0.1"]);
    }

    #[test]
    fn since_fails_on_a_version_collision_and_tags_nothing() {
        let (dir, base, _) = monorepo();
        git(dir.path(), &["tag", "@s/web@v1.0.1", &base]);
        let err = run_in(dir.path(), &args(Some(&base))).unwrap_err();
        assert!(
            err.to_string()
                .contains("Version collision: tag @s/web@v1.0.1"),
            "{err}"
        );
        assert_eq!(
            git(dir.path(), &["rev-parse", "@s/web@v1.0.1^{commit}"]),
            base
        );
    }

    #[test]
    fn dry_run_creates_nothing() {
        let (dir, base, _) = monorepo();
        let mut a = args(Some(&base));
        a.dry_run = true;
        let results = run_in(dir.path(), &a).unwrap();
        assert_eq!(results.len(), 1);
        assert!(tags(dir.path()).is_empty());
    }

    #[test]
    fn push_checks_the_remote_and_pushes_atomically() {
        let (dir, base, head) = monorepo();
        let remote = tempfile::tempdir().unwrap();
        git(remote.path(), &["init", "-q", "--bare"]);
        let remote_path = remote.path().to_string_lossy().into_owned();
        git(dir.path(), &["remote", "add", "origin", &remote_path]);
        git(dir.path(), &["push", "-q", "origin", "main"]);
        // A stale local tag from an earlier run that never got pushed.
        git(dir.path(), &["tag", "@s/web@v1.0.1", &base]);

        let mut a = args(Some(&base));
        a.push = true;
        let results = run_in(dir.path(), &a).unwrap();
        assert!(results[0].created);
        let remote_tags = git(remote.path(), &["rev-parse", "@s/web@v1.0.1^{commit}"]);
        assert_eq!(remote_tags, head);

        let again = run_in(dir.path(), &a).unwrap();
        assert!(!again[0].created);
    }

    #[test]
    fn push_falls_back_to_a_plain_push_when_the_remote_has_no_atomic_push() {
        let (dir, base, head) = monorepo();
        let remote = tempfile::tempdir().unwrap();
        git(remote.path(), &["init", "-q", "--bare"]);
        git(
            remote.path(),
            &["config", "receive.advertiseAtomic", "false"],
        );
        let remote_path = remote.path().to_string_lossy().into_owned();
        git(dir.path(), &["remote", "add", "origin", &remote_path]);
        git(dir.path(), &["push", "-q", "origin", "main"]);

        let mut a = args(Some(&base));
        a.push = true;
        let results = run_in(dir.path(), &a).unwrap();
        assert!(results[0].created);
        let remote_tag = git(remote.path(), &["rev-parse", "@s/web@v1.0.1^{commit}"]);
        assert_eq!(remote_tag, head);
    }

    #[test]
    fn single_package_uses_the_plain_version_tag() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        git(p, &["init", "-q", "-b", "main"]);
        for (k, v) in [
            ("user.email", "t@t"),
            ("user.name", "T"),
            ("commit.gpgsign", "false"),
            ("tag.gpgsign", "false"),
        ] {
            git(p, &["config", k, v]);
        }
        write_pkg(p, ".", "demo", "1.0.0");
        let base = commit(p, "base");
        write_pkg(p, ".", "demo", "1.1.0");
        commit(p, "bump");
        let results = run_in(p, &args(Some(&base))).unwrap();
        assert_eq!(results[0].tag, "v1.1.0");
        let message = git(p, &["tag", "-l", "--format=%(contents:subject)", "v1.1.0"]);
        assert_eq!(message, "Release 1.1.0");
    }

    #[test]
    fn ls_remote_prefers_peeled_and_exact_refs() {
        let out = "aaa\trefs/tags/v1.0.0\nbbb\trefs/tags/v1.0.0^{}\nccc\trefs/tags/x/v2.0.0\nddd\trefs/tags/lw\n";
        let found = parse_ls_remote(out, &["v1.0.0", "v2.0.0", "lw"]);
        assert_eq!(found.get("v1.0.0").map(String::as_str), Some("bbb"));
        assert_eq!(found.get("lw").map(String::as_str), Some("ddd"));
        assert!(!found.contains_key("v2.0.0"));
    }

    #[test]
    fn annotated_tags_carry_the_changelog_section() {
        let (dir, base, _) = monorepo();
        let p = dir.path();
        std::fs::write(
            p.join("changesetter.toml"),
            "[tag]\nskip = [\"packages/*\"]\n[changelog]\nper_package = true\n",
        )
        .unwrap();
        std::fs::write(
            p.join("apps/web/CHANGELOG.md"),
            "# web\n\n## 1.0.1 - 2026-01-01\n\n- Web fix\n\n## 1.0.0 - 2025-01-01\n\n- Old\n",
        )
        .unwrap();
        commit(p, "changelog");
        let results = run_in(p, &args(Some(&base))).unwrap();
        assert_eq!(results[0].notes.as_deref(), Some("- Web fix"));
        let message = git(p, &["tag", "-l", "--format=%(contents)", "@s/web@v1.0.1"]);
        assert_eq!(message, "- Web fix");
    }

    #[test]
    fn packages_sharing_a_tag_name_fail_before_tagging() {
        let (dir, base, _) = monorepo();
        std::fs::write(
            dir.path().join("changesetter.toml"),
            "[tag]\nformat = \"v{version}\"\n",
        )
        .unwrap();
        commit(dir.path(), "shared format");
        let err = run_in(dir.path(), &args(Some(&base)))
            .unwrap_err()
            .to_string();
        assert!(err.contains("v1.0.1 (@s/ui, @s/web)"), "{err}");
        assert!(tags(dir.path()).is_empty());
    }

    #[test]
    fn shared_changelog_gives_each_tag_its_own_subsection() {
        let section = "### @s/ui\n\n- ui\n\n### @s/web\n\n#### Fix\n\n- web\n";
        assert_eq!(
            package_subsection(section, "@s/web").as_deref(),
            Some("#### Fix\n\n- web")
        );
        assert_eq!(
            package_subsection(section, "@s/ui").as_deref(),
            Some("- ui")
        );
        assert_eq!(package_subsection(section, "@s/admin"), None);
    }

    #[test]
    fn failing_post_checkout_hook_neither_fails_nor_leaks_a_worktree() {
        let (dir, base, _) = monorepo();
        let hooks = dir.path().join(".git/hooks");
        std::fs::create_dir_all(&hooks).unwrap();
        let hook = hooks.join("post-checkout");
        std::fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut a = args(Some(&base));
        a.dry_run = true;
        assert_eq!(run_in(dir.path(), &a).unwrap().len(), 1);
        assert_eq!(git(dir.path(), &["worktree", "list"]).lines().count(), 1);
    }

    #[test]
    fn tag_messages_end_with_a_newline() {
        let (dir, base, _) = monorepo();
        run_in(dir.path(), &args(Some(&base))).unwrap();
        let raw = git(dir.path(), &["cat-file", "-p", "@s/web@v1.0.1"]);
        assert!(raw.ends_with("Release @s/web@1.0.1"), "{raw}");
        let out = std::process::Command::new("git")
            .args(["cat-file", "-p", "@s/web@v1.0.1"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(String::from_utf8_lossy(&out.stdout).ends_with("Release @s/web@1.0.1\n"));
    }

    fn with_remote(dir: &Path) -> tempfile::TempDir {
        let remote = tempfile::tempdir().unwrap();
        git(remote.path(), &["init", "-q", "--bare"]);
        let remote_path = remote.path().to_string_lossy().into_owned();
        git(dir, &["remote", "add", "origin", &remote_path]);
        git(dir, &["push", "-q", "origin", "main"]);
        remote
    }

    fn pushing(since: &str) -> TagArgs {
        TagArgs {
            push: true,
            ..args(Some(since))
        }
    }

    #[test]
    fn push_fails_on_a_remote_collision_and_changes_nothing() {
        let (dir, base, _) = monorepo();
        let remote = with_remote(dir.path());
        // Someone already released 1.0.1 from the base commit.
        git(dir.path(), &["tag", "@s/web@v1.0.1", &base]);
        git(
            dir.path(),
            &["push", "-q", "origin", "refs/tags/@s/web@v1.0.1"],
        );
        git(dir.path(), &["tag", "-d", "@s/web@v1.0.1"]);

        let err = run_in(dir.path(), &pushing(&base)).unwrap_err().to_string();
        assert!(
            err.contains("Version collision: tag @s/web@v1.0.1 already exists on origin"),
            "{err}"
        );
        assert_eq!(
            git(remote.path(), &["rev-parse", "@s/web@v1.0.1^{commit}"]),
            base
        );
        assert!(tags(dir.path()).is_empty(), "nothing tagged locally");
    }

    #[cfg(unix)]
    #[test]
    fn a_rejected_tag_rejects_the_whole_push() {
        let (dir, base, _) = monorepo();
        std::fs::write(dir.path().join("changesetter.toml"), "").unwrap();
        commit(dir.path(), "tag every package");
        let remote = with_remote(dir.path());
        let hook = remote.path().join("hooks/pre-receive");
        std::fs::write(
            &hook,
            "#!/bin/sh\nwhile read old new ref; do case \"$ref\" in refs/tags/@s/ui@*) echo rejected >&2; exit 1;; esac; done\n",
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();

        let err = run_in(dir.path(), &pushing(&base)).unwrap_err().to_string();
        assert!(err.contains("git push failed"), "{err}");
        assert_eq!(
            git(remote.path(), &["tag", "-l"]),
            "",
            "atomic push left a tag behind"
        );
    }

    #[test]
    fn missing_since_finds_a_manifest_under_a_non_ascii_path() {
        let (dir, ..) = monorepo();
        let p = dir.path();
        git(p, &["config", "core.quotepath", "true"]);
        // Listed in the config: detection from `git ls-files` doesn't find
        // non-ASCII paths yet.
        std::fs::write(
            p.join("changesetter.toml"),
            "[tag]\nskip = [\"packages/*\"]\n[[package]]\nname = \"@s/aeble\"\npath = \"apps/æble\"\ntype = \"npm\"\n",
        )
        .unwrap();
        write_pkg(p, "apps/æble", "@s/aeble", "1.0.0");
        commit(p, "add æble");
        write_pkg(p, "apps/æble", "@s/aeble", "1.0.1");
        commit(p, "bump æble");
        assert_eq!(missing_since(p, "HEAD^").unwrap(), ["@s/aeble@v1.0.1"]);
    }

    #[test]
    fn temp_worktrees_skip_the_lfs_download() {
        let (dir, ..) = monorepo();
        let p = dir.path();
        std::fs::write(p.join(".gitattributes"), "*.bin filter=fakelfs\n").unwrap();
        std::fs::write(p.join("big.bin"), "pointer").unwrap();
        commit(p, "lfs file");
        // Stands in for git-lfs with an unreachable LFS server: the smudge
        // fails unless the download is skipped, as git-lfs skips it. Named
        // apart from `lfs`, whose global filter.lfs.process would win.
        git(
            p,
            &[
                "config",
                "filter.fakelfs.smudge",
                "test -n \"$GIT_LFS_SKIP_SMUDGE\" && cat",
            ],
        );
        git(p, &["config", "filter.fakelfs.clean", "cat"]);
        git(p, &["config", "filter.fakelfs.required", "true"]);
        write_pkg(p, "apps/web", "@s/web", "1.0.2");
        commit(p, "bump web");
        let mut a = args(Some("HEAD^"));
        a.dry_run = true;
        assert_eq!(run_in(p, &a).unwrap().len(), 1);
    }

    #[test]
    fn a_tag_message_too_long_for_a_command_line_still_tags() {
        let (dir, base, _) = monorepo();
        let p = dir.path();
        std::fs::write(
            p.join("changesetter.toml"),
            "[tag]\nskip = [\"packages/*\"]\n",
        )
        .unwrap();
        let notes = "- a long line of release notes\n".repeat(80_000);
        std::fs::write(
            p.join("CHANGELOG.md"),
            format!("## 1.0.1 - now\n\n### @s/web\n\n{notes}"),
        )
        .unwrap();
        commit(p, "changelog");
        run_in(p, &args(Some(&base))).unwrap();
        let message = git(p, &["tag", "-l", "--format=%(contents)", "@s/web@v1.0.1"]);
        assert_eq!(message.len(), notes.trim_end().len());
    }

    #[test]
    fn a_worktree_left_by_a_cancelled_run_is_pruned() {
        let (dir, base, _) = monorepo();
        let p = dir.path();
        let left = TempWorktree::add(p, &base).unwrap();
        std::fs::remove_dir_all(&left.path).unwrap();
        std::mem::forget(left);
        let _next = TempWorktree::add(p, &base).unwrap();
        let registered = std::fs::read_dir(p.join(".git/worktrees")).unwrap().count();
        assert_eq!(registered, 1);
    }

    #[test]
    fn a_users_worktree_whose_directory_is_missing_stays_registered() {
        let (dir, base, _) = monorepo();
        let p = dir.path();
        let elsewhere = tempfile::tempdir().unwrap();
        let mine = elsewhere.path().join("on-a-usb-stick");
        git(
            p,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                mine.to_str().unwrap(),
                &base,
            ],
        );
        std::fs::remove_dir_all(&mine).unwrap();
        let left = TempWorktree::add(p, &base).unwrap();
        std::fs::remove_dir_all(&left.path).unwrap();
        std::mem::forget(left);
        let _next = TempWorktree::add(p, &base).unwrap();
        assert!(p.join(".git/worktrees/on-a-usb-stick").exists());
        let registered = std::fs::read_dir(p.join(".git/worktrees")).unwrap().count();
        assert_eq!(registered, 2);
    }

    #[test]
    fn shared_changelog_notes_come_from_the_packages_own_older_section() {
        let (dir, base, _) = monorepo();
        let p = dir.path();
        std::fs::write(p.join("changesetter.toml"), "").unwrap();
        std::fs::write(
            p.join("CHANGELOG.md"),
            "## 1.0.1 - later\n\n### @s/admin\n\n- admin\n\n## 1.0.1, 0.1.1 - now\n\n### @s/ui\n\n- ui fix\n\n### @s/web\n\n- web fix\n",
        )
        .unwrap();
        commit(p, "changelog");
        let results = run_in(p, &args(Some(&base))).unwrap();
        let web = results.iter().find(|r| r.name == "@s/web").unwrap();
        assert_eq!(web.notes.as_deref(), Some("- web fix"));
    }
}
