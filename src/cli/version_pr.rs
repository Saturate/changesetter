use std::collections::BTreeSet;
use std::path::Path;

use clap::{Args, ValueEnum};

use crate::cli::tag::{self, TagArgs, TagResult};
use crate::config::{Config, Preset, TemplateSource};
use crate::forge::{self, Forge, MergedPr, OpenPr, ReleaseInfo, VERSION_BRANCH};
use crate::release::executor::{self, ExecuteOptions};

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum Provider {
    Azure,
    Github,
}

impl Provider {
    fn limit(self) -> usize {
        match self {
            Provider::Azure => crate::release::pr_body::AZURE_LIMIT,
            Provider::Github => crate::release::pr_body::GITHUB_LIMIT,
        }
    }

    fn forge(self) -> crate::changelog::links::Forge {
        match self {
            Provider::Azure => crate::changelog::links::Forge::AzureDevOps,
            Provider::Github => crate::changelog::links::Forge::GitHub,
        }
    }
}

#[derive(Args)]
pub struct VersionPrArgs {
    /// Where the repository is hosted. Azure reads SYSTEM_ACCESSTOKEN,
    /// SYSTEM_COLLECTIONURI, SYSTEM_TEAMPROJECT and BUILD_REPOSITORY_ID;
    /// GitHub reads GITHUB_TOKEN (or GH_TOKEN) and GITHUB_REPOSITORY.
    #[arg(long, value_enum)]
    pub provider: Provider,

    /// Title for a new version PR
    #[arg(long, default_value = "Version Packages")]
    pub title: String,

    /// Branch the version PR merges into
    #[arg(long, default_value = "main")]
    pub base: String,

    /// The commit to check for a version PR merge. Defaults to the CI
    /// commit (BUILD_SOURCEVERSION or GITHUB_SHA), then HEAD.
    #[arg(long)]
    pub commit: Option<String>,

    /// Remote to push tags and the version branch to
    #[arg(long, default_value = "origin")]
    pub remote: String,

    /// GitHub only: don't create a GitHub Release for each new tag
    #[arg(long)]
    pub no_github_release: bool,

    /// GitHub only: create GitHub Releases as drafts
    #[arg(long)]
    pub draft: bool,

    /// Output format (json for CI consumption)
    #[arg(long)]
    pub output: Option<String>,

    /// Print what the version PR template sees, as JSON, and exit. Bumps in
    /// a throwaway checkout, pushes nothing and calls no API, so it needs
    /// no token.
    #[arg(long)]
    pub print_context: bool,
}

#[derive(Debug)]
pub struct Outcome {
    pub merged_pr: Option<u64>,
    /// The merge commit that got the tags.
    pub commit: Option<String>,
    /// That merge isn't the commit being built: its run never finished,
    /// and this run finished it.
    pub recovered: bool,
    pub tags: Vec<TagResult>,
    /// Per tag, the URL of the GitHub Release this run created.
    pub github_releases: Vec<(String, Option<String>)>,
    pub version_pr: Option<(OpenPr, bool)>,
}

impl Outcome {
    /// What the built commit released. When it is the version PR merge,
    /// every tag of the merge, also on a re-run: an earlier run that tagged
    /// and then failed never reached the publish steps gated on this. When
    /// it finishes an earlier merge's release, only what this run created:
    /// that check runs on every later push, and a fully released merge
    /// mustn't trigger the publish steps again on each one.
    fn released(&self) -> Vec<&TagResult> {
        self.tags
            .iter()
            .filter(|t| {
                !self.recovered
                    || t.created
                    || self
                        .github_releases
                        .iter()
                        .any(|(tag, url)| *tag == t.tag && url.is_some())
            })
            .collect()
    }

    pub fn to_json(&self) -> serde_json::Value {
        let released: Vec<_> = self
            .released()
            .into_iter()
            .map(|t| {
                serde_json::json!({
                    "name": t.name,
                    "version": t.version,
                    "tag": t.tag,
                    "changelog": t.notes.clone().unwrap_or_default(),
                })
            })
            .collect();
        let github_releases: Vec<_> = self
            .github_releases
            .iter()
            .map(|(tag, url)| serde_json::json!({"tag": tag, "created": url.is_some(), "url": url}))
            .collect();
        let mut json = serde_json::json!({
            "merged_pr": self.merged_pr,
            "commit": self.commit,
            "recovered": self.recovered,
            "released": released,
            "github_releases": github_releases,
            "version_pr": self.version_pr.as_ref().map(|(pr, created)| serde_json::json!({
                "id": pr.id,
                "url": pr.url,
                "created": created,
            })),
        });
        json["tags"] = tag::to_json(&self.tags)["tags"].clone();
        json
    }
}

pub fn run(args: &VersionPrArgs) -> anyhow::Result<()> {
    let repo_root = crate::git::find_repo_root()?;
    if args.print_context {
        let ctx = context_json(&repo_root, args.provider)?;
        println!("{}", serde_json::to_string_pretty(&ctx)?);
        return Ok(());
    }
    let forge: Box<dyn Forge> = match args.provider {
        Provider::Azure => Box::new(forge::Azure::from_env(&args.base)?),
        Provider::Github => Box::new(forge::GitHub::from_env(&args.base)?),
    };
    let outcome = run_with(&repo_root, args, forge.as_ref())?;
    if args.output.as_deref() == Some("json") {
        println!("{}", serde_json::to_string_pretty(&outcome.to_json())?);
    }
    Ok(())
}

/// After a version PR merge, tags what it released; then, whenever
/// changesets are pending (also right after a release: some can land while
/// the version PR is open), force-pushes the version branch and creates or
/// updates the version PR.
pub fn run_with(
    repo_root: &Path,
    args: &VersionPrArgs,
    forge: &dyn Forge,
) -> anyhow::Result<Outcome> {
    let mut outcome = Outcome {
        merged_pr: None,
        commit: None,
        recovered: false,
        tags: Vec::new(),
        github_releases: Vec::new(),
        version_pr: None,
    };
    // A pull request build checks out the PR's unmerged code, and its
    // changesets would go into the version PR as if they had merged. On
    // Azure Repos `pr: none` doesn't stop the builds a branch policy runs.
    if let Some(reason) = not_a_base_build(&forge.ci_build(), &args.base) {
        eprintln!(
            "{reason}: version-pr runs only for pushes to {}, so it does nothing here",
            args.base
        );
        return Ok(outcome);
    }

    let rev = args
        .commit
        .clone()
        .or_else(|| forge.ci_commit().filter(|c| !c.trim().is_empty()))
        .unwrap_or_else(|| "HEAD".to_string());
    let commit = tag::resolve_commit(repo_root, rev.trim())?;

    if let Some(pr) = find_merged_pr(forge, &commit)? {
        release_merged(repo_root, args, forge, &pr, &commit, &mut outcome)?;
    }

    // From HEAD, which the bump runs on, not the working tree: a changeset
    // that's only in the checkout would open a version PR that bumps nothing.
    let config = Config::load(repo_root)?;
    let dir = config.changeset_dir_relative();
    if !has_committed_changesets(repo_root, dir)? && !has_committed_pre_exit(repo_root, dir)? {
        eprintln!("No pending changesets, no version PR to update");
        return Ok(outcome);
    }

    let body = push_version_branch(repo_root, &args.remote, args.provider.forge(), forge)?;
    outcome.version_pr = Some(upsert_version_pr(forge, &args.title, &body)?);
    Ok(outcome)
}

fn find_merged_pr(forge: &dyn Forge, commit: &str) -> anyhow::Result<Option<MergedPr>> {
    if let Some(pr) = forge.merged_version_pr(commit)? {
        eprintln!("{commit} is the merge of version PR #{}, tagging", pr.id);
        return Ok(Some(pr));
    }
    eprintln!("{commit} is not a version PR merge");
    let pr = forge.recover_merged_version_pr(commit)?;
    if let Some(pr) = &pr {
        eprintln!(
            "Checking that version PR #{} ({}) was fully released",
            pr.id, pr.commit
        );
    }
    Ok(pr)
}

fn release_merged(
    repo_root: &Path,
    args: &VersionPrArgs,
    forge: &dyn Forge,
    pr: &MergedPr,
    commit: &str,
    outcome: &mut Outcome,
) -> anyhow::Result<()> {
    outcome.merged_pr = Some(pr.id);
    outcome.commit = Some(pr.commit.clone());
    outcome.recovered = pr.commit != commit;
    ensure_commit(repo_root, &pr.commit, &args.remote)?;
    let since = merge_target(
        repo_root,
        &pr.commit,
        pr.target_commit.as_deref(),
        &args.remote,
    )?;
    outcome.tags = tag_commit(repo_root, &pr.commit, &since, &args.remote)?;
    if outcome.tags.is_empty() {
        eprintln!("No package with a tag changed version in this merge");
    }
    if matches!(args.provider, Provider::Github) && !args.no_github_release {
        outcome.github_releases =
            publish_github_releases(forge, &outcome.tags, &pr.commit, args.draft)?;
    }
    Ok(())
}

fn publish_github_releases(
    forge: &dyn Forge,
    tags: &[TagResult],
    commit: &str,
    draft: bool,
) -> anyhow::Result<Vec<(String, Option<String>)>> {
    let mut releases = Vec::new();
    for t in tags {
        let url = forge.publish_release(&ReleaseInfo {
            tag: t.tag.clone(),
            title: if t.name.is_empty() {
                format!("v{}", t.version)
            } else {
                format!("{} v{}", t.name, t.version)
            },
            notes: t
                .notes
                .clone()
                .unwrap_or_else(|| format!("Release {}", t.version)),
            prerelease: t.version.contains('-'),
            draft,
            commit: commit.to_string(),
        })?;
        match &url {
            Some(url) => eprintln!("Created GitHub Release {} ({url})", t.tag),
            None => eprintln!("GitHub Release {} already exists", t.tag),
        }
        releases.push((t.tag.clone(), url));
    }
    Ok(releases)
}

fn upsert_version_pr(forge: &dyn Forge, title: &str, body: &str) -> anyhow::Result<(OpenPr, bool)> {
    if let Some(pr) = forge.open_version_pr()? {
        forge.update_version_pr(&pr, body)?;
        eprintln!("Updated version PR #{}", pr.id);
        return Ok((pr, false));
    }
    let pr = forge.create_version_pr(title, body)?;
    eprintln!("Created version PR #{}", pr.id);
    Ok((pr, true))
}

/// Why this CI build isn't one of the base branch's own, if it isn't.
fn not_a_base_build(build: &crate::forge::CiBuild, base: &str) -> Option<String> {
    if build.pull_request {
        return Some("This is a pull request build".to_string());
    }
    let source = build.source_ref.as_deref()?;
    (source != format!("refs/heads/{base}")).then(|| format!("This build is for {source}"))
}

/// Whether HEAD has changeset files, the same ones the reader would take:
/// `.md` files anywhere under the changeset dir except README.md.
fn has_committed_changesets(repo_root: &Path, changeset_dir: &str) -> anyhow::Result<bool> {
    let dir = format!("{changeset_dir}/");
    let files = git(
        repo_root,
        &["ls-tree", "-r", "-z", "--name-only", "HEAD", "--", &dir],
    )?;
    Ok(files.split('\0').any(|path| {
        let name = path.rsplit('/').next().unwrap_or(path);
        name.ends_with(".md") && name != "README.md"
    }))
}

/// Whether HEAD leaves pre mode, which releases the packages still on a
/// pre-release even with no changeset pending.
fn has_committed_pre_exit(repo_root: &Path, changeset_dir: &str) -> anyhow::Result<bool> {
    let spec = format!("HEAD:{changeset_dir}/pre.json");
    let Some(content) = crate::git::run_git(repo_root, &["show", &spec])? else {
        return Ok(false);
    };
    Ok(
        serde_json::from_str::<crate::release::pre::PreState>(&content)
            .is_ok_and(|state| state.mode == "exit"),
    )
}

/// Fetches a commit a shallow checkout doesn't have, with its parent, which
/// the release is diffed against.
fn ensure_commit(repo_root: &Path, commit: &str, remote: &str) -> anyhow::Result<()> {
    let have = |rev: &str| -> anyhow::Result<bool> {
        let spec = format!("{rev}^{{commit}}");
        Ok(crate::git::run_git(repo_root, &["cat-file", "-e", &spec])?.is_some())
    };
    if !have(commit)? || !have(&format!("{commit}^1"))? {
        fetch_commit(repo_root, remote, commit, 2)?;
    }
    Ok(())
}

/// `--depth` only in a shallow checkout: in a full clone it would make the
/// repository shallow.
fn fetch_commit(repo_root: &Path, remote: &str, commit: &str, depth: u32) -> anyhow::Result<()> {
    let shallow = git(repo_root, &["rev-parse", "--is-shallow-repository"])?;
    let depth = format!("--depth={depth}");
    let mut args = vec!["fetch", "--quiet"];
    if shallow.trim() == "true" {
        args.push(&depth);
    }
    args.extend([remote, commit]);
    git(repo_root, &args)?;
    Ok(())
}

/// The commit the version PR merged into: versions that differ between it
/// and the merge are what the PR released. The forge's answer covers every
/// merge strategy; a shallow checkout may not have it yet. Without one, the
/// merge's first parent.
fn merge_target(
    repo_root: &Path,
    commit: &str,
    target: Option<&str>,
    remote: &str,
) -> anyhow::Result<String> {
    if let Some(target) = target {
        let spec = format!("{target}^{{commit}}");
        if crate::git::run_git(repo_root, &["cat-file", "-e", &spec])?.is_none() {
            fetch_commit(repo_root, remote, target, 1)?;
        }
        return Ok(target.to_string());
    }
    tag::resolve_commit(repo_root, &format!("{commit}^1")).map_err(|_| {
        anyhow::anyhow!(
            "the parent of {commit} isn't in this repository; fetch depth 2 or more is needed"
        )
    })
}

/// Tags read the versions in the working tree, so a HEAD that moved off the
/// merge gets a worktree at the merge.
fn tag_commit(
    repo_root: &Path,
    commit: &str,
    since: &str,
    remote: &str,
) -> anyhow::Result<Vec<TagResult>> {
    let args = TagArgs {
        since: Some(since.to_string()),
        push: true,
        remote: remote.to_string(),
        dry_run: false,
        output: None,
    };
    if tag::resolve_commit(repo_root, "HEAD")? == commit {
        return tag::run_in(repo_root, &args);
    }
    let worktree = tag::TempWorktree::add(repo_root, commit)?;
    tag::run_in(&worktree.path, &args)
}

/// Bumps in a temporary worktree of HEAD, commits and force-pushes that as
/// the version branch, and returns the PR description. The caller's
/// checkout is never touched: uncommitted edits and stray files in it stay
/// out of the version PR, and a failed bump leaves it as it was.
fn push_version_branch(
    repo_root: &Path,
    remote: &str,
    kind: crate::changelog::links::Forge,
    forge: &dyn Forge,
) -> anyhow::Result<String> {
    let head = tag::resolve_commit(repo_root, "HEAD")?;
    let worktree = tag::TempWorktree::add(repo_root, &head)?;
    let wt = worktree.path.as_path();
    let bump = Bumped::in_checkout(wt, BumpFor::VersionPr(forge))?;
    let body =
        crate::release::pr_body::render(&bump.plan, &bump.body(wt, kind, forge.body_limit()))?;

    git(wt, &["add", "-A"])?;
    // Hooks off: the throwaway checkout has none of the tooling a husky
    // pre-commit or pre-push hook expects.
    // Unsigned: nobody verifies this commit, as the version PR's merge is
    // what lands, and an agent that signs everything may have no key.
    let mut commit = crate::git::identity_fallback(wt)?;
    commit.extend(
        [
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgSign=false",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "chore: version packages",
        ]
        .map(str::to_string),
    );
    let commit: Vec<&str> = commit.iter().map(String::as_str).collect();
    git(wt, &commit)?;
    git(
        wt,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "push",
            "--quiet",
            "--force",
            remote,
            &format!("HEAD:refs/heads/{VERSION_BRANCH}"),
        ],
    )?;
    Ok(body)
}

/// The template context for HEAD's pending changesets, as JSON.
fn context_json(repo_root: &Path, provider: Provider) -> anyhow::Result<serde_json::Value> {
    let head = tag::resolve_commit(repo_root, "HEAD")?;
    let worktree = tag::TempWorktree::add(repo_root, &head)?;
    let wt = worktree.path.as_path();
    let bump = Bumped::in_checkout(wt, BumpFor::PrintContext)?;
    let body = bump.body(wt, provider.forge(), provider.limit());
    let ctx = crate::release::pr_body::context(&bump.plan, &body, &BTreeSet::default());
    Ok(serde_json::to_value(ctx)?)
}

/// A warning when the description or changelog lists pull requests,
/// commits or tags, which are read from the history, and the checkout is
/// shallow, so it has none to read.
fn shallow_warning(repo_root: &Path, needs_origins: bool) -> anyhow::Result<Option<&'static str>> {
    if !needs_origins {
        return Ok(None);
    }
    let shallow = git(repo_root, &["rev-parse", "--is-shallow-repository"])?;
    Ok((shallow.trim() == "true").then_some(
        "warning: shallow clone: pull requests, commits and tags in the version PR description and changelog come from the history; check out with full history (fetch-depth: 0) to list them",
    ))
}

/// A version bump in a throwaway checkout, with what the description
/// needs from that checkout's config.
struct Bumped {
    plan: crate::release::plan::ReleasePlan,
    config: Config,
    /// `None` for `--print-context`, which shows the template's input and
    /// works before the template file exists.
    template: Option<BodyTemplate>,
}

/// `version-pr` has a forge client, so it can ask for pull requests the
/// history doesn't name; `--print-context` runs without a token.
#[derive(Clone, Copy)]
enum BumpFor<'a> {
    VersionPr(&'a dyn Forge),
    PrintContext,
}

impl Bumped {
    fn in_checkout(wt: &Path, purpose: BumpFor<'_>) -> anyhow::Result<Self> {
        let config = Config::load(wt)?;
        let history = (config.changelog.links && config.changelog.is_grouped())
            || config.changelog.template().is_some();
        let template = match purpose {
            BumpFor::VersionPr(_) => Some(BodyTemplate::load(wt, &config.version_pr.template)?),
            BumpFor::PrintContext => None,
        };
        let origins = history || template.as_ref().is_none_or(|t| t.needs_origins);
        if let Some(warning) = shallow_warning(wt, origins)? {
            eprintln!("{warning}");
        }
        let result = executor::execute_version(
            wt,
            &ExecuteOptions {
                dry_run: false,
                no_commit: true,
                snapshot: None,
                origins,
                check_tags: false,
                pr_lookup: match purpose {
                    BumpFor::VersionPr(forge) => Some(forge),
                    BumpFor::PrintContext => None,
                },
            },
        )?;
        Ok(Self {
            plan: result.plan,
            config,
            template,
        })
    }

    fn body<'a>(
        &'a self,
        wt: &'a Path,
        forge: crate::changelog::links::Forge,
        limit: usize,
    ) -> crate::release::pr_body::Body<'a> {
        let (name, template) = self
            .template
            .as_ref()
            .map_or(("", ""), |t| (t.name.as_str(), t.source.as_str()));
        crate::release::pr_body::Body {
            name,
            template,
            forge,
            limit,
            root: wt,
            priority: &self.config.version_pr.priority,
            concise: &self.config.version_pr.concise,
            config: &self.config,
        }
    }
}

/// The version PR template as `[version_pr]` names it, read from the commit
/// being released.
struct BodyTemplate {
    name: String,
    source: String,
    /// The built-in sections preset lists no pull requests, so it skips the
    /// git lookups that find them.
    needs_origins: bool,
}

impl BodyTemplate {
    fn load(repo_root: &Path, source: &TemplateSource) -> anyhow::Result<Self> {
        use crate::release::pr_body;
        Ok(match source {
            TemplateSource::Preset(Preset::Sections) => Self {
                name: "sections preset".to_string(),
                source: pr_body::SECTIONS.to_string(),
                needs_origins: false,
            },
            TemplateSource::Preset(Preset::Table) => Self {
                name: "table preset".to_string(),
                source: pr_body::TABLE.to_string(),
                needs_origins: true,
            },
            TemplateSource::Inline(text) => Self {
                name: "[version_pr] template".to_string(),
                source: text.clone(),
                needs_origins: true,
            },
            TemplateSource::File(file) => {
                let source = std::fs::read_to_string(repo_root.join(file))
                    .map_err(|e| anyhow::anyhow!("[version_pr] template_file {file}: {e}"))?;
                if source.trim().is_empty() {
                    anyhow::bail!("[version_pr] template_file {file} is empty");
                }
                Self {
                    name: file.clone(),
                    source,
                    needs_origins: true,
                }
            }
        })
    }
}

fn git(repo_root: &Path, args: &[&str]) -> anyhow::Result<String> {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(repo_root)
        .output()
        .map_err(|_| crate::errors::ChangesetterError::GitNotFound)?;
    if !output.status.success() {
        let sub = args
            .iter()
            .find(|a| !a.starts_with('-') && !a.contains('='))
            .copied();
        anyhow::bail!(
            "git {} failed: {}",
            sub.unwrap_or_default(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::forge::{CiBuild, MergedPr};
    use std::cell::RefCell;
    use std::process::Command;

    #[derive(Default)]
    struct FakeForge {
        merged: Option<MergedPr>,
        open: Option<OpenPr>,
        recover: Option<MergedPr>,
        existing_releases: Vec<String>,
        fail_lookup: bool,
        /// Answers `prs_merged_as` with this number for every commit asked.
        merged_as: Option<u64>,
        fail_merged_as: bool,
        /// Answers `work_items_of` for the pull requests it has.
        work_items: std::collections::HashMap<u64, std::collections::BTreeSet<u64>>,
        fail_work_items: bool,
        ci: CiBuild,
        calls: RefCell<Vec<String>>,
        published: RefCell<Vec<ReleaseInfo>>,
        bodies: RefCell<Vec<String>>,
    }

    impl Forge for FakeForge {
        fn merged_version_pr(&self, commit: &str) -> anyhow::Result<Option<MergedPr>> {
            self.calls.borrow_mut().push(format!("merged {commit}"));
            if self.fail_lookup {
                anyhow::bail!("Pull request query failed: HTTP 401");
            }
            Ok(self.merged.clone())
        }
        fn open_version_pr(&self) -> anyhow::Result<Option<OpenPr>> {
            self.calls.borrow_mut().push("open".into());
            Ok(self.open.clone())
        }
        fn create_version_pr(&self, title: &str, body: &str) -> anyhow::Result<OpenPr> {
            self.calls.borrow_mut().push(format!("create {title}"));
            self.bodies.borrow_mut().push(body.to_string());
            Ok(OpenPr { id: 8, url: None })
        }
        fn update_version_pr(&self, pr: &OpenPr, body: &str) -> anyhow::Result<()> {
            self.calls.borrow_mut().push(format!("update {}", pr.id));
            self.bodies.borrow_mut().push(body.to_string());
            Ok(())
        }
        fn recover_merged_version_pr(&self, _commit: &str) -> anyhow::Result<Option<MergedPr>> {
            self.calls.borrow_mut().push("recover".into());
            Ok(self.recover.clone())
        }
        fn publish_release(&self, release: &ReleaseInfo) -> anyhow::Result<Option<String>> {
            self.calls
                .borrow_mut()
                .push(format!("release {}", release.tag));
            let exists = self.existing_releases.contains(&release.tag)
                || self.published.borrow().iter().any(|r| r.tag == release.tag);
            if exists {
                return Ok(None);
            }
            self.published.borrow_mut().push(release.clone());
            Ok(Some(format!("https://gh/releases/{}", release.tag)))
        }
        fn prs_merged_as(
            &self,
            commits: &[String],
        ) -> anyhow::Result<std::collections::HashMap<String, u64>> {
            self.calls
                .borrow_mut()
                .push(format!("prs_merged_as {}", commits.len()));
            if self.fail_merged_as {
                anyhow::bail!("Pull request query failed: HTTP 401");
            }
            Ok(self
                .merged_as
                .map(|n| commits.iter().map(|c| (c.clone(), n)).collect())
                .unwrap_or_default())
        }
        fn work_items_of(
            &self,
            prs: &[u64],
        ) -> anyhow::Result<Option<std::collections::HashMap<u64, std::collections::BTreeSet<u64>>>>
        {
            self.calls
                .borrow_mut()
                .push(format!("work_items_of {prs:?}"));
            if self.fail_work_items {
                anyhow::bail!("Pull request lookup failed: HTTP 401");
            }
            Ok(Some(
                prs.iter()
                    .filter_map(|n| Some((*n, self.work_items.get(n)?.clone())))
                    .collect(),
            ))
        }
        fn body_limit(&self) -> usize {
            crate::release::pr_body::AZURE_LIMIT
        }
        fn ci_commit(&self) -> Option<String> {
            None
        }
        fn ci_build(&self) -> CiBuild {
            self.ci.clone()
        }
    }

    fn sh(dir: &Path, args: &[&str]) -> String {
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

    fn pkg(dir: &Path, rel: &str, name: &str, version: &str, deps: &str) {
        std::fs::create_dir_all(dir.join(rel)).unwrap();
        std::fs::write(
            dir.join(rel).join("package.json"),
            format!(r#"{{"name":"{name}","version":"{version}"{deps}}}"#),
        )
        .unwrap();
    }

    struct Repo {
        _tmp: tempfile::TempDir,
        origin: std::path::PathBuf,
        work: std::path::PathBuf,
        base: String,
        head: String,
    }

    /// A workspace whose last commit is a version PR merge bumping web and ui,
    /// pushed to a bare origin. `late` adds a changeset that landed while the
    /// version PR was open.
    fn repo(late: bool) -> Repo {
        let tmp = tempfile::tempdir().unwrap();
        let origin = tmp.path().join("origin.git");
        let work = tmp.path().join("work");
        sh(
            tmp.path(),
            &[
                "init",
                "-q",
                "--bare",
                "-b",
                "main",
                origin.to_str().unwrap(),
            ],
        );
        sh(
            tmp.path(),
            &[
                "clone",
                "-q",
                origin.to_str().unwrap(),
                work.to_str().unwrap(),
            ],
        );
        for (k, v) in [
            ("user.email", "t@t"),
            ("user.name", "T"),
            ("commit.gpgsign", "false"),
            ("tag.gpgsign", "false"),
        ] {
            sh(&work, &["config", k, v]);
        }
        std::fs::write(work.join("package.json"), r#"{"private":true}"#).unwrap();
        std::fs::write(
            work.join("changesetter.toml"),
            "ignore = [\"\"]\nupdate_internal_dependencies = \"patch\"\n[tag]\nskip = [\"packages/*\"]\n",
        )
        .unwrap();
        let dep = r#","dependencies":{"@d/ui":"workspace:*"}"#;
        pkg(&work, "apps/web", "@d/web", "1.0.0", dep);
        pkg(&work, "apps/admin", "@d/admin", "1.0.0", dep);
        pkg(&work, "packages/ui", "@d/ui", "0.1.0", "");
        std::fs::create_dir_all(work.join(".changeset")).unwrap();
        sh(&work, &["add", "-A"]);
        sh(&work, &["commit", "-q", "-m", "base"]);
        let base = sh(&work, &["rev-parse", "HEAD"]);
        pkg(&work, "apps/web", "@d/web", "1.0.1", dep);
        pkg(&work, "packages/ui", "@d/ui", "0.1.1", "");
        if late {
            std::fs::write(
                work.join(".changeset/late.md"),
                "---\n\"@d/ui\": minor\n---\n\nAdded a date picker.\n",
            )
            .unwrap();
        }
        sh(&work, &["add", "-A"]);
        sh(
            &work,
            &["commit", "-q", "-m", "Merged PR 7: Version Packages"],
        );
        sh(&work, &["push", "-q", "origin", "main"]);
        let head = sh(&work, &["rev-parse", "HEAD"]);
        Repo {
            _tmp: tmp,
            origin,
            work,
            base,
            head,
        }
    }

    fn args() -> VersionPrArgs {
        VersionPrArgs {
            provider: Provider::Azure,
            title: "Next Release".into(),
            base: "main".into(),
            commit: None,
            remote: "origin".into(),
            no_github_release: false,
            draft: false,
            output: None,
            print_context: false,
        }
    }

    fn remote_refs(r: &Repo) -> String {
        sh(&r.work, &["ls-remote", r.origin.to_str().unwrap()])
    }

    fn merged(r: &Repo) -> Option<MergedPr> {
        Some(MergedPr {
            id: 7,
            commit: r.head.clone(),
            target_commit: Some(r.base.clone()),
        })
    }

    #[test]
    fn merge_without_pending_changesets_only_tags() {
        let r = repo(false);
        let forge = FakeForge {
            merged: merged(&r),
            ..Default::default()
        };
        let out = run_with(&r.work, &args(), &forge).unwrap();
        assert_eq!(out.merged_pr, Some(7));
        let tags: Vec<_> = out.tags.iter().map(|t| t.tag.as_str()).collect();
        assert_eq!(tags, ["@d/web@v1.0.1"]);
        let refs = remote_refs(&r);
        assert!(refs.contains("refs/tags/@d/web@v1.0.1"), "{refs}");
        assert!(!refs.contains(VERSION_BRANCH), "{refs}");
        assert_eq!(*forge.calls.borrow(), [format!("merged {}", r.head)]);
        assert_eq!(out.to_json()["version_pr"], serde_json::Value::Null);
    }

    #[test]
    fn a_pending_pre_exit_opens_the_version_pr_without_changesets() {
        let r = repo(false);
        pkg(&r.work, "packages/ui", "@d/ui", "0.2.0-beta.0", "");
        std::fs::write(
            r.work.join(".changeset/pre.json"),
            r#"{"mode":"exit","tag":"beta","packages_released":{"@d/ui":1}}"#,
        )
        .unwrap();
        sh(&r.work, &["add", "-A"]);
        sh(&r.work, &["commit", "-q", "-m", "pre exit"]);
        let forge = FakeForge::default();
        let out = run_with(&r.work, &args(), &forge).unwrap();
        assert!(out.version_pr.is_some());
        let body = &forge.bodies.borrow()[0];
        assert!(body.contains("0.2.0-beta.0 → 0.2.0"), "{body}");
    }

    #[test]
    fn not_a_merge_with_changesets_creates_the_version_pr() {
        let r = repo(true);
        let forge = FakeForge::default();
        let out = run_with(&r.work, &args(), &forge).unwrap();
        assert_eq!(out.merged_pr, None);
        assert!(out.tags.is_empty());
        assert!(!remote_refs(&r).contains("refs/tags/"));
        assert_eq!(
            *forge.calls.borrow(),
            [
                format!("merged {}", r.head),
                "recover".into(),
                "open".into(),
                "create Next Release".into()
            ]
        );

        // The branch has the bump and the consumed changeset; main is untouched.
        let branch = format!("origin/{VERSION_BRANCH}");
        sh(&r.work, &["fetch", "-q", "origin"]);
        let ui = sh(
            &r.work,
            &["show", &format!("{branch}:packages/ui/package.json")],
        );
        assert!(ui.contains("0.2.0"), "{ui}");
        assert!(
            sh(&r.work, &["ls-tree", "-r", "--name-only", &branch])
                .lines()
                .all(|f| f != ".changeset/late.md")
        );
        assert_eq!(sh(&r.work, &["rev-parse", "--abbrev-ref", "HEAD"]), "main");
        assert_eq!(sh(&r.work, &["rev-parse", "origin/main"]), r.head);
        assert_eq!(sh(&r.work, &["status", "--porcelain"]), "");

        let body = &forge.bodies.borrow()[0];
        assert!(body.contains("## @d/ui 0.1.1 → 0.2.0\n\n"), "{body}");
        assert!(body.contains("Added a date picker."), "{body}");
        assert!(
            body.contains(
                "## Dependency updates only\n\n- @d/admin 1.0.0 → 1.0.1\n- @d/web 1.0.1 → 1.0.2"
            ),
            "{body}"
        );
    }

    #[test]
    fn merge_with_late_changesets_tags_then_updates_the_open_pr() {
        let r = repo(true);
        let forge = FakeForge {
            merged: merged(&r),
            open: Some(OpenPr { id: 9, url: None }),
            ..Default::default()
        };
        let out = run_with(&r.work, &args(), &forge).unwrap();
        assert_eq!(out.tags.len(), 1);
        assert!(remote_refs(&r).contains(VERSION_BRANCH));
        assert_eq!(forge.calls.borrow().last().unwrap(), "update 9");
        assert_eq!(
            out.to_json()["version_pr"],
            serde_json::json!({"id": 9, "url": null, "created": false})
        );
    }

    #[test]
    fn untracked_files_stay_out_of_the_version_commit() {
        let r = repo(true);
        std::fs::write(r.work.join("changesetter.tar.gz"), "binary").unwrap();
        run_with(&r.work, &args(), &FakeForge::default()).unwrap();
        sh(&r.work, &["fetch", "-q", "origin"]);
        let branch = format!("origin/{VERSION_BRANCH}");
        let files = sh(&r.work, &["ls-tree", "-r", "--name-only", &branch]);
        assert!(!files.contains("changesetter.tar.gz"), "{files}");
        assert!(r.work.join("changesetter.tar.gz").exists());
    }

    #[test]
    fn a_failed_lookup_fails_before_anything_is_pushed() {
        let r = repo(true);
        let forge = FakeForge {
            fail_lookup: true,
            ..Default::default()
        };
        let err = run_with(&r.work, &args(), &forge).unwrap_err();
        assert!(err.to_string().contains("HTTP 401"), "{err}");
        let refs = remote_refs(&r);
        assert!(
            !refs.contains("refs/tags/") && !refs.contains(VERSION_BRANCH),
            "{refs}"
        );
    }

    #[test]
    fn tags_the_given_commit_when_head_moved_on() {
        let r = repo(false);
        sh(&r.work, &["commit", "-q", "--allow-empty", "-m", "later"]);
        let mut a = args();
        a.commit = Some(r.head.clone());
        let forge = FakeForge {
            merged: merged(&r),
            ..Default::default()
        };
        run_with(&r.work, &a, &forge).unwrap();
        let tagged = sh(
            &r.work,
            &[
                "ls-remote",
                r.origin.to_str().unwrap(),
                "refs/tags/@d/web@v1.0.1^{}",
            ],
        );
        assert!(tagged.starts_with(&r.head), "{tagged}");
    }

    #[test]
    fn shallow_checkout_fetches_the_merge_target() {
        let r = repo(false);
        let shallow = r._tmp.path().join("shallow");
        sh(
            r._tmp.path(),
            &[
                "clone",
                "-q",
                "--depth=1",
                &format!("file://{}", r.origin.display()),
                shallow.to_str().unwrap(),
            ],
        );
        sh(&shallow, &["config", "tag.gpgsign", "false"]);
        let forge = FakeForge {
            merged: merged(&r),
            ..Default::default()
        };
        let out = run_with(&shallow, &args(), &forge).unwrap();
        assert_eq!(out.tags.len(), 1);
    }

    fn github() -> VersionPrArgs {
        VersionPrArgs {
            provider: Provider::Github,
            ..args()
        }
    }

    #[test]
    fn github_publishes_a_release_per_new_tag_once() {
        let r = repo(false);
        std::fs::write(
            r.work.join("CHANGELOG.md"),
            "# Changelog\n\n## 1.0.1, 0.1.1 - 2026-02-01\n\n### @d/ui\n\n- UI fix\n\n### @d/web\n\n- Web fix\n",
        )
        .unwrap();
        sh(&r.work, &["add", "-A"]);
        sh(&r.work, &["commit", "-q", "--amend", "--no-edit"]);
        sh(&r.work, &["push", "-q", "-f", "origin", "main"]);
        let head = sh(&r.work, &["rev-parse", "HEAD"]);
        let merged = Some(MergedPr {
            id: 7,
            commit: head.clone(),
            target_commit: Some(r.base.clone()),
        });

        let forge = FakeForge {
            merged: merged.clone(),
            ..Default::default()
        };
        let out = run_with(&r.work, &github(), &forge).unwrap();
        let published = forge.published.borrow();
        assert_eq!(
            *published,
            [ReleaseInfo {
                tag: "@d/web@v1.0.1".into(),
                commit: head.clone(),
                title: "@d/web v1.0.1".into(),
                notes: "- Web fix".into(),
                prerelease: false,
                draft: false,
            }]
        );
        let json = out.to_json();
        assert_eq!(json["commit"], head.as_str());
        assert_eq!(json["recovered"].as_bool(), Some(false));
        assert_eq!(json["released"][0]["changelog"], "- Web fix");
        assert_eq!(json["github_releases"][0]["created"].as_bool(), Some(true));

        // A re-run creates nothing, but still reports the merge's tags as
        // released: an earlier run that tagged and then failed never got to
        // the publish steps gated on them.
        let again = FakeForge {
            merged,
            existing_releases: vec!["@d/web@v1.0.1".into()],
            ..Default::default()
        };
        let out = run_with(&r.work, &github(), &again).unwrap();
        assert!(again.published.borrow().is_empty());
        let json = out.to_json();
        assert_eq!(json["released"][0]["tag"], "@d/web@v1.0.1");
        assert_eq!(json["released"][0]["changelog"], "- Web fix");
        assert_eq!(json["tags"][0]["created"].as_bool(), Some(false));
    }

    fn no_remote_changes(r: &Repo) {
        let refs = remote_refs(r);
        assert!(
            !refs.contains("refs/tags/") && !refs.contains(VERSION_BRANCH),
            "{refs}"
        );
    }

    #[test]
    fn a_pull_request_build_does_nothing() {
        let r = repo(true);
        let forge = FakeForge {
            merged: merged(&r),
            ci: CiBuild {
                pull_request: true,
                source_ref: Some("refs/pull/3/merge".into()),
            },
            ..Default::default()
        };
        let out = run_with(&r.work, &args(), &forge).unwrap();
        assert!(forge.calls.borrow().is_empty());
        assert!(out.tags.is_empty() && out.version_pr.is_none());
        no_remote_changes(&r);
    }

    #[test]
    fn a_build_of_another_branch_does_nothing() {
        let r = repo(true);
        let forge = FakeForge {
            merged: merged(&r),
            ci: CiBuild {
                pull_request: false,
                source_ref: Some("refs/heads/feature/x".into()),
            },
            ..Default::default()
        };
        run_with(&r.work, &args(), &forge).unwrap();
        assert!(forge.calls.borrow().is_empty());
        no_remote_changes(&r);
    }

    #[test]
    fn a_push_build_of_the_base_branch_runs() {
        let r = repo(false);
        let forge = FakeForge {
            merged: merged(&r),
            ci: CiBuild {
                pull_request: false,
                source_ref: Some("refs/heads/main".into()),
            },
            ..Default::default()
        };
        let out = run_with(&r.work, &args(), &forge).unwrap();
        assert_eq!(out.tags.len(), 1);
    }

    #[test]
    fn the_version_commit_is_never_signed() {
        let r = repo(true);
        // A signing setup without a usable key, as on an agent whose global
        // config signs everything.
        sh(&r.work, &["config", "commit.gpgsign", "true"]);
        sh(&r.work, &["config", "gpg.format", "openpgp"]);
        sh(&r.work, &["config", "gpg.program", "false"]);
        run_with(&r.work, &args(), &FakeForge::default()).unwrap();
        assert!(remote_refs(&r).contains(VERSION_BRANCH));
    }

    #[test]
    fn github_recovers_a_merge_whose_run_was_cancelled() {
        let r = repo(false);
        sh(
            &r.work,
            &["commit", "-q", "--allow-empty", "-m", "unrelated"],
        );
        sh(&r.work, &["push", "-q", "origin", "main"]);
        let forge = FakeForge {
            recover: merged(&r),
            ..Default::default()
        };
        let out = run_with(&r.work, &github(), &forge).unwrap();
        assert_eq!(out.merged_pr, Some(7));
        // The released tags are on the old merge, not on what's checked out.
        assert_eq!(out.to_json()["commit"], r.head.as_str());
        assert_eq!(out.to_json()["recovered"].as_bool(), Some(true));
        let tagged = sh(
            &r.work,
            &[
                "ls-remote",
                r.origin.to_str().unwrap(),
                "refs/tags/@d/web@v1.0.1^{}",
            ],
        );
        assert!(tagged.starts_with(&r.head), "{tagged}");
        assert_eq!(out.released().len(), 1);

        // The next push finds it fully released.
        let out = run_with(
            &r.work,
            &github(),
            &FakeForge {
                recover: merged(&r),
                existing_releases: vec!["@d/web@v1.0.1".into()],
                ..Default::default()
            },
        )
        .unwrap();
        assert!(out.released().is_empty());
        assert!(!out.tags[0].created);
    }

    #[test]
    fn azure_recovers_a_merge_whose_run_was_cancelled() {
        let r = repo(false);
        sh(
            &r.work,
            &["commit", "-q", "--allow-empty", "-m", "unrelated"],
        );
        sh(&r.work, &["push", "-q", "origin", "main"]);
        let (merge, target) = (r.head.clone(), r.base.clone());
        let (url, seen) = crate::forge::tests::serve(move |s| {
            if s.path.contains("/pullrequestquery?") {
                return (200, r#"{"results":[{}]}"#.into());
            }
            if s.path.contains("/diffs/commits?") {
                let diff = serde_json::json!({ "commonCommit": merge });
                return (200, diff.to_string());
            }
            let pr = serde_json::json!({
                "pullRequestId": 7,
                "status": "completed",
                "sourceRefName": "refs/heads/changesetter/version-packages",
                "closedDate": "2026-02-01T00:00:00Z",
                "lastMergeCommit": {"commitId": merge},
                "lastMergeTargetCommit": {"commitId": target},
            });
            (200, serde_json::json!({ "value": [pr] }).to_string())
        });
        let azure = forge::Azure::new(
            &url,
            "proj",
            "repo-id",
            None,
            crate::forge::tests::JOB_TOKEN,
            "main",
        )
        .unwrap();
        let out = run_with(&r.work, &args(), &azure).unwrap();
        assert_eq!(out.merged_pr, Some(7));
        assert!(out.recovered);
        let tagged = sh(
            &r.work,
            &[
                "ls-remote",
                r.origin.to_str().unwrap(),
                "refs/tags/@d/web@v1.0.1^{}",
            ],
        );
        assert!(tagged.starts_with(&r.head), "{tagged}");
        assert!(
            seen.lock()
                .unwrap()
                .iter()
                .any(|s| s.path.contains("searchCriteria.status=completed")),
        );
    }

    #[test]
    fn github_prerelease_and_draft_flags() {
        let r = repo(false);
        let mut a = github();
        a.draft = true;
        let forge = FakeForge {
            merged: merged(&r),
            ..Default::default()
        };
        run_with(&r.work, &a, &forge).unwrap();
        assert!(forge.published.borrow()[0].draft);

        let mut a = github();
        a.no_github_release = true;
        let r = repo(false);
        let forge = FakeForge {
            merged: merged(&r),
            ..Default::default()
        };
        run_with(&r.work, &a, &forge).unwrap();
        assert!(forge.published.borrow().is_empty());
    }

    #[test]
    fn tracked_edits_in_the_checkout_stay_out_and_stay_put() {
        let r = repo(true);
        std::fs::write(r.work.join("apps/admin/notes.txt"), "local").unwrap();
        sh(&r.work, &["add", "apps/admin/notes.txt"]);
        sh(&r.work, &["commit", "-q", "-m", "notes"]);
        std::fs::write(r.work.join("apps/admin/notes.txt"), "edited locally").unwrap();
        run_with(&r.work, &args(), &FakeForge::default()).unwrap();
        sh(&r.work, &["fetch", "-q", "origin"]);
        let on_branch = sh(
            &r.work,
            &[
                "show",
                &format!("origin/{VERSION_BRANCH}:apps/admin/notes.txt"),
            ],
        );
        assert_eq!(on_branch, "local");
        assert_eq!(
            std::fs::read_to_string(r.work.join("apps/admin/notes.txt")).unwrap(),
            "edited locally"
        );
    }

    #[test]
    fn a_failed_bump_leaves_the_checkout_alone() {
        let r = repo(true);
        let toml = std::fs::read_to_string(r.work.join("changesetter.toml")).unwrap();
        std::fs::write(
            r.work.join("changesetter.toml"),
            format!("{toml}[hooks]\npost_bump = [\"false\"]\n"),
        )
        .unwrap();
        sh(&r.work, &["commit", "-q", "-am", "failing hook"]);
        let err = run_with(&r.work, &args(), &FakeForge::default()).unwrap_err();
        assert!(err.to_string().contains("post-bump hook failed"), "{err}");
        assert_eq!(sh(&r.work, &["rev-parse", "--abbrev-ref", "HEAD"]), "main");
        assert_eq!(sh(&r.work, &["status", "--porcelain"]), "");
        assert!(!remote_refs(&r).contains(VERSION_BRANCH));
        assert_eq!(sh(&r.work, &["worktree", "list"]).lines().count(), 1);
    }

    fn commit_config(r: &Repo, extra: &str, files: &[(&str, &str)]) {
        let path = r.work.join("changesetter.toml");
        let config = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, format!("{config}{extra}")).unwrap();
        for (file, text) in files {
            std::fs::write(r.work.join(file), text).unwrap();
        }
        sh(&r.work, &["add", "-A"]);
        sh(&r.work, &["commit", "-q", "-m", "template"]);
    }

    #[test]
    fn a_broken_template_fails_before_anything_is_pushed() {
        let r = repo(true);
        commit_config(&r, "[version_pr]\ntemplate = \"{{ nope }}\"\n", &[]);
        let forge = FakeForge::default();
        let err = run_with(&r.work, &args(), &forge).unwrap_err();
        assert!(format!("{err:#}").contains("undefined"), "{err:#}");
        assert!(!remote_refs(&r).contains(VERSION_BRANCH));
        assert!(
            !forge
                .calls
                .borrow()
                .iter()
                .any(|c| c == "open" || c.starts_with("create")),
            "{:?}",
            forge.calls.borrow()
        );
    }

    #[test]
    fn an_empty_template_file_fails_before_anything_is_pushed() {
        let r = repo(true);
        commit_config(
            &r,
            "[version_pr]\ntemplate_file = \"pr.md.j2\"\n",
            &[("pr.md.j2", "\n")],
        );
        let forge = FakeForge::default();
        let err = run_with(&r.work, &args(), &forge).unwrap_err();
        assert!(format!("{err:#}").contains("pr.md.j2 is empty"), "{err:#}");
        assert!(!remote_refs(&r).contains(VERSION_BRANCH));
    }

    #[test]
    fn a_template_file_from_the_commit_writes_the_body_with_pr_numbers() {
        let r = repo(true);
        commit_config(
            &r,
            "[version_pr]\ntemplate_file = \"pr.md.j2\"\n",
            &[(
                "pr.md.j2",
                "{% for r in releases %}{{ r.name }}={{ r.prs|map('string')|join(',') }};{% endfor %}",
            )],
        );
        let forge = FakeForge::default();
        run_with(&r.work, &args(), &forge).unwrap();
        let body = &forge.bodies.borrow()[0];
        assert_eq!(body, "@d/admin=;@d/ui=7;@d/web=;");
    }

    /// The template and a changeset for `@d/admin`, committed as "template":
    /// a squash merge whose message names no pull request.
    fn commit_prs_template(r: &Repo) {
        commit_config(
            r,
            "[version_pr]\ntemplate_file = \"pr.md.j2\"\n",
            &[
                (
                    "pr.md.j2",
                    "{% for r in releases %}{{ r.name }}={{ r.prs|map('string')|join(',') }};{% endfor %}",
                ),
                (
                    ".changeset/admin.md",
                    "---\n\"@d/admin\": patch\n---\n\nFixed the login.\n",
                ),
            ],
        );
    }

    #[test]
    fn the_forge_names_the_pull_request_a_commit_message_leaves_out() {
        let r = repo(true);
        commit_prs_template(&r);
        let forge = FakeForge {
            merged_as: Some(42),
            ..FakeForge::default()
        };
        run_with(&r.work, &args(), &forge).unwrap();
        assert_eq!(forge.bodies.borrow()[0], "@d/admin=42;@d/ui=7;@d/web=;");
        let asked: Vec<String> = forge
            .calls
            .borrow()
            .iter()
            .filter(|c| c.starts_with("prs_merged_as"))
            .cloned()
            .collect();
        assert_eq!(asked, ["prs_merged_as 1"]);
    }

    fn commit_work_items_template(r: &Repo) {
        commit_config(
            r,
            "[version_pr]\ntemplate_file = \"pr.md.j2\"\n",
            &[
                (
                    "pr.md.j2",
                    "{% for r in releases %}{{ r.name }}={% for e in r.entries %}{{ e.work_items|map(attribute='id')|join(',') }}{% endfor %};{% endfor %}",
                ),
                (
                    ".changeset/admin.md",
                    "---\n\"@d/admin\": patch\n---\n\nFixed the login.\n",
                ),
            ],
        );
    }

    #[test]
    fn each_pull_request_adds_the_work_items_the_forge_links_to_it() {
        let r = repo(true);
        commit_work_items_template(&r);
        sh(
            &r.work,
            &["commit", "--amend", "-q", "-m", "Fixed the login AB#55"],
        );
        let forge = FakeForge {
            merged_as: Some(42),
            work_items: [(42, [100, 101].into()), (7, [200].into())].into(),
            ..FakeForge::default()
        };
        run_with(&r.work, &args(), &forge).unwrap();
        assert_eq!(
            forge.bodies.borrow()[0],
            "@d/admin=55,100,101;@d/ui=200;@d/web=;"
        );
        let asked: Vec<String> = forge
            .calls
            .borrow()
            .iter()
            .filter(|c| c.starts_with("work_items_of"))
            .cloned()
            .collect();
        assert_eq!(asked, ["work_items_of [7, 42]"]);
    }

    #[test]
    fn a_failed_work_item_lookup_still_opens_the_version_pr() {
        let r = repo(true);
        commit_work_items_template(&r);
        let forge = FakeForge {
            merged_as: Some(42),
            fail_work_items: true,
            ..FakeForge::default()
        };
        run_with(&r.work, &args(), &forge).unwrap();
        assert_eq!(forge.bodies.borrow()[0], "@d/admin=;@d/ui=;@d/web=;");
    }

    #[test]
    fn a_failed_work_item_lookup_keeps_those_the_commit_message_names() {
        let r = repo(true);
        commit_work_items_template(&r);
        sh(
            &r.work,
            &["commit", "--amend", "-q", "-m", "Fixed the login AB#55"],
        );
        let forge = FakeForge {
            merged_as: Some(42),
            fail_work_items: true,
            ..FakeForge::default()
        };
        run_with(&r.work, &args(), &forge).unwrap();
        assert_eq!(forge.bodies.borrow()[0], "@d/admin=55;@d/ui=;@d/web=;");
    }

    #[test]
    fn a_failed_pull_request_lookup_still_opens_the_version_pr() {
        let r = repo(true);
        commit_prs_template(&r);
        let forge = FakeForge {
            fail_merged_as: true,
            ..FakeForge::default()
        };
        run_with(&r.work, &args(), &forge).unwrap();
        assert_eq!(forge.bodies.borrow()[0], "@d/admin=;@d/ui=7;@d/web=;");
    }

    /// One changeset naming `@d/ui` and `@d/web`, which depends on it, with
    /// `extra` added to the config.
    fn shared_changeset(extra: &str) -> (Repo, FakeForge) {
        let r = repo(false);
        commit_config(
            &r,
            extra,
            &[(
                ".changeset/shared.md",
                "---\n\"@d/ui\": patch\n\"@d/web\": patch\n---\n\nEvery app reports its version.\n",
            )],
        );
        let forge = FakeForge::default();
        run_with(&r.work, &args(), &forge).unwrap();
        (r, forge)
    }

    #[test]
    fn the_version_pr_leaves_out_the_dependency_list_the_changelog_keeps() {
        let (r, forge) = shared_changeset("");
        let body = forge.bodies.borrow()[0].clone();
        assert!(
            body.contains(
                "## @d/ui 0.1.1 → 0.1.2, @d/web 1.0.1 → 1.0.2\n\nEvery app reports its version."
            ),
            "{body}"
        );
        assert!(!body.contains("Updated dependencies"), "{body}");
        sh(&r.work, &["fetch", "-q", "origin", VERSION_BRANCH]);
        let changelog = sh(&r.work, &["show", "FETCH_HEAD:CHANGELOG.md"]);
        assert!(
            changelog.contains(
                "Every app reports its version.\n\n#### Updated dependencies\n\n- @d/ui@0.1.2"
            ),
            "{changelog}"
        );
    }

    #[test]
    fn a_changelog_template_also_writes_the_version_pr_text_without_the_list() {
        let (r, forge) = shared_changeset(
            "[changelog]\ntemplate = \"{% for e in entries %}- {{ e.summary }}\\n{% endfor %}\"\n",
        );
        let body = forge.bodies.borrow()[0].clone();
        assert!(
            body.contains(
                "## @d/ui 0.1.1 → 0.1.2, @d/web 1.0.1 → 1.0.2\n\n- Every app reports its version."
            ),
            "{body}"
        );
        assert!(!body.contains("Updated dependencies"), "{body}");
        sh(&r.work, &["fetch", "-q", "origin", VERSION_BRANCH]);
        let changelog = sh(&r.work, &["show", "FETCH_HEAD:CHANGELOG.md"]);
        assert!(changelog.contains("Updated dependencies"), "{changelog}");
    }

    #[test]
    fn a_template_lays_out_releases_from_their_entries() {
        let (_r, forge) = shared_changeset(
            "[version_pr]\ntemplate = '''{% for r in releases if not r.carried_along %}{{ r.name }}:{% for e in r.entries if not e.dependency_list %}{{ e.text }} ({{ e.author }}, {{ e.bump }}){% endfor %};{% endfor %}'''\n",
        );
        assert_eq!(
            forge.bodies.borrow()[0],
            "@d/ui:Every app reports its version. (T, patch);@d/web:Every app reports its version. (T, patch);"
        );
    }

    #[test]
    fn the_docs_entry_layout_example_renders_each_section_once() {
        let docs = include_str!("../../docs/content/docs/version-pr-description.mdx")
            .replace("\r\n", "\n");
        let start = docs
            .find("```jinja\n{% for d in details %}")
            .expect("the docs example")
            + "```jinja\n".len();
        let example = &docs[start..start + docs[start..].find("```").unwrap()];
        let (_r, forge) = shared_changeset(&format!("[version_pr]\ntemplate = '''{example}'''\n"));
        assert_eq!(
            forge.bodies.borrow()[0].trim_start(),
            "## @d/ui 0.1.1 → 0.1.2, @d/web 1.0.1 → 1.0.2\n\n- Every app reports its version."
        );
    }

    #[test]
    fn a_template_that_fails_without_the_dependency_list_keeps_the_full_text() {
        // `@d/web` has its own entry plus the list; rendering it without the
        // list makes `entries[1]` undefined, which must not fail the run.
        let (_r, forge) = shared_changeset(
            "[changelog]\ntemplate = '''{% if release.name == \"@d/web\" %}{{ entries[1].summary }}{% else %}{{ entries[0].summary }}{% endif %}'''\n",
        );
        let body = forge.bodies.borrow()[0].clone();
        assert!(
            body.contains("## @d/web 1.0.1 → 1.0.2\n\nUpdated dependencies"),
            "{body}"
        );
    }

    #[test]
    fn a_template_that_needs_an_entry_still_handles_dependents_bumped_by_cascade() {
        // `@d/web` and `@d/admin` move only because `@d/ui` does, so their
        // text without the dependency list has no entries to index.
        let r = repo(true);
        commit_config(
            &r,
            "[changelog]\ntemplate = \"- {{ (entries|first).summary }}\"\n",
            &[],
        );
        let forge = FakeForge::default();
        run_with(&r.work, &args(), &forge).unwrap();
        let body = forge.bodies.borrow()[0].clone();
        assert!(body.contains("- @d/web 1.0.1 → 1.0.2"), "{body}");
    }

    #[test]
    fn the_changelog_links_name_the_pull_request_the_forge_found() {
        let r = repo(true);
        commit_config(
            &r,
            "[changelog]\nlinks = true\ngroup = true\n",
            &[(
                ".changeset/admin.md",
                "---\n\"@d/admin\": patch\n---\n\nFixed the login.\n",
            )],
        );
        let forge = FakeForge {
            merged_as: Some(42),
            ..FakeForge::default()
        };
        run_with(&r.work, &args(), &forge).unwrap();
        sh(&r.work, &["fetch", "-q", "origin", VERSION_BRANCH]);
        let changelog = sh(&r.work, &["show", "FETCH_HEAD:CHANGELOG.md"]);
        assert!(
            changelog.contains("- Fixed the login. (#42, "),
            "{changelog}"
        );
    }

    #[test]
    fn the_sections_preset_without_links_asks_the_forge_nothing() {
        let r = repo(true);
        commit_config(
            &r,
            "",
            &[(
                ".changeset/admin.md",
                "---\n\"@d/admin\": patch\n---\n\nFixed the login.\n",
            )],
        );
        let forge = FakeForge {
            merged_as: Some(42),
            ..FakeForge::default()
        };
        run_with(&r.work, &args(), &forge).unwrap();
        assert!(
            !forge
                .calls
                .borrow()
                .iter()
                .any(|c| c.starts_with("prs_merged_as")),
            "{:?}",
            forge.calls.borrow()
        );
    }

    #[test]
    fn print_context_shows_the_template_input_without_pushing() {
        let r = repo(true);
        let ctx = context_json(&r.work, Provider::Azure).unwrap();
        assert_eq!(ctx["forge"], "azure_devops");
        assert_eq!(ctx["limit"], 4000);
        let ui = ctx["releases"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["name"] == "@d/ui")
            .unwrap();
        assert_eq!(ui["path"], "packages/ui");
        assert_eq!(ui["prs"], serde_json::json!([7]));
        assert_eq!(ctx["details"][0]["names"], serde_json::json!(["@d/ui"]));
        assert_eq!(ctx["omitted"], serde_json::json!([]));
        assert!(!remote_refs(&r).contains(VERSION_BRANCH));
        assert_eq!(sh(&r.work, &["status", "--porcelain"]), "");
    }

    #[test]
    fn a_shallow_clone_warns_when_the_template_lists_pull_requests() {
        let r = repo(true);
        let shallow = r._tmp.path().join("shallow-warn");
        sh(
            r._tmp.path(),
            &[
                "clone",
                "-q",
                "--depth",
                "1",
                &format!("file://{}", r.origin.display()),
                shallow.to_str().unwrap(),
            ],
        );
        assert!(shallow_warning(&shallow, true).unwrap().is_some());
        assert!(shallow_warning(&shallow, false).unwrap().is_none());
        assert!(shallow_warning(&r.work, true).unwrap().is_none());
    }

    #[test]
    fn print_context_works_before_the_template_file_exists() {
        let r = repo(true);
        commit_config(&r, "[version_pr]\ntemplate_file = \"pr.md.j2\"\n", &[]);
        let ctx = context_json(&r.work, Provider::Azure).unwrap();
        assert_eq!(ctx["forge"], "azure_devops");
    }

    #[test]
    fn a_broken_changelog_template_fails_before_anything_is_pushed() {
        let r = repo(true);
        commit_config(&r, "[changelog]\ntemplate = \"{% for %}\"\n", &[]);
        let forge = FakeForge::default();
        let err = run_with(&r.work, &args(), &forge).unwrap_err();
        assert!(
            format!("{err:#}").contains("changelog template:1"),
            "{err:#}"
        );
        assert!(!remote_refs(&r).contains(VERSION_BRANCH));
        assert!(
            !forge
                .calls
                .borrow()
                .iter()
                .any(|c| c == "open" || c.starts_with("create")),
            "{:?}",
            forge.calls.borrow()
        );
    }

    #[test]
    fn print_context_shows_the_templated_changelog() {
        let r = repo(true);
        commit_config(
            &r,
            "[changelog]\ntemplate_file = \"changelog.md.j2\"\n",
            &[(
                "changelog.md.j2",
                "{{ release.name }} {{ release.tag or 'untagged' }}: {{ entries | map(attribute='pr') | select | join(',') }}",
            )],
        );
        let ctx = context_json(&r.work, Provider::Azure).unwrap();
        let ui = ctx["releases"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["name"] == "@d/ui")
            .unwrap();
        assert_eq!(ui["changelog"], "@d/ui untagged: 7");
        assert!(!remote_refs(&r).contains(VERSION_BRANCH));
    }

    #[test]
    fn a_changeset_only_in_the_working_tree_opens_no_version_pr() {
        let r = repo(false);
        std::fs::write(
            r.work.join(".changeset/local.md"),
            "---\n\"@d/ui\": patch\n---\n\nNot committed.\n",
        )
        .unwrap();
        let forge = FakeForge::default();
        let out = run_with(&r.work, &args(), &forge).unwrap();
        assert!(out.version_pr.is_none());
        assert!(!remote_refs(&r).contains(VERSION_BRANCH));
    }
}
