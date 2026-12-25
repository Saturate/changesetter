use std::path::Path;

use clap::Args;

use crate::changeset::reader;
use crate::config::Config;
use crate::package::detector;
use crate::release::plan;

#[derive(Args)]
pub struct StatusArgs {
    /// Output format (json for CI consumption)
    #[arg(long)]
    pub output: Option<String>,

    /// Instead of pending changesets, list the packages whose version this
    /// commit changed against its first parent, such as a version PR merge.
    /// Needs only the commit and its parent (fetch depth 2).
    #[arg(long, value_name = "REV")]
    pub released_by: Option<String>,
}

pub fn run(args: &StatusArgs) -> anyhow::Result<()> {
    let repo_root = crate::git::find_repo_root()?;
    if let Some(rev) = &args.released_by {
        let report = released_by(&repo_root, rev)?;
        if args.output.as_deref() == Some("json") {
            println!("{}", serde_json::to_string_pretty(&report.to_json())?);
        } else {
            report.print();
        }
        return Ok(());
    }
    if args.output.as_deref() == Some("json") {
        println!(
            "{}",
            serde_json::to_string_pretty(&json_status(&repo_root)?)?
        );
        return Ok(());
    }
    run_in(&repo_root)
}

/// Pending changesets, every package's current version and tag, and what a
/// release would do. CI reads this instead of globbing the changeset dir or
/// guessing tag names, so it follows `changeset_dir` and the tag format.
pub fn json_status(repo_root: &Path) -> anyhow::Result<serde_json::Value> {
    let config = Config::load(repo_root)?;
    let changeset_dir = config.changeset_dir(repo_root);
    let mut changesets = reader::read_changesets(&changeset_dir)?;
    crate::release::origin::annotate(repo_root, config.changeset_dir_relative(), &mut changesets)?;
    let packages = detector::detect_packages(repo_root, &config)?;
    let is_monorepo = packages.len() > 1;

    let package_entries = packages
        .iter()
        .map(|p| {
            let version = p.version.to_string();
            let rel_path = repo_relative(repo_root, &p.path);
            let tag = (!p.awaits_first_release())
                .then(|| {
                    config.tag.tag_for(
                        &p.name,
                        &rel_path,
                        Some(&p.package_type),
                        &version,
                        is_monorepo,
                    )
                })
                .flatten();
            // Same rule and same join the executor uses when it writes
            // changelogs, so the path points at the file it really writes.
            let changelog = if is_monorepo && config.changelog.per_package {
                p.path.join(&config.changelog.file)
            } else {
                repo_root.join(&config.changelog.file)
            };
            let changelog = repo_relative(repo_root, &changelog);
            let tagged = match &tag {
                Some(tag) => crate::git::tag_exists(repo_root, tag)?,
                None => false,
            };
            Ok(serde_json::json!({
                "name": p.name,
                "version": version,
                "path": rel_path,
                "changelog": changelog,
                "tagged": tagged,
                "tag": tag,
            }))
        })
        .collect::<anyhow::Result<Vec<_>>>()?;

    let (releases, none_entries) = if changesets.is_empty()
        && !crate::release::pre::exit_pending(&changeset_dir)
    {
        (Vec::new(), Vec::new())
    } else {
        let pre_state = crate::release::pre::read_pre_state(&changeset_dir);
        let release_plan = plan::assemble(&changesets, &packages, &config, pre_state.as_ref());
        plan::check(repo_root, &release_plan, &changesets, &packages, &config)?;
        let releases = release_plan
                .releases
                .iter()
                .map(|r| {
                    let version = r.version.to_string();
                    let rel_path = repo_relative(repo_root, &r.path);
                    serde_json::json!({
                        "name": r.name,
                        "previous_version": r.previous_version.to_string(),
                        "version": version,
                        "bump": r.bump.to_string(),
                        "tag": config.tag.tag_for(&r.name, &rel_path, r.package_type.as_ref(), &version, is_monorepo),
                        "entries": r.entries.iter().map(|e| e.to_json()).collect::<Vec<_>>(),
                    })
                })
                .collect();
        let none_entries = release_plan
            .none_entries
            .iter()
            .map(|n| n.to_json())
            .collect();
        (releases, none_entries)
    };

    let pending: Vec<_> = changesets
        .iter()
        .filter_map(|c| c.filename.clone())
        .collect();

    Ok(serde_json::json!({
        "pending": pending,
        "tag_annotated": config.release.tag_annotated,
        "packages": package_entries,
        "releases": releases,
        "none_entries": none_entries,
    }))
}

/// A package whose version a commit changed.
#[derive(Debug, PartialEq, Eq)]
pub struct Released {
    pub name: String,
    pub path: String,
    /// `None` for a package the commit added.
    pub previous_version: Option<String>,
    pub version: String,
    /// `None` for a package in `[tag] skip`.
    pub tag: Option<String>,
}

pub struct ReleasedBy {
    pub commit: String,
    pub parent: String,
    pub released: Vec<Released>,
}

impl ReleasedBy {
    pub fn to_json(&self) -> serde_json::Value {
        let released: Vec<_> = self
            .released
            .iter()
            .map(|r| {
                serde_json::json!({
                    "name": r.name,
                    "path": r.path,
                    "previous_version": r.previous_version,
                    "version": r.version,
                    "tag": r.tag,
                })
            })
            .collect();
        serde_json::json!({
            "commit": self.commit,
            "parent": self.parent,
            "released": released,
        })
    }

    fn print(&self) {
        if self.released.is_empty() {
            println!("{} changes no package version", self.commit);
            return;
        }
        println!("Released by {}:", self.commit);
        for r in &self.released {
            let from = r.previous_version.as_deref().unwrap_or("new");
            let tag = r.tag.as_deref().unwrap_or("no tag");
            println!("  {} {from} -> {} ({tag})", r.name, r.version);
        }
    }
}

/// The packages whose version `rev` changed against its first parent. Tags
/// don't matter here, so the answer is the same before and after the
/// release pipeline tags the commit. Both sides are read with the config at
/// that side, and the tag name with the config at `rev`.
pub fn released_by(repo_root: &Path, rev: &str) -> anyhow::Result<ReleasedBy> {
    let after = crate::cli::tag::packages_at(repo_root, rev)?;
    let parent_rev = format!("{}^1", after.commit);
    if crate::git::run_git(
        repo_root,
        &[
            "rev-parse",
            "--verify",
            "-q",
            &format!("{parent_rev}^{{commit}}"),
        ],
    )?
    .is_none()
    {
        anyhow::bail!(
            "the parent of {} isn't in this repository; it's a root commit, or the checkout is too shallow (fetch depth 2 or more)",
            after.commit
        );
    }
    let before = crate::cli::tag::packages_at(repo_root, &parent_rev)?;
    let old: std::collections::BTreeMap<&str, &str> = before
        .packages
        .iter()
        .map(|p| (p.name.as_str(), p.version.as_str()))
        .collect();
    let is_monorepo = after.packages.len() > 1;
    let released = after
        .packages
        .iter()
        .filter(|p| old.get(p.name.as_str()) != Some(&p.version.as_str()))
        .map(|p| Released {
            name: p.name.clone(),
            path: p.path.clone(),
            previous_version: old.get(p.name.as_str()).map(|v| (*v).to_string()),
            version: p.version.clone(),
            tag: (!p.awaits_first_release)
                .then(|| {
                    after.config.tag.tag_for(
                        &p.name,
                        &p.path,
                        Some(&p.package_type),
                        &p.version,
                        is_monorepo,
                    )
                })
                .flatten(),
        })
        .collect();
    Ok(ReleasedBy {
        commit: after.commit,
        parent: before.commit,
        released,
    })
}

pub fn run_in(repo_root: &Path) -> anyhow::Result<()> {
    let config = Config::load(repo_root)?;
    let changeset_dir = config.changeset_dir(repo_root);
    let changesets = reader::read_changesets(&changeset_dir)?;

    if changesets.is_empty() && !crate::release::pre::exit_pending(&changeset_dir) {
        println!("No pending changesets");
        return Ok(());
    }

    let packages = detector::detect_packages(repo_root, &config)?;
    let pre_state = crate::release::pre::read_pre_state(&changeset_dir);
    let release_plan = plan::assemble(&changesets, &packages, &config, pre_state.as_ref());
    plan::check(repo_root, &release_plan, &changesets, &packages, &config)?;

    for cs in &changesets {
        let file = cs.filename.as_deref().unwrap_or("changeset");
        crate::changelog::generator::warn_fenced_boundaries(&format!("{file}.md"), &cs.body);
    }
    for warning in release_plan.warnings() {
        eprintln!("{warning}");
    }

    println!("{} changeset(s) pending\n", changesets.len());

    if !release_plan.releases.is_empty() {
        println!("Releases:");
        for r in &release_plan.releases {
            // The release action pastes this into the version PR body, so a
            // nameless release must not leave a stray space.
            let label = if r.name.is_empty() {
                String::default()
            } else {
                format!("{} ", r.name)
            };
            println!(
                "  {label}{} -> {} ({})",
                r.previous_version, r.version, r.bump
            );
        }
    }

    if !release_plan.none_entries.is_empty() {
        println!("\nInternal (no version change):");
        for n in &release_plan.none_entries {
            println!("  {}", n.title);
        }
    }

    Ok(())
}

// "." rather than "" for the root, so `"$path/CHANGELOG.md"` in a shell
// stays relative, and `/` on every platform so the JSON reads the same.
// `..` is kept (a package can live next to the repo), and a path that isn't
// below the repo stays absolute rather than being mangled into a relative one.
pub(crate) fn repo_relative(repo_root: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(repo_root).unwrap_or(path);
    if rel.has_root() {
        return rel.to_string_lossy().replace('\\', "/");
    }
    let parts: Vec<String> = rel
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(p) => Some(p.to_string_lossy().into_owned()),
            std::path::Component::ParentDir => Some("..".to_string()),
            _ => None,
        })
        .collect();
    if parts.is_empty() {
        ".".to_string()
    } else {
        parts.join("/")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
        Command::new("git")
            .args(["config", "tag.gpgsign", "false"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"testpkg\"\nversion = \"1.0.0\"\n",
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

    #[test]
    fn status_no_changesets() {
        let dir = setup_repo();
        let result = run_in(dir.path());
        assert!(result.is_ok());
    }

    #[test]
    fn status_with_changesets() {
        let dir = setup_repo();
        let changeset_dir = dir.path().join(".changeset");
        std::fs::create_dir_all(&changeset_dir).unwrap();
        std::fs::write(
            changeset_dir.join("test.md"),
            "---\ntestpkg: minor\n---\n\n#### New feature\n",
        )
        .unwrap();

        let result = run_in(dir.path());
        assert!(result.is_ok());
    }

    #[test]
    fn json_without_changesets() {
        let dir = setup_repo();
        let status = json_status(dir.path()).unwrap();
        assert_eq!(status["pending"], serde_json::json!([]));
        assert_eq!(status["releases"], serde_json::json!([]));
        assert_eq!(
            status["packages"],
            serde_json::json!([{
                "name": "testpkg",
                "version": "1.0.0",
                "path": ".",
                "changelog": "CHANGELOG.md",
                "tag": "v1.0.0",
                "tagged": false,
            }])
        );
    }

    #[test]
    fn json_with_changesets_and_tag() {
        let dir = setup_repo();
        Command::new("git")
            .args(["tag", "v1.0.0"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        let nested = dir.path().join(".changeset/team");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(
            nested.join("test.md"),
            "---\ntestpkg: minor\n---\n\n#### New feature\n",
        )
        .unwrap();
        std::fs::write(dir.path().join(".changeset/README.md"), "# Changesets\n").unwrap();

        let status = json_status(dir.path()).unwrap();
        assert_eq!(status["pending"], serde_json::json!(["team/test"]));
        assert_eq!(status["packages"][0]["tagged"].as_bool(), Some(true));
        assert_eq!(
            status["releases"],
            serde_json::json!([{
                "name": "testpkg",
                "previous_version": "1.0.0",
                "version": "1.1.0",
                "bump": "minor",
                "tag": "v1.1.0",
                "entries": [{
                    "id": "team/test",
                    "bump": "minor",
                    "type": "feat",
                    "scope": null,
                    "group": null,
                    "skip": false,
                    "summary": "New feature",
                    // Not committed yet, so git can't say where it came from.
                    "commit": null,
                    "author": null,
                    "pr": null, "work_items": null, "from": null,
                }],
            }])
        );
    }

    fn write(dir: &Path, rel: &str, content: &str) {
        let path = dir.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    // The action trusts these tags to match what `release` creates, so check
    // the monorepo, custom format and ignore paths against the real thing.
    #[test]
    fn json_tags_match_release_in_a_monorepo() {
        let dir = setup_repo();
        std::fs::remove_file(dir.path().join("Cargo.toml")).unwrap();
        write(
            dir.path(),
            "package.json",
            r#"{"name":"root","private":true,"workspaces":["packages/*"]}"#,
        );
        for (name, version) in [("a", "1.0.0"), ("b", "2.0.0"), ("c", "0.1.0")] {
            write(
                dir.path(),
                &format!("packages/{name}/package.json"),
                &format!(r#"{{"name":"@s/{name}","version":"{version}"}}"#),
            );
        }
        write(
            dir.path(),
            "changesetter.toml",
            "ignore = [\"@s/c\"]\n\n[tag]\nformat = \"{name}-{version}\"\n\n[changelog]\nper_package = true\n",
        );
        write(
            dir.path(),
            ".changeset/x.md",
            "---\n\"@s/a\": minor\n\"@s/b\": patch\n---\n\nChange.\n",
        );
        Command::new("git")
            .args(["add", "-A"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        Command::new("git")
            .args(["commit", "-q", "-m", "monorepo"])
            .current_dir(dir.path())
            .output()
            .unwrap();

        let status = json_status(dir.path()).unwrap();
        let packages = status["packages"].as_array().unwrap();
        let a = packages.iter().find(|p| p["name"] == "@s/a").unwrap();
        assert_eq!(a["tag"], "@s/a-1.0.0");
        assert_eq!(a["path"], "packages/a");
        assert_eq!(a["changelog"], "packages/a/CHANGELOG.md");
        assert!(packages.iter().all(|p| p["name"] != "@s/c"));

        let mut status_tags: Vec<String> = status["releases"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["tag"].as_str().unwrap().to_string())
            .collect();
        status_tags.sort();

        let result = crate::release::executor::execute_version(
            dir.path(),
            &crate::release::executor::ExecuteOptions {
                dry_run: true,
                no_commit: true,
                snapshot: None,
                origins: false,
                check_tags: false,
                pr_lookup: None,
            },
        )
        .unwrap();
        let mut release_tags: Vec<String> = result
            .plan
            .releases
            .iter()
            .map(|r| {
                result.config.tag.format_tag(
                    &r.name,
                    ".",
                    None,
                    &r.version.to_string(),
                    result.is_monorepo,
                )
            })
            .collect();
        release_tags.sort();

        assert_eq!(status_tags, release_tags);
        assert_eq!(status_tags, ["@s/a-1.1.0", "@s/b-2.0.1"]);
    }

    #[test]
    fn json_keeps_pre_release_versions() {
        let dir = setup_repo();
        write(
            dir.path(),
            ".changeset/pre.json",
            r#"{"mode":"pre","tag":"rc"}"#,
        );
        write(
            dir.path(),
            ".changeset/x.md",
            "---\ntestpkg: minor\n---\n\nChange.\n",
        );

        let status = json_status(dir.path()).unwrap();
        assert_eq!(status["releases"][0]["version"], "1.1.0-rc.0");
        assert_eq!(status["releases"][0]["tag"], "v1.1.0-rc.0");
    }

    // A custom format short-circuits `is_monorepo` in format_tag, so the
    // default monorepo format needs its own check.
    #[test]
    fn json_has_no_tag_for_tag_skip_packages() {
        let dir = setup_repo();
        std::fs::remove_file(dir.path().join("Cargo.toml")).unwrap();
        write(
            dir.path(),
            "changesetter.toml",
            "[tag]\nskip = [\"@s/a\"]\n",
        );
        write(
            dir.path(),
            "packages/a/package.json",
            r#"{"name":"@s/a","version":"1.0.0"}"#,
        );
        write(
            dir.path(),
            "packages/b/package.json",
            r#"{"name":"@s/b","version":"2.0.0"}"#,
        );
        write(
            dir.path(),
            ".changeset/x.md",
            "---\n\"@s/a\": minor\n---\n\nChange.\n",
        );
        Command::new("git")
            .args(["add", "-A"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        Command::new("git")
            .args(["commit", "-q", "-m", "monorepo"])
            .current_dir(dir.path())
            .output()
            .unwrap();

        let status = json_status(dir.path()).unwrap();
        let packages = status["packages"].as_array().unwrap();
        let a = packages.iter().find(|p| p["name"] == "@s/a").unwrap();
        let b = packages.iter().find(|p| p["name"] == "@s/b").unwrap();
        assert!(a["tag"].is_null());
        assert_eq!(a["tagged"], false);
        assert_eq!(b["tag"], "@s/b@v2.0.0");
        assert!(status["releases"][0]["tag"].is_null());
    }

    #[test]
    fn json_uses_the_default_monorepo_tag_format() {
        let dir = setup_repo();
        std::fs::remove_file(dir.path().join("Cargo.toml")).unwrap();
        write(
            dir.path(),
            "package.json",
            r#"{"name":"root","private":true,"workspaces":["packages/*"]}"#,
        );
        write(
            dir.path(),
            "packages/a/package.json",
            r#"{"name":"@s/a","version":"1.0.0"}"#,
        );
        write(
            dir.path(),
            "packages/b/package.json",
            r#"{"name":"@s/b","version":"2.0.0"}"#,
        );
        write(
            dir.path(),
            ".changeset/x.md",
            "---\n\"@s/a\": minor\n---\n\nChange.\n",
        );
        // Package detection reads `git ls-files`.
        Command::new("git")
            .args(["add", "-A"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        Command::new("git")
            .args(["commit", "-q", "-m", "monorepo"])
            .current_dir(dir.path())
            .output()
            .unwrap();

        let status = json_status(dir.path()).unwrap();
        let a = status["packages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == "@s/a")
            .unwrap();
        assert_eq!(a["tag"], "@s/a@v1.0.0");
        assert_eq!(a["changelog"], "CHANGELOG.md");
        assert_eq!(status["releases"][0]["tag"], "@s/a@v1.1.0");
        assert_eq!(status["tag_annotated"].as_bool(), Some(true));
    }

    #[test]
    fn repo_relative_paths() {
        let root = Path::new("/repo");
        assert_eq!(repo_relative(root, Path::new("/repo")), ".");
        assert_eq!(
            repo_relative(root, Path::new("/repo/./CHANGELOG.md")),
            "CHANGELOG.md"
        );
        assert_eq!(
            repo_relative(root, Path::new("/repo/packages/a")),
            "packages/a"
        );
        assert_eq!(repo_relative(root, Path::new("/repo/../sib")), "../sib");
        assert_eq!(
            repo_relative(root, Path::new("/elsewhere/x")),
            "/elsewhere/x"
        );
    }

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

    fn write_npm(dir: &Path, rel: &str, name: &str, version: &str) {
        std::fs::create_dir_all(dir.join(rel)).unwrap();
        std::fs::write(
            dir.join(rel).join("package.json"),
            format!(r#"{{"name":"{name}","version":"{version}"}}"#),
        )
        .unwrap();
    }

    /// A pnpm-style workspace with a versionless root; the head commit bumps
    /// one app and one skipped package and adds a new app.
    fn workspace() -> (tempfile::TempDir, String, String) {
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
        std::fs::write(p.join("package.json"), r#"{"private":true}"#).unwrap();
        std::fs::write(
            p.join("changesetter.toml"),
            "[tag]\nskip = [\"packages/*\"]\n",
        )
        .unwrap();
        write_npm(p, "apps/web", "@d/web", "1.0.0");
        write_npm(p, "apps/admin", "@d/admin", "2.0.0");
        write_npm(p, "packages/ui", "@d/ui", "0.1.0");
        git(p, &["add", "-A"]);
        git(p, &["commit", "-q", "-m", "base"]);
        let base = git(p, &["rev-parse", "HEAD"]);
        write_npm(p, "apps/web", "@d/web", "1.1.0");
        write_npm(p, "packages/ui", "@d/ui", "0.2.0");
        write_npm(p, "apps/new", "@d/new", "0.1.0");
        git(p, &["add", "-A"]);
        git(p, &["commit", "-q", "-m", "version packages"]);
        let head = git(p, &["rev-parse", "HEAD"]);
        (dir, base, head)
    }

    #[test]
    fn released_by_lists_version_changes_against_the_first_parent() {
        let (dir, base, head) = workspace();
        let report = released_by(dir.path(), "HEAD").unwrap();
        assert_eq!(
            report.to_json(),
            serde_json::json!({
                "commit": head,
                "parent": base,
                "released": [
                    {"name": "@d/new", "path": "apps/new", "previous_version": null, "version": "0.1.0", "tag": "@d/new@v0.1.0"},
                    {"name": "@d/ui", "path": "packages/ui", "previous_version": "0.1.0", "version": "0.2.0", "tag": null},
                    {"name": "@d/web", "path": "apps/web", "previous_version": "1.0.0", "version": "1.1.0", "tag": "@d/web@v1.1.0"},
                ],
            })
        );

        // Tags don't change the answer, and worktrees are cleaned up.
        git(dir.path(), &["tag", "@d/web@v1.1.0"]);
        assert_eq!(released_by(dir.path(), &head).unwrap().released.len(), 3);
        assert!(released_by(dir.path(), &base).is_err());
        assert_eq!(git(dir.path(), &["worktree", "list"]).lines().count(), 1);
    }

    #[test]
    fn released_by_works_on_a_depth_2_clone_and_explains_depth_1() {
        let (dir, _, _) = workspace();
        let url = format!("file://{}", dir.path().display());
        for (depth, ok) in [("2", true), ("1", false)] {
            let clone = tempfile::tempdir().unwrap();
            let target = clone.path().join("c");
            let out = Command::new("git")
                .args(["clone", "-q", "--depth", depth, &url])
                .arg(&target)
                .output()
                .unwrap();
            assert!(out.status.success());
            let result = released_by(&target, "HEAD");
            if ok {
                assert_eq!(result.unwrap().released.len(), 3);
            } else {
                let err = result.err().unwrap().to_string();
                assert!(err.contains("fetch depth 2"), "{err}");
            }
        }
    }

    #[test]
    fn released_by_a_commit_without_version_changes_is_empty() {
        let (dir, _, _) = workspace();
        std::fs::write(dir.path().join("README.md"), "x").unwrap();
        git(dir.path(), &["add", "-A"]);
        git(dir.path(), &["commit", "-q", "-m", "docs"]);
        assert!(released_by(dir.path(), "HEAD").unwrap().released.is_empty());
    }
}
