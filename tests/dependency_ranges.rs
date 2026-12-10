use std::path::Path;
use std::process::Command;

use changesetter::cli::pre::{PreArgs, PreCommand};
use changesetter::cli::release::ReleaseArgs;
use changesetter::package::adapter::Adapter;
use changesetter::package::cargo::CargoAdapter;
use changesetter::package::npm::NpmAdapter;
use changesetter::package::types::Version;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

fn repo(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q", "-b", "main"]);
    git(dir.path(), &["config", "user.email", "test@test.com"]);
    git(dir.path(), &["config", "user.name", "Test"]);
    git(dir.path(), &["config", "commit.gpgsign", "false"]);
    for (path, content) in files {
        let full = dir.path().join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, content).unwrap();
    }
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-q", "-m", "init"]);
    dir
}

fn changeset(dir: &Path, name: &str, frontmatter: &str) {
    let path = dir.join(".changeset").join(format!("{name}.md"));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, format!("---\n{frontmatter}\n---\n\n{name}\n")).unwrap();
}

fn release(dir: &Path, no_commit: bool) -> anyhow::Result<()> {
    changesetter::cli::release::run_in(
        dir,
        &ReleaseArgs {
            dry_run: false,
            no_commit,
            output: None,
        },
    )
}

fn read(dir: &Path, path: &str) -> String {
    std::fs::read_to_string(dir.join(path)).unwrap()
}

fn npm_version(dir: &Path, path: &str) -> String {
    NpmAdapter
        .read_version(&dir.join(path))
        .unwrap()
        .to_string()
}

fn json(dir: &Path, path: &str) -> serde_json::Value {
    serde_json::from_str(&read(dir, path)).unwrap()
}

fn cargo_metadata(dir: &Path) -> std::process::Output {
    Command::new(env!("CARGO"))
        .args(["metadata", "--offline", "--format-version", "1"])
        .current_dir(dir)
        .output()
        .unwrap()
}

const LIB: &str = "";

fn cargo_workspace() -> tempfile::TempDir {
    repo(&[
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"a\", \"b\", \"c\", \"d\"]\nresolver = \"2\"\n\n[workspace.dependencies]\n# shared\na = { path = \"a\", version = \"1.0.0\" } # pinned\n",
        ),
        (
            "a/Cargo.toml",
            "[package]\nname = \"a\"\nversion = \"1.0.0\"\nedition = \"2021\"\n",
        ),
        ("a/src/lib.rs", LIB),
        (
            "b/Cargo.toml",
            "[package]\nname = \"b\"\nversion = \"1.0.0\"\nedition = \"2021\"\n\n[dependencies]\na = { workspace = true }\n",
        ),
        ("b/src/lib.rs", LIB),
        (
            "c/Cargo.toml",
            "[package]\nname = \"c\"\nversion = \"1.0.0\"\nedition = \"2021\"\n\n[dependencies]\na = { path = \"../a\", version = \"1.0.0\" }\n\n[build-dependencies.a]\npath = \"../a\"\nversion = \"~1.0\"\n\n[target.'cfg(unix)'.dependencies]\na = { path = \"../a\", version = \">=1.0.0\" }\n",
        ),
        ("c/src/lib.rs", LIB),
        (
            "d/Cargo.toml",
            "[package]\nname = \"d\"\nversion = \"1.0.0\"\nedition = \"2021\"\n\n[dev-dependencies]\nalpha = { package = \"a\", path = \"../a\", version = \"=1.0.0\" }\n",
        ),
        ("d/src/lib.rs", LIB),
    ])
}

#[test]
fn cargo_major_rewrites_every_dependent_range_so_the_workspace_resolves() {
    let dir = cargo_workspace();
    let before = cargo_metadata(dir.path());
    assert!(before.status.success(), "{before:?}");
    changeset(dir.path(), "break", "a: major");
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-q", "-m", "changeset"]);

    release(dir.path(), false).unwrap();

    assert!(
        git(dir.path(), &["status", "--porcelain"]).is_empty(),
        "every rewritten manifest is committed"
    );
    let meta = cargo_metadata(dir.path());
    assert!(meta.status.success(), "{meta:?}");

    assert!(
        read(dir.path(), "Cargo.toml")
            .contains("# shared\na = { path = \"a\", version = \"2.0.0\" } # pinned\n"),
        "{}",
        read(dir.path(), "Cargo.toml")
    );
    let c = read(dir.path(), "c/Cargo.toml");
    assert!(
        c.contains("[dependencies]\na = { path = \"../a\", version = \"2.0.0\" }\n"),
        "{c}"
    );
    assert!(
        read(dir.path(), "d/Cargo.toml")
            .contains("alpha = { package = \"a\", path = \"../a\", version = \"=2.0.0\" }"),
        "{}",
        read(dir.path(), "d/Cargo.toml")
    );
    assert!(c.contains("version = \"~2.0.0\""), "{c}");
    assert!(
        c.contains("a = { path = \"../a\", version = \">=1.0.0\" }"),
        "{c}"
    );

    let version = |p: &str| CargoAdapter.read_version(&dir.path().join(p)).unwrap();
    assert_eq!(version("a"), Version::new(2, 0, 0));
    assert_eq!(version("b"), Version::new(1, 0, 1));
    assert_eq!(version("c"), Version::new(1, 0, 1));
    assert_eq!(version("d"), Version::new(1, 0, 1));
}

fn npm_workspace(config: &str, packages: &[(&str, &str)]) -> tempfile::TempDir {
    let mut files: Vec<(String, String)> = vec![
        (
            "package.json".to_string(),
            "{\n  \"private\": true,\n  \"workspaces\": [\"packages/*\"]\n}\n".to_string(),
        ),
        (
            "pnpm-workspace.yaml".to_string(),
            "packages:\n  - \"packages/*\"\n".to_string(),
        ),
        ("changesetter.toml".to_string(), config.to_string()),
    ];
    for (name, manifest) in packages {
        files.push((
            format!("packages/{name}/package.json"),
            (*manifest).to_string(),
        ));
    }
    let refs: Vec<(&str, &str)> = files
        .iter()
        .map(|(p, c)| (p.as_str(), c.as_str()))
        .collect();
    repo(&refs)
}

const A: &str = "{\n  \"name\": \"@s/a\",\n  \"version\": \"1.0.0\"\n}\n";

#[test]
fn npm_major_rewrites_ranges_and_keeps_operators_and_workspace_prefix() {
    let dir = npm_workspace(
        "ignore = [\"\"]\n",
        &[
            ("a", A),
            (
                "b",
                "{\n    \"name\": \"b\",\n    \"version\": \"1.0.0\",\n    \"dependencies\": {\n        \"@s/a\": \"workspace:^1.0.0\",\n        \"left-pad\": \"^1.0.0\"\n    }\n}\n",
            ),
            (
                "c",
                "{\n  \"name\": \"c\",\n  \"version\": \"1.0.0\",\n  \"peerDependencies\": {\n    \"@s/a\": \"^1.0.0\"\n  },\n  \"devDependencies\": {\n    \"@s/a\": \"workspace:*\"\n  }\n}\n",
            ),
            (
                "d",
                "{\n  \"name\": \"d\",\n  \"version\": \"1.0.0\",\n  \"optionalDependencies\": {\n    \"@s/a\": \"1.0.0\"\n  }\n}\n",
            ),
            (
                "e",
                "{\n  \"name\": \"e\",\n  \"version\": \"1.0.0\",\n  \"dependencies\": {\n    \"@s/a\": \"workspace:~\"\n  }\n}\n",
            ),
        ],
    );
    changeset(dir.path(), "break", "\"@s/a\": major");

    release(dir.path(), true).unwrap();

    assert_eq!(
        read(dir.path(), "packages/b/package.json"),
        "{\n    \"name\": \"b\",\n    \"version\": \"1.0.1\",\n    \"dependencies\": {\n        \"@s/a\": \"workspace:^2.0.0\",\n        \"left-pad\": \"^1.0.0\"\n    }\n}\n"
    );
    let c = json(dir.path(), "packages/c/package.json");
    assert_eq!(c["peerDependencies"]["@s/a"], "^2.0.0");
    assert_eq!(c["devDependencies"]["@s/a"], "workspace:*");
    let d = json(dir.path(), "packages/d/package.json");
    assert_eq!(d["optionalDependencies"]["@s/a"], "2.0.0");
    assert_eq!(npm_version(dir.path(), "packages/d"), "1.0.1");
    assert_eq!(
        npm_version(dir.path(), "packages/e"),
        "1.0.0",
        "workspace:~ always takes the local copy"
    );
    assert_eq!(
        json(dir.path(), "packages/e/package.json")["dependencies"]["@s/a"],
        "workspace:~"
    );
}

#[test]
fn peer_dependency_gets_a_major_when_its_peer_gets_a_minor() {
    let dir = npm_workspace(
        "ignore = [\"\"]\n",
        &[
            ("a", A),
            (
                "c",
                "{\n  \"name\": \"c\",\n  \"version\": \"1.0.0\",\n  \"peerDependencies\": {\n    \"@s/a\": \"^1.0.0\"\n  }\n}\n",
            ),
        ],
    );
    changeset(dir.path(), "feat", "\"@s/a\": minor");
    release(dir.path(), true).unwrap();
    assert_eq!(npm_version(dir.path(), "packages/c"), "1.0.0");

    let dir = npm_workspace(
        "ignore = [\"\"]\nupdate_internal_dependencies = \"patch\"\n",
        &[
            ("a", A),
            (
                "c",
                "{\n  \"name\": \"c\",\n  \"version\": \"1.0.0\",\n  \"peerDependencies\": {\n    \"@s/a\": \"^1.0.0\"\n  }\n}\n",
            ),
        ],
    );
    changeset(dir.path(), "feat", "\"@s/a\": minor");
    release(dir.path(), true).unwrap();
    assert_eq!(npm_version(dir.path(), "packages/c"), "2.0.0");
    assert_eq!(
        json(dir.path(), "packages/c/package.json")["peerDependencies"]["@s/a"],
        "^1.1.0"
    );
}

const B_CARET: &str = "{\n  \"name\": \"b\",\n  \"version\": \"1.0.0\",\n  \"dependencies\": {\n    \"@s/a\": \"^1.0.0\"\n  }\n}\n";

#[test]
fn patch_mode_cascades_every_bump_and_keeps_ranges_current() {
    let dir = npm_workspace(
        "ignore = [\"\"]\nupdate_internal_dependencies = \"patch\"\n",
        &[("a", A), ("b", B_CARET)],
    );
    changeset(dir.path(), "fix", "\"@s/a\": patch");
    release(dir.path(), true).unwrap();
    assert_eq!(npm_version(dir.path(), "packages/b"), "1.0.1");
    assert_eq!(
        json(dir.path(), "packages/b/package.json")["dependencies"]["@s/a"],
        "^1.0.1"
    );
}

#[test]
fn minor_mode_skips_patches_within_range_and_cascades_minors() {
    let dir = npm_workspace(
        "ignore = [\"\"]\nupdate_internal_dependencies = \"minor\"\n",
        &[("a", A), ("b", B_CARET)],
    );
    changeset(dir.path(), "fix", "\"@s/a\": patch");
    release(dir.path(), true).unwrap();
    assert_eq!(npm_version(dir.path(), "packages/a"), "1.0.1");
    assert_eq!(npm_version(dir.path(), "packages/b"), "1.0.0");
    assert_eq!(
        json(dir.path(), "packages/b/package.json")["dependencies"]["@s/a"],
        "^1.0.0"
    );

    changeset(dir.path(), "feat", "\"@s/a\": minor");
    release(dir.path(), true).unwrap();
    assert_eq!(npm_version(dir.path(), "packages/b"), "1.0.1");
    assert_eq!(
        json(dir.path(), "packages/b/package.json")["dependencies"]["@s/a"],
        "^1.1.0"
    );
}

#[test]
fn pre_release_rewrites_ranges_that_exclude_it() {
    let dir = npm_workspace("ignore = [\"\"]\n", &[("a", A), ("b", B_CARET)]);
    changesetter::cli::pre::run_in(
        dir.path(),
        &PreArgs {
            command: PreCommand::Enter {
                tag: "beta".to_string(),
            },
        },
    )
    .unwrap();
    changeset(dir.path(), "fix", "\"@s/a\": patch");
    release(dir.path(), true).unwrap();
    assert_eq!(npm_version(dir.path(), "packages/a"), "1.0.1-beta.0");
    assert_eq!(npm_version(dir.path(), "packages/b"), "1.0.1-beta.0");
    assert_eq!(
        json(dir.path(), "packages/b/package.json")["dependencies"]["@s/a"],
        "^1.0.1-beta.0"
    );
}

#[test]
fn range_that_cannot_be_rewritten_fails_before_anything_is_written() {
    let dir = npm_workspace(
        "ignore = [\"\"]\n",
        &[
            ("a", A),
            (
                "b",
                "{\n  \"name\": \"b\",\n  \"version\": \"1.0.0\",\n  \"dependencies\": {\n    \"@s/a\": \">=1.0.0 <2.0.0\"\n  }\n}\n",
            ),
        ],
    );
    changeset(dir.path(), "break", "\"@s/a\": major");
    let err = release(dir.path(), true).unwrap_err().to_string();
    assert!(err.contains(">=1.0.0 <2.0.0"), "{err}");
    assert!(err.contains("2.0.0"), "{err}");
    assert_eq!(npm_version(dir.path(), "packages/a"), "1.0.0");
}

#[test]
fn npm_dependency_named_like_a_crate_does_not_cascade() {
    let dir = repo(&[
        (
            "changesetter.toml",
            "update_internal_dependencies = \"patch\"\n",
        ),
        (
            "core/Cargo.toml",
            "[package]\nname = \"core\"\nversion = \"1.0.0\"\nedition = \"2021\"\n",
        ),
        (
            "web/package.json",
            "{\n  \"name\": \"web\",\n  \"version\": \"1.0.0\",\n  \"dependencies\": {\n    \"core\": \"^1.0.0\"\n  }\n}\n",
        ),
    ]);
    changeset(dir.path(), "feat", "core: major");
    release(dir.path(), true).unwrap();
    assert_eq!(npm_version(dir.path(), "web"), "1.0.0");
    assert_eq!(
        json(dir.path(), "web/package.json")["dependencies"]["core"],
        "^1.0.0"
    );
}

#[test]
fn helm_major_rewrites_a_local_chart_dependency() {
    let dir = repo(&[
        (
            "charts/core/Chart.yaml",
            "apiVersion: v2\nname: core\nversion: 1.0.0\n",
        ),
        (
            "charts/app/Chart.yaml",
            "apiVersion: v2\nname: app\nversion: 1.0.0\ndependencies:\n  # the shared chart\n  - name: core\n    version: \"^1.0.0\" # keep in step\n    repository: file://../core\n  - name: redis\n    version: 17.0.0\n    repository: https://charts.example.com\n",
        ),
    ]);
    changeset(dir.path(), "break", "core: major");
    release(dir.path(), true).unwrap();
    assert_eq!(
        read(dir.path(), "charts/app/Chart.yaml"),
        "apiVersion: v2\nname: app\nversion: 1.0.1\ndependencies:\n  # the shared chart\n  - name: core\n    version: \"^2.0.0\" # keep in step\n    repository: file://../core\n  - name: redis\n    version: 17.0.0\n    repository: https://charts.example.com\n"
    );
}
