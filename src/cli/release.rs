use std::path::Path;

use clap::Args;

use crate::release::executor::{self, ExecuteOptions, ExecuteResult};

#[derive(Args)]
pub struct ReleaseArgs {
    /// Show what would happen without modifying anything
    #[arg(long)]
    pub dry_run: bool,

    /// Make changes but don't commit or tag
    #[arg(long)]
    pub no_commit: bool,

    /// Output format (json for GitHub Action consumption)
    #[arg(long)]
    pub output: Option<String>,
}

pub fn run(args: &ReleaseArgs) -> anyhow::Result<()> {
    let repo_root = crate::git::find_repo_root()?;
    run_in(&repo_root, args)
}

pub fn run_in(repo_root: &Path, args: &ReleaseArgs) -> anyhow::Result<()> {
    let opts = ExecuteOptions {
        dry_run: args.dry_run,
        no_commit: args.no_commit,
        snapshot: None,
        origins: args.output.as_deref() == Some("json"),
        check_tags: true,
        pr_lookup: None,
    };

    let result = executor::execute_version(repo_root, &opts)?;

    // Tools reading `--output json` get JSON even when nothing is released, so
    // they never have to tell an empty stdout from a failure.
    if !result.plan.releases.is_empty() && !args.dry_run && !args.no_commit {
        create_tags(repo_root, &result)?;
    }

    if result.plan.releases.is_empty() && result.plan.none_entries.is_empty() && !args.dry_run {
        warn_untagged_head(repo_root);
    }

    if args.output.as_deref() == Some("json") {
        print_json_output(repo_root, &result)?;
    }

    Ok(())
}

/// A release that committed its versions but stopped before tagging leaves
/// nothing for a rerun to do, so say what is missing instead of reporting a
/// clean run. Only the last commit is checked: older untagged versions are
/// usually deliberate. A shallow clone, or one without any tags, is skipped:
/// its tags were usually never fetched, so every release would look untagged.
fn warn_untagged_head(repo_root: &Path) {
    let shallow = crate::git::run_git(repo_root, &["rev-parse", "--is-shallow-repository"]);
    if !matches!(shallow, Ok(Some(ref out)) if out.trim() == "false") {
        return;
    }
    let any_tag = crate::git::run_git(repo_root, &["for-each-ref", "--count=1", "refs/tags"]);
    if !matches!(any_tag, Ok(Some(ref out)) if !out.trim().is_empty()) {
        return;
    }
    let Ok(missing) = crate::cli::tag::missing_since(repo_root, "HEAD^") else {
        return;
    };
    if !missing.is_empty() {
        eprintln!(
            "warning: the last commit changed versions that have no local tag: {}. Run `changesetter tag --since HEAD^` to create them.",
            missing.join(", ")
        );
    }
}

fn release_tag(
    repo_root: &Path,
    result: &ExecuteResult,
    release: &crate::release::plan::PlannedRelease,
) -> Option<String> {
    executor::release_tag(repo_root, &result.config, result.is_monorepo, release)
}

fn create_tags(repo_root: &Path, result: &ExecuteResult) -> anyhow::Result<()> {
    let mut planned = Vec::new();
    for release in &result.plan.releases {
        match release_tag(repo_root, result, release) {
            Some(tag) => planned.push((tag, release)),
            None => eprintln!(
                "Not tagging {}@{} ([tag] skip)",
                release.name, release.version
            ),
        }
    }

    for (i, (tag, release)) in planned.iter().enumerate() {
        let message = if result.config.release.tag_annotated {
            Some(release.changelog.as_str())
        } else {
            None
        };

        // The version commit is already made and the changesets are gone, so
        // a rerun finds nothing to release. `tag` picks up from here.
        if let Err(e) = crate::git::git_tag(repo_root, tag, message) {
            let missing: Vec<&str> = planned[i..].iter().map(|(t, _)| t.as_str()).collect();
            anyhow::bail!(
                "{}\nThe version commit is in place, but these tags were not created: {}. Fix the cause, then run `changesetter tag --since HEAD^` to create them. In CI the commit was never pushed, so once the cause is fixed, rerunning the job is enough.",
                format!("{e:#}").trim_end(),
                missing.join(", ")
            );
        }
        eprintln!("Tagged {tag}");
    }

    Ok(())
}

fn print_json_output(repo_root: &Path, result: &ExecuteResult) -> anyhow::Result<()> {
    let releases: Vec<serde_json::Value> = result
        .plan
        .releases
        .iter()
        .map(|r| {
            let tag = release_tag(repo_root, result, r);
            serde_json::json!({
                "name": r.name,
                "version": r.version.to_string(),
                "previous_version": r.previous_version.to_string(),
                "bump": r.bump.to_string(),
                "tag": tag,
                "changelog": r.changelog,
                "changesets": r.changesets,
                "entries": r.entries.iter().map(|e| e.to_json()).collect::<Vec<_>>(),
            })
        })
        .collect();

    let none_entries: Vec<serde_json::Value> = result
        .plan
        .none_entries
        .iter()
        .map(|n| n.to_json())
        .collect();

    let output = serde_json::json!({
        "releases": releases,
        "none_entries": none_entries,
    });

    println!("{}", serde_json::to_string_pretty(&output)?);
    Ok(())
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
            "[package]\nname = \"testpkg\"\nversion = \"1.0.0\"\nedition = \"2024\"\n",
        )
        .unwrap();
        let changeset_dir = dir.path().join(".changeset");
        std::fs::create_dir_all(&changeset_dir).unwrap();
        std::fs::write(
            changeset_dir.join("test.md"),
            "---\ntestpkg: minor\n---\n\n#### New feature\n",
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
    fn release_creates_tag() {
        let dir = setup_repo();
        let args = ReleaseArgs {
            dry_run: false,
            no_commit: false,
            output: None,
        };
        run_in(dir.path(), &args).unwrap();

        let output = Command::new("git")
            .args(["tag", "-l"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        let tags = String::from_utf8_lossy(&output.stdout);
        assert!(tags.contains("v1.1.0"), "tags: {tags}");
    }

    #[test]
    fn release_dry_run_no_tag() {
        let dir = setup_repo();
        let args = ReleaseArgs {
            dry_run: true,
            no_commit: false,
            output: None,
        };
        run_in(dir.path(), &args).unwrap();

        let output = Command::new("git")
            .args(["tag", "-l"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        let tags = String::from_utf8_lossy(&output.stdout);
        assert!(tags.trim().is_empty());
    }

    #[test]
    fn release_no_commit_no_tag() {
        let dir = setup_repo();
        let args = ReleaseArgs {
            dry_run: false,
            no_commit: true,
            output: None,
        };
        run_in(dir.path(), &args).unwrap();

        let output = Command::new("git")
            .args(["tag", "-l"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        let tags = String::from_utf8_lossy(&output.stdout);
        assert!(tags.trim().is_empty());
    }

    fn two_package_repo(names: [&str; 2], config: &str) -> tempfile::TempDir {
        let dir = setup_repo();
        let p = dir.path();
        std::fs::remove_file(p.join("Cargo.toml")).unwrap();
        for name in names {
            let rel = format!("packages/{}", name.replace('.', "-"));
            std::fs::create_dir_all(p.join(&rel)).unwrap();
            std::fs::write(
                p.join(&rel).join("package.json"),
                format!(r#"{{"name":"{name}","version":"1.0.0"}}"#),
            )
            .unwrap();
        }
        std::fs::write(
            p.join(".changeset/test.md"),
            format!(
                "---\n\"{}\": patch\n\"{}\": patch\n---\n\nFix\n",
                names[0], names[1]
            ),
        )
        .unwrap();
        std::fs::write(p.join("changesetter.toml"), config).unwrap();
        git(p, &["add", "-A"]);
        git(p, &["commit", "-q", "-m", "pkgs"]);
        dir
    }

    fn git(repo: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(args)
            .current_dir(repo)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn release(repo: &Path) -> anyhow::Result<()> {
        run_in(
            repo,
            &ReleaseArgs {
                dry_run: false,
                no_commit: false,
                output: None,
            },
        )
    }

    #[test]
    fn an_existing_tag_stops_the_release_before_anything_is_written() {
        let dir = two_package_repo(["@s/api", "@s/ui"], "");
        let p = dir.path();
        git(p, &["tag", "@s/ui@v1.0.1"]);
        let head = git(p, &["rev-parse", "HEAD"]);

        let err = release(p).unwrap_err().to_string();

        assert!(
            err.contains("@s/ui@v1.0.1") && err.contains("Nothing was changed"),
            "{err}"
        );
        assert_eq!(git(p, &["rev-parse", "HEAD"]), head);
        assert_eq!(git(p, &["status", "--porcelain"]), "");
        assert_eq!(git(p, &["tag", "-l"]), "@s/ui@v1.0.1");
    }

    #[test]
    fn releases_sharing_a_tag_stop_the_release_before_anything_is_written() {
        let dir = two_package_repo(["@s/api", "@s/ui"], "[tag]\nformat = \"v{version}\"\n");
        let p = dir.path();
        let head = git(p, &["rev-parse", "HEAD"]);

        let err = release(p).unwrap_err().to_string();

        assert!(err.contains("v1.0.1 (@s/api, @s/ui)"), "{err}");
        assert_eq!(git(p, &["rev-parse", "HEAD"]), head);
        assert_eq!(git(p, &["status", "--porcelain"]), "");
        assert_eq!(git(p, &["tag", "-l"]), "");
    }

    #[test]
    fn a_tag_name_git_rejects_stops_the_release_before_anything_is_written() {
        let dir = two_package_repo(["a", "b..c"], "");
        let p = dir.path();
        let head = git(p, &["rev-parse", "HEAD"]);

        let err = release(p).unwrap_err().to_string();

        assert!(
            err.contains("Not a valid git tag name: b..c@v1.0.1"),
            "{err}"
        );

        let dash = two_package_repo(["-a", "b"], "");
        let err = release(dash.path()).unwrap_err().to_string();
        assert!(err.contains("Not a valid git tag name: -a@v1.0.1"), "{err}");
        assert_eq!(git(dash.path(), &["status", "--porcelain"]), "");
        assert_eq!(git(p, &["rev-parse", "HEAD"]), head);
        assert_eq!(git(p, &["status", "--porcelain"]), "");
    }

    #[test]
    fn a_tag_blocked_by_an_existing_tag_path_stops_the_release() {
        let dir = two_package_repo(["api", "ui"], "[tag]\nformat = \"{name}/v{version}\"\n");
        let p = dir.path();
        git(p, &["tag", "ui"]);
        let head = git(p, &["rev-parse", "HEAD"]);

        let err = release(p).unwrap_err().to_string();

        assert!(err.contains("ui (blocks ui/v1.0.1)"), "{err}");
        assert_eq!(git(p, &["rev-parse", "HEAD"]), head);
        assert_eq!(git(p, &["status", "--porcelain"]), "");
    }

    #[test]
    fn lightweight_tags_are_created_when_git_signs_tags() {
        let dir = two_package_repo(["a", "b"], "[release]\ntag_annotated = false\n");
        let p = dir.path();
        git(p, &["config", "tag.gpgsign", "true"]);

        release(p).unwrap();

        assert_eq!(git(p, &["tag", "-l"]), "a@v1.0.1\nb@v1.0.1");
    }

    #[test]
    fn a_failed_tag_names_the_tags_left_to_create() {
        // A stale lock file: the tag passes the pre-check, then `git tag`
        // fails after the version commit and the first tag.
        let dir = two_package_repo(["a", "b"], "");
        let p = dir.path();
        std::fs::create_dir_all(p.join(".git/refs/tags")).unwrap();
        std::fs::write(p.join(".git/refs/tags/b@v1.0.1.lock"), "").unwrap();

        let err = format!("{:#}", release(p).unwrap_err());

        assert!(
            err.contains("these tags were not created: b@v1.0.1"),
            "{err}"
        );
        assert!(!err.contains("\n\nThe version commit"), "{err}");
        assert_eq!(git(p, &["tag", "-l"]), "a@v1.0.1");
        assert_eq!(
            crate::cli::tag::missing_since(p, "HEAD^").unwrap(),
            vec!["b@v1.0.1".to_string()]
        );
    }

    #[test]
    fn the_release_commit_includes_godot_projects() {
        let dir = setup_repo();
        let p = dir.path();
        std::fs::remove_file(p.join("Cargo.toml")).unwrap();
        std::fs::write(
            p.join("project.godot"),
            "[application]\nconfig/name=\"game\"\nconfig/version=\"1.0.0\"\n",
        )
        .unwrap();
        std::fs::write(
            p.join(".changeset/test.md"),
            "---\ngame: patch\n---\n\nFix\n",
        )
        .unwrap();
        git(p, &["add", "-A"]);
        git(p, &["commit", "-q", "-m", "godot"]);

        release(p).unwrap();

        assert_eq!(git(p, &["status", "--porcelain"]), "");
        assert!(git(p, &["show", "HEAD:project.godot"]).contains("1.0.1"));
    }

    fn go_repo(modules: &[(&str, &str, Option<&str>)], config: &str) -> tempfile::TempDir {
        let dir = setup_repo();
        let p = dir.path();
        std::fs::remove_file(p.join("Cargo.toml")).unwrap();
        std::fs::write(p.join("changesetter.toml"), config).unwrap();
        for (path, module, version) in modules {
            let module_dir = p.join(path);
            std::fs::create_dir_all(&module_dir).unwrap();
            std::fs::write(module_dir.join("go.mod"), format!("module {module}\n")).unwrap();
            if let Some(version) = version {
                std::fs::write(module_dir.join("VERSION"), version).unwrap();
            }
        }
        dir
    }

    fn release_changeset(p: &Path, frontmatter: &str) {
        std::fs::write(
            p.join(".changeset/test.md"),
            format!("---\n{frontmatter}\n---\n\nChange\n"),
        )
        .unwrap();
        git(p, &["add", "-A"]);
        git(p, &["commit", "-q", "-m", "change"]);
        release(p).unwrap();
        assert_eq!(git(p, &["status", "--porcelain"]), "");
    }

    #[test]
    fn go_modules_are_released_with_tags_the_go_command_reads() {
        let dir = go_repo(
            &[
                (".", "example.com/repo", Some("1.0.0\n")),
                (
                    "services/api",
                    "example.com/repo/services/api",
                    Some("v0.3.0\n"),
                ),
            ],
            "",
        );
        let p = dir.path();
        release_changeset(p, "repo: minor\napi: patch");

        assert_eq!(git(p, &["tag", "-l"]), "services/api/v0.3.1\nv1.1.0");
        assert_eq!(git(p, &["show", "HEAD:VERSION"]), "1.1.0");
        assert_eq!(git(p, &["show", "HEAD:services/api/VERSION"]), "v0.3.1");
    }

    #[test]
    fn the_first_release_of_a_configured_go_module_commits_a_new_version_file() {
        let dir = go_repo(
            &[(".", "example.com/repo", None)],
            "[[package]]\nname = \"repo\"\npath = \".\"\ntype = \"go\"\n",
        );
        let p = dir.path();
        release_changeset(p, "repo: minor");

        assert_eq!(git(p, &["tag", "-l"]), "v0.1.0");
        assert_eq!(git(p, &["show", "HEAD:VERSION"]), "0.1.0");
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_version_file_stops_the_release_before_anything_is_written() {
        let dir = go_repo(&[("svc", "example.com/svc", None)], "");
        let p = dir.path();
        std::fs::write(p.join("VERSION"), "1.0.0\n").unwrap();
        std::os::unix::fs::symlink("../VERSION", p.join("svc/VERSION")).unwrap();
        std::fs::write(
            p.join(".changeset/test.md"),
            "---\nsvc: minor\n---\n\nChange\n",
        )
        .unwrap();
        git(p, &["add", "-A"]);
        git(p, &["commit", "-q", "-m", "change"]);

        let err = format!("{:#}", release(p).unwrap_err());

        assert!(err.contains("is a symlink"), "{err}");
        assert_eq!(git(p, &["status", "--porcelain"]), "");
        assert_eq!(git(p, &["tag", "-l"]), "");
    }

    #[test]
    fn a_snapshot_name_a_version_file_cannot_hold_changes_nothing() {
        let dir = go_repo(&[("svc", "example.com/svc", Some("1.0.0\n"))], "");
        let p = dir.path();
        std::fs::write(
            p.join("package.json"),
            r#"{"name":"app","version":"1.0.0"}"#,
        )
        .unwrap();
        std::fs::write(
            p.join(".changeset/test.md"),
            "---\napp: minor\nsvc: minor\n---\n\nChange\n",
        )
        .unwrap();
        git(p, &["add", "-A"]);
        git(p, &["commit", "-q", "-m", "change"]);

        let snapshot = |name: &str| {
            executor::execute_version(
                p,
                &ExecuteOptions {
                    dry_run: false,
                    no_commit: false,
                    snapshot: Some(name.to_string()),
                    origins: false,
                    check_tags: false,
                    pr_lookup: None,
                },
            )
        };
        assert!(snapshot("pr_12").is_err());
        assert_eq!(git(p, &["status", "--porcelain"]), "");
        assert!(snapshot("pr-12").is_ok());
        assert!(
            std::fs::read_to_string(p.join("svc/VERSION"))
                .unwrap()
                .starts_with("0.0.0-pr-12-")
        );
    }

    #[test]
    fn a_go_module_whose_version_file_is_missing_gets_no_tag() {
        let dir = go_repo(
            &[(".", "example.com/repo", None)],
            "[[package]]\nname = \"repo\"\npath = \".\"\ntype = \"go\"\n",
        );
        let p = dir.path();
        std::fs::create_dir_all(p.join("VERSION")).unwrap();
        std::fs::write(p.join("VERSION/version.go"), "package version\n").unwrap();
        git(p, &["add", "-A"]);
        git(p, &["commit", "-q", "-m", "change"]);

        assert!(
            crate::cli::tag::missing_since(p, "HEAD^")
                .unwrap()
                .is_empty()
        );
        let config = crate::config::Config::load(p).unwrap();
        let packages = crate::package::detector::detect_packages(p, &config).unwrap();
        assert_eq!(packages.len(), 1);
        assert!(crate::cli::tag::candidates(p, &config, &packages, None, false).is_empty());
    }

    #[test]
    fn a_version_file_git_ignores_stops_the_release_before_anything_is_written() {
        let dir = go_repo(
            &[(".", "example.com/repo", None)],
            "[[package]]\nname = \"repo\"\npath = \".\"\ntype = \"go\"\n",
        );
        let p = dir.path();
        std::fs::write(p.join(".gitignore"), "VERSION\n").unwrap();
        std::fs::write(
            p.join(".changeset/test.md"),
            "---\nrepo: minor\n---\n\nChange\n",
        )
        .unwrap();
        git(p, &["add", "-A"]);
        git(p, &["commit", "-q", "-m", "change"]);

        let err = format!("{:#}", release(p).unwrap_err());

        assert!(err.contains("VERSION is ignored by git"), "{err}");
        assert!(!p.join("VERSION").exists());
    }

    #[test]
    fn a_version_file_git_tracks_in_lowercase_stops_the_release_until_git_mv() {
        let dir = go_repo(
            &[("svc", "example.com/svc", None)],
            "[[package]]\nname = \"svc\"\npath = \"svc\"\ntype = \"go\"\n",
        );
        let p = dir.path();
        std::fs::write(p.join("svc/version"), "1.0.0\n").unwrap();
        std::fs::write(
            p.join(".changeset/test.md"),
            "---\nsvc: minor\n---\n\nChange\n",
        )
        .unwrap();
        git(p, &["add", "-A"]);
        git(p, &["commit", "-q", "-m", "change"]);
        git(p, &["config", "core.ignorecase", "true"]);
        std::fs::rename(p.join("svc/version"), p.join("svc/VERSION")).unwrap();

        let err = format!("{:#}", release(p).unwrap_err());
        assert!(
            err.contains(r#"git mv "svc/version" "svc/VERSION""#),
            "{err}"
        );
        assert_eq!(git(p, &["tag", "-l"]), "");
        assert_eq!(
            std::fs::read_to_string(p.join("svc/VERSION")).unwrap(),
            "1.0.0\n"
        );

        git(p, &["rm", "-q", "--cached", "svc/version"]);
        git(p, &["add", "svc/VERSION"]);
        git(p, &["commit", "-q", "-m", "rename"]);
        release(p).unwrap();
        assert_eq!(git(p, &["show", "svc/v1.1.0:svc/VERSION"]), "1.1.0");
    }

    #[test]
    fn a_version_file_git_did_not_stage_is_never_tagged() {
        let dir = go_repo(&[("svc", "example.com/svc", Some("1.0.0\n"))], "");
        let p = dir.path();
        std::fs::write(
            p.join(".changeset/test.md"),
            "---\nsvc: minor\n---\n\nChange\n",
        )
        .unwrap();
        git(p, &["add", "-A"]);
        git(p, &["commit", "-q", "-m", "change"]);
        git(p, &["update-index", "--assume-unchanged", "svc/VERSION"]);
        let head = git(p, &["rev-parse", "HEAD"]);

        let err = format!("{:#}", release(p).unwrap_err());

        assert!(err.contains("didn't stage version 1.1.0"), "{err}");
        assert_eq!(git(p, &["rev-parse", "HEAD"]), head);
        assert_eq!(git(p, &["tag", "-l"]), "");
        assert!(p.join(".changeset/test.md").exists());
    }

    #[test]
    fn a_version_git_did_not_stage_is_never_tagged_for_any_package_type() {
        for (manifest, content) in [
            (
                "Cargo.toml",
                "[package]\nname = \"pkg\"\nversion = \"1.0.0\"\nedition = \"2024\"\n",
            ),
            (
                "package.json",
                "{\n  \"name\": \"pkg\",\n  \"version\": \"1.0.0\"\n}\n",
            ),
            (
                "pyproject.toml",
                "[project]\nname = \"pkg\"\nversion = \"1.0.0\"\n",
            ),
            ("Chart.yaml", "apiVersion: v2\nname: pkg\nversion: 1.0.0\n"),
            (
                "pkg.csproj",
                "<Project>\n  <PropertyGroup>\n    <Version>1.0.0</Version>\n  </PropertyGroup>\n</Project>\n",
            ),
            (
                "project.godot",
                "[application]\n\nconfig/name=\"pkg\"\nconfig/version=\"1.0.0\"\n",
            ),
        ] {
            let dir = setup_repo();
            let p = dir.path();
            std::fs::remove_file(p.join("Cargo.toml")).unwrap();
            std::fs::create_dir_all(p.join("app")).unwrap();
            let file = format!("app/{manifest}");
            std::fs::write(p.join(&file), content).unwrap();
            std::fs::write(
                p.join(".changeset/test.md"),
                "---\npkg: minor\n---\n\nChange\n",
            )
            .unwrap();
            git(p, &["add", "-A"]);
            git(p, &["commit", "-q", "-m", "change"]);
            git(p, &["update-index", "--assume-unchanged", &file]);
            let head = git(p, &["rev-parse", "HEAD"]);

            let err = format!("{:#}", release(p).unwrap_err());

            assert!(
                err.contains(&format!("didn't stage version 1.1.0 in {file}")),
                "{manifest}: {err}"
            );
            assert_eq!(git(p, &["rev-parse", "HEAD"]), head, "{manifest}");
            assert_eq!(git(p, &["tag", "-l"]), "", "{manifest}");
            assert!(p.join(".changeset/test.md").exists(), "{manifest}");

            git(p, &["update-index", "--no-assume-unchanged", &file]);
            git(p, &["checkout", "-q", "--", "."]);
            release(p).unwrap();
            let tag = git(p, &["tag", "-l"]);
            assert!(
                git(p, &["show", &format!("{tag}:{file}")]).contains("1.1.0"),
                "{manifest}: {tag}"
            );
        }
    }

    #[test]
    fn a_configured_path_in_another_case_than_git_never_tags_the_old_version() {
        let dir = setup_repo();
        let p = dir.path();
        std::fs::remove_file(p.join("Cargo.toml")).unwrap();
        std::fs::create_dir_all(p.join("app")).unwrap();
        if !p.join("App").exists() {
            return;
        }
        std::fs::write(
            p.join("app/Cargo.toml"),
            "[package]\nname = \"pkg\"\nversion = \"1.0.0\"\nedition = \"2024\"\n",
        )
        .unwrap();
        std::fs::write(
            p.join("changesetter.toml"),
            "[[package]]\nname = \"svc\"\npath = \"App\"\ntype = \"cargo\"\n",
        )
        .unwrap();
        std::fs::write(
            p.join(".changeset/test.md"),
            "---\nsvc: minor\n---\n\nChange\n",
        )
        .unwrap();
        git(p, &["add", "-A"]);
        git(p, &["commit", "-q", "-m", "change"]);

        let err = format!("{:#}", release(p).unwrap_err());

        assert!(err.contains("didn't stage version 1.1.0"), "{err}");
        assert_eq!(git(p, &["tag", "-l"]), "");
        assert_eq!(git(p, &["status", "--porcelain"]), "");
    }

    fn npm_repo_with_change() -> tempfile::TempDir {
        let dir = setup_repo();
        let p = dir.path();
        std::fs::remove_file(p.join("Cargo.toml")).unwrap();
        std::fs::create_dir_all(p.join("app")).unwrap();
        std::fs::write(
            p.join("app/package.json"),
            "{\n  \"name\": \"pkg\",\n  \"version\": \"1.0.0\"\n}\n",
        )
        .unwrap();
        std::fs::write(
            p.join(".changeset/test.md"),
            "---\npkg: minor\n---\n\nChange\n",
        )
        .unwrap();
        dir
    }

    #[test]
    fn a_manifest_behind_a_git_filter_is_released() {
        let dir = npm_repo_with_change();
        let p = dir.path();
        git(p, &["config", "filter.rot.clean", "tr a-z b-za"]);
        git(p, &["config", "filter.rot.smudge", "tr b-za a-z"]);
        std::fs::write(p.join(".gitattributes"), "package.json filter=rot\n").unwrap();
        git(p, &["add", "-A"]);
        git(p, &["commit", "-q", "-m", "change"]);

        release(p).unwrap();

        let tag = git(p, &["tag", "-l"]);
        let committed = git(p, &["show", &format!("{tag}:app/package.json")]);
        assert!(committed.contains("\"wfstjpo\": \"1.1.0\""), "{committed}");
    }

    #[test]
    fn a_directory_in_another_case_on_disk_than_in_git_is_released() {
        let dir = npm_repo_with_change();
        let p = dir.path();
        if !p.join("App").exists() {
            return;
        }
        std::fs::write(p.join(".gitignore"), "package.json\n").unwrap();
        git(p, &["add", "-A"]);
        git(p, &["add", "-f", "app/package.json"]);
        git(p, &["commit", "-q", "-m", "change"]);
        std::fs::rename(p.join("app"), p.join("App")).unwrap();
        assert_eq!(git(p, &["status", "--porcelain"]), "");

        release(p).unwrap();

        let tag = git(p, &["tag", "-l"]);
        assert!(git(p, &["show", &format!("{tag}:app/package.json")]).contains("1.1.0"));
    }

    #[cfg(unix)]
    #[test]
    fn a_manifest_symlinked_to_an_ignored_file_is_refused_before_it_is_written() {
        let dir = npm_repo_with_change();
        let p = dir.path();
        std::fs::create_dir_all(p.join("shared")).unwrap();
        std::fs::rename(p.join("app/package.json"), p.join("shared/package.json")).unwrap();
        std::os::unix::fs::symlink("../shared/package.json", p.join("app/package.json")).unwrap();
        std::fs::write(p.join(".gitignore"), "shared/\n").unwrap();
        git(p, &["add", "-A"]);
        git(p, &["commit", "-q", "-m", "change"]);

        let err = format!("{:#}", release(p).unwrap_err());

        assert!(
            err.contains("shared/package.json is ignored by git"),
            "{err}"
        );
        let kept = std::fs::read_to_string(p.join("shared/package.json")).unwrap();
        assert!(kept.contains("1.0.0"), "{kept}");
        assert_eq!(git(p, &["tag", "-l"]), "");
    }

    #[cfg(unix)]
    #[test]
    fn a_manifest_symlinked_out_of_the_repo_is_refused_before_it_is_written() {
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("package.json");
        let dir = npm_repo_with_change();
        let p = dir.path();
        std::fs::copy(p.join("app/package.json"), &target).unwrap();
        std::fs::remove_file(p.join("app/package.json")).unwrap();
        std::os::unix::fs::symlink(&target, p.join("app/package.json")).unwrap();
        git(p, &["add", "-A"]);
        git(p, &["commit", "-q", "-m", "change"]);

        let err = format!("{:#}", release(p).unwrap_err());

        assert!(err.contains("stored outside the repository"), "{err}");
        let kept = std::fs::read_to_string(&target).unwrap();
        assert!(kept.contains("1.0.0"), "{kept}");
        assert_eq!(git(p, &["tag", "-l"]), "");
    }

    #[test]
    fn a_removed_version_file_is_not_reported_as_a_missing_tag() {
        let dir = go_repo(
            &[("svc", "example.com/svc", Some("1.0.0\n"))],
            "[[package]]\nname = \"svc\"\npath = \"svc\"\ntype = \"go\"\n",
        );
        let p = dir.path();
        git(p, &["add", "-A"]);
        git(p, &["commit", "-q", "-m", "add"]);
        git(p, &["rm", "-q", "svc/VERSION"]);
        git(p, &["commit", "-q", "-m", "remove"]);

        assert!(
            crate::cli::tag::missing_since(p, "HEAD^")
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn a_configured_version_file_is_released_like_any_package() {
        let dir = go_repo(
            &[("lib", "example.com/lib", Some("1.0.0\n"))],
            "[[package]]\nname = \"image\"\npath = \"image\"\ntype = \"version-file\"\n",
        );
        let p = dir.path();
        std::fs::create_dir_all(p.join("image")).unwrap();
        std::fs::write(p.join("image/VERSION"), "2.0.0\n").unwrap();
        release_changeset(p, "image: minor");

        assert_eq!(git(p, &["tag", "-l"]), "image@v2.1.0");
        assert_eq!(git(p, &["show", "HEAD:image/VERSION"]), "2.1.0");
    }

    #[test]
    fn an_ignored_version_file_beside_another_manifest_does_not_stop_the_release() {
        let dir = setup_repo();
        let p = dir.path();
        std::fs::write(p.join(".gitignore"), "VERSION\n").unwrap();
        std::fs::write(p.join("VERSION"), "build 7\n").unwrap();
        release_changeset(p, "default: patch");
    }

    #[test]
    fn a_workspace_lockfile_above_the_released_package_is_in_the_release_commit() {
        for (lockfile, hook_dir) in [("Cargo.lock", "."), ("packages/pnpm-lock.yaml", "packages")] {
            let name = Path::new(lockfile).file_name().unwrap().to_str().unwrap();
            let config =
                format!("[hooks]\npost_bump = [\"cd {hook_dir} && echo bumped > {name}\"]\n");
            let dir = two_package_repo(["@s/api", "@s/ui"], &config);
            let p = dir.path();
            std::fs::write(p.join(lockfile), "old\n").unwrap();
            git(p, &["add", "-A"]);
            git(p, &["commit", "-q", "-m", "lock"]);

            release(p).unwrap();

            assert_eq!(git(p, &["status", "--porcelain"]), "", "{lockfile}");
            assert_eq!(git(p, &["show", &format!("HEAD:{lockfile}")]), "bumped");
        }
    }

    #[test]
    fn a_workspace_lockfile_above_a_package_with_only_a_moved_range_is_in_the_release_commit() {
        let dir = two_package_repo(
            ["@s/api", "@s/ui"],
            "[hooks]\npost_bump = [\"echo bumped > examples/yarn.lock\"]\n",
        );
        let p = dir.path();
        std::fs::create_dir_all(p.join("examples/x")).unwrap();
        std::fs::write(
            p.join("examples/x/package.json"),
            r#"{"name":"x","version":"1.0.0","devDependencies":{"@s/ui":"^1.0.0"}}"#,
        )
        .unwrap();
        std::fs::write(p.join("examples/yarn.lock"), "old\n").unwrap();
        std::fs::write(
            p.join(".changeset/test.md"),
            "---\n\"@s/ui\": major\n---\n\nBreak\n",
        )
        .unwrap();
        git(p, &["add", "-A"]);
        git(p, &["commit", "-q", "-m", "example"]);

        release(p).unwrap();

        assert_eq!(git(p, &["status", "--porcelain"]), "");
        let example = git(p, &["show", "HEAD:examples/x/package.json"]);
        assert!(example.contains("^2.0.0"), "{example}");
        assert!(example.contains(r#""version":"1.0.0""#), "{example}");
        assert_eq!(git(p, &["show", "HEAD:examples/yarn.lock"]), "bumped");
    }

    #[test]
    fn a_directory_named_like_a_glob_stages_only_itself() {
        let dir = two_package_repo(
            ["@s/api", "@s/ui"],
            "[hooks]\npost_bump = [\"echo bumped > 'g[a]/yarn.lock'; echo stray > ga/yarn.lock\"]\n",
        );
        let p = dir.path();
        for path in ["g[a]/pkg", "ga"] {
            std::fs::create_dir_all(p.join(path)).unwrap();
        }
        std::fs::write(
            p.join("g[a]/pkg/package.json"),
            r#"{"name":"globby","version":"1.0.0"}"#,
        )
        .unwrap();
        for path in ["g[a]/yarn.lock", "ga/yarn.lock"] {
            std::fs::write(p.join(path), "old\n").unwrap();
        }
        std::fs::write(
            p.join(".changeset/test.md"),
            "---\nglobby: patch\n---\n\nFix\n",
        )
        .unwrap();
        git(p, &["add", "-A"]);
        git(p, &["commit", "-q", "-m", "globby"]);

        release(p).unwrap();

        assert_eq!(git(p, &["show", "HEAD:g[a]/yarn.lock"]), "bumped");
        assert_eq!(git(p, &["show", "HEAD:ga/yarn.lock"]), "old");
    }

    #[test]
    fn a_gitignored_workspace_lockfile_does_not_stop_the_release() {
        let dir = two_package_repo(
            ["@s/api", "@s/ui"],
            "[hooks]\npost_bump = [\"echo bumped > Cargo.lock\"]\n",
        );
        let p = dir.path();
        std::fs::write(p.join(".gitignore"), "Cargo.lock\n").unwrap();
        git(p, &["add", "-A"]);
        git(p, &["commit", "-q", "-m", "ignore"]);

        release(p).unwrap();

        assert_eq!(git(p, &["ls-files", "Cargo.lock"]), "");
    }

    #[test]
    fn dry_run_and_no_commit_check_tags_too() {
        let dir = two_package_repo(["@s/api", "@s/ui"], "");
        let p = dir.path();
        git(p, &["tag", "@s/ui@v1.0.1"]);
        for (dry_run, no_commit) in [(true, false), (false, true)] {
            let err = run_in(
                p,
                &ReleaseArgs {
                    dry_run,
                    no_commit,
                    output: None,
                },
            )
            .unwrap_err()
            .to_string();
            assert!(err.contains("Tag already exists: @s/ui@v1.0.1"), "{err}");
            assert_eq!(git(p, &["status", "--porcelain"]), "");
        }
    }

    #[test]
    fn missing_since_ignores_new_and_renamed_packages() {
        let dir = two_package_repo(["@s/api", "@s/ui"], "");
        let p = dir.path();
        release(p).unwrap();

        std::fs::create_dir_all(p.join("packages/new")).unwrap();
        std::fs::write(
            p.join("packages/new/package.json"),
            r#"{"name":"@s/new","version":"0.1.0"}"#,
        )
        .unwrap();
        std::fs::write(
            p.join("packages/@s/ui/package.json"),
            r#"{"name":"@s/ui2","version":"1.0.1"}"#,
        )
        .unwrap();
        git(p, &["add", "-A"]);
        git(p, &["commit", "-q", "-m", "add and rename"]);

        assert!(
            crate::cli::tag::missing_since(p, "HEAD^")
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn missing_since_skips_commits_without_manifest_changes() {
        let dir = two_package_repo(["@s/api", "@s/ui"], "");
        let p = dir.path();
        release(p).unwrap();
        git(p, &["tag", "-d", "@s/ui@v1.0.1"]);
        std::fs::write(p.join("notes.txt"), "x").unwrap();
        git(p, &["add", "-A"]);
        git(p, &["commit", "-q", "-m", "notes"]);

        assert!(
            crate::cli::tag::missing_since(p, "HEAD^")
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn missing_since_lists_only_untagged_versions_from_the_last_commit() {
        let dir = two_package_repo(["@s/api", "@s/ui"], "");
        let p = dir.path();
        release(p).unwrap();
        assert!(
            crate::cli::tag::missing_since(p, "HEAD^")
                .unwrap()
                .is_empty()
        );

        git(p, &["tag", "-d", "@s/ui@v1.0.1"]);
        assert_eq!(
            crate::cli::tag::missing_since(p, "HEAD^").unwrap(),
            vec!["@s/ui@v1.0.1".to_string()]
        );
        // A rerun has nothing to release and only warns.
        release(p).unwrap();
    }

    #[test]
    fn release_skips_tags_for_tag_skip_packages() {
        let dir = setup_repo();
        let p = dir.path();
        std::fs::remove_file(p.join("Cargo.toml")).unwrap();
        for (rel, name) in [("apps/web", "@s/web"), ("packages/ui", "@s/ui")] {
            std::fs::create_dir_all(p.join(rel)).unwrap();
            std::fs::write(
                p.join(rel).join("package.json"),
                format!(r#"{{"name":"{name}","version":"1.0.0"}}"#),
            )
            .unwrap();
        }
        std::fs::write(
            p.join(".changeset/test.md"),
            "---\n\"@s/web\": patch\n\"@s/ui\": patch\n---\n\nFix\n",
        )
        .unwrap();
        std::fs::write(
            p.join("changesetter.toml"),
            "[tag]\nskip = [\"packages/*\"]\n",
        )
        .unwrap();
        for args in [vec!["add", "-A"], vec!["commit", "-q", "-m", "pkgs"]] {
            Command::new("git")
                .args(&args)
                .current_dir(p)
                .output()
                .unwrap();
        }

        let args = ReleaseArgs {
            dry_run: false,
            no_commit: false,
            output: None,
        };
        run_in(p, &args).unwrap();

        let output = Command::new("git")
            .args(["tag", "-l"])
            .current_dir(p)
            .output()
            .unwrap();
        let tags = String::from_utf8_lossy(&output.stdout);
        assert_eq!(tags.trim(), "@s/web@v1.0.1");
        let ui = std::fs::read_to_string(p.join("packages/ui/package.json")).unwrap();
        assert!(ui.contains("1.0.1"), "{ui}");
    }
}
