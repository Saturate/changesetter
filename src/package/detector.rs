use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::config::Config;
use crate::package::adapter::Adapter;
use crate::package::cargo::CargoAdapter;
use crate::package::dotnet::DotnetAdapter;
use crate::package::godot::GodotAdapter;
use crate::package::helm::HelmAdapter;
use crate::package::npm::NpmAdapter;
use crate::package::python::PythonAdapter;
use crate::package::types::{ManifestVersionError, Package, PackageType};

const EXCLUDED_DIRS: &[&str] = &["node_modules", "target", ".git", "vendor", "dist", "build"];

pub fn detect_packages(repo_root: &Path, config: &Config) -> anyhow::Result<Vec<Package>> {
    Ok(detect_with_ignore_report(repo_root, config)?.0)
}

/// An `ignore` entry that matches no package, and the name of the package
/// whose directory it names, when it's a path rather than a name.
#[derive(Debug, PartialEq, Eq)]
pub struct UnmatchedIgnore {
    pub entry: String,
    pub package_at_path: Option<String>,
}

/// `detect_packages`, plus the `ignore` entries that matched nothing. Those
/// are silent otherwise: a path or a typo ignores nothing, and the package
/// still gets versioned and released.
pub fn detect_with_ignore_report(
    repo_root: &Path,
    config: &Config,
) -> anyhow::Result<(Vec<Package>, Vec<UnmatchedIgnore>)> {
    let Detected {
        packages,
        skipped,
        ignored_unreadable,
    } = detect_all(repo_root, config)?;
    for warning in &skipped {
        eprintln!("{warning}");
    }
    let unmatched = config
        .ignore
        .iter()
        .filter(|entry| {
            !packages
                .keys()
                .chain(&ignored_unreadable)
                .any(|name| crate::config::glob_match(entry, name))
        })
        .map(|entry| {
            let wanted = entry.replace('\\', "/");
            let wanted = wanted.trim_start_matches("./").trim_end_matches('/');
            let wanted = if wanted.is_empty() { "." } else { wanted };
            let package_at_path = packages
                .values()
                .find(|p| crate::cli::status::repo_relative(repo_root, &p.path) == wanted)
                .map(|p| p.name.clone());
            UnmatchedIgnore {
                entry: entry.clone(),
                package_at_path,
            }
        })
        .collect();
    let packages = packages
        .into_values()
        .filter(|p| !config.is_ignored(&p.name))
        .collect();
    Ok((packages, unmatched))
}

/// Every package found, ignored ones included, a warning for each manifest
/// auto-detection skipped because it couldn't be read, and the names of
/// skipped manifests that `ignore` excludes anyway.
struct Detected {
    packages: BTreeMap<String, Package>,
    skipped: Vec<String>,
    ignored_unreadable: Vec<String>,
}

/// The package name in a version error, when `ignore` excludes it. Such a
/// manifest is skipped without a warning, since it would never be released.
fn ignored_unreadable(err: &anyhow::Error, config: &Config) -> Option<String> {
    let name = err
        .downcast_ref::<ManifestVersionError>()?
        .name
        .clone()
        .unwrap_or_default();
    config.is_ignored(&name).then_some(name)
}

/// The warning for an auto-detected manifest that can't be read. One such
/// manifest, like a test fixture or a tool with a PEP 440 version, would
/// otherwise stop every command.
fn skip_warning(repo_root: &Path, dir: &Path, err: &anyhow::Error) -> String {
    let Some(version_err) = err.downcast_ref::<ManifestVersionError>() else {
        let dir = crate::cli::status::repo_relative(repo_root, dir);
        return format!("warning: skipping a manifest in {dir}: {err:#}");
    };
    let manifest = crate::cli::status::repo_relative(repo_root, &version_err.manifest);
    let silence = match version_err.name.as_deref() {
        Some(name) if !name.is_empty() => {
            format!("; \"{name}\" can't be released until the version is fixed, or add it to ignore in changesetter.toml to silence this")
        }
        _ => "; it has no name, so add ignore = [\"\"] to changesetter.toml to silence this, which also excludes any other nameless package".to_string(),
    };
    format!(
        "warning: skipping {manifest}: {} \"{}\" is not a semver version (expected x.y.z){silence}",
        version_err.key, version_err.value
    )
}

/// Fails when two packages that aren't ignored share a name: changesets
/// name packages, so one of them could never be released. Nameless
/// manifests, like private workspace roots, are never released and may
/// repeat.
fn check_unique_names(
    repo_root: &Path,
    packages: &[Package],
    config: &Config,
) -> anyhow::Result<()> {
    let mut by_name: BTreeMap<&str, Vec<&Package>> = BTreeMap::new();
    for pkg in packages
        .iter()
        .filter(|p| !p.name.is_empty() && !config.is_ignored(&p.name))
    {
        by_name.entry(&pkg.name).or_default().push(pkg);
    }
    let Some((name, same)) = by_name.into_iter().find(|(_, same)| same.len() > 1) else {
        return Ok(());
    };
    let places: Vec<String> = same
        .iter()
        .map(
            |p| match crate::cli::status::repo_relative(repo_root, &p.path).as_str() {
                "." => manifest_file(p).to_string(),
                dir => format!("{dir}/{}", manifest_file(p)),
            },
        )
        .collect();
    anyhow::bail!(
        "{} packages are named \"{name}\": {}. Give all but one a different name with a [[package]] entry in changesetter.toml (name, path and type), which replaces the manifest's name",
        same.len(),
        places.join(", ")
    )
}

fn manifest_file(pkg: &Package) -> &'static str {
    match pkg.package_type {
        PackageType::Cargo | PackageType::CargoWorkspace => "Cargo.toml",
        PackageType::Npm => "package.json",
        PackageType::Python => "pyproject.toml",
        PackageType::Helm => "Chart.yaml",
        PackageType::Dotnet => "*.csproj",
        PackageType::Godot => "project.godot",
    }
}

fn detect_all(repo_root: &Path, config: &Config) -> anyhow::Result<Detected> {
    let manifest_dirs = find_manifest_dirs(repo_root)?;

    let adapters: Vec<(&[&str], Box<dyn Adapter>)> = vec![
        (&["cargo", "cargo-workspace"], Box::new(CargoAdapter)),
        (&["npm"], Box::new(NpmAdapter)),
        (&["python"], Box::new(PythonAdapter)),
        (&["helm"], Box::new(HelmAdapter)),
        (&["dotnet"], Box::new(DotnetAdapter)),
        (&["godot"], Box::new(GodotAdapter)),
    ];

    let mut packages: Vec<Package> = Vec::new();
    let mut skipped = Vec::new();
    let mut ignored = Vec::new();

    for dir in manifest_dirs {
        for (_, adapter) in &adapters {
            match adapter.detect(&dir) {
                Ok(Some(pkg)) => packages.push(pkg),
                Ok(None) => {}
                Err(err) => match ignored_unreadable(&err, config) {
                    Some(name) => ignored.push(name),
                    None => skipped.push(skip_warning(repo_root, &dir, &err)),
                },
            }
        }
    }

    for pkg_config in &config.packages {
        let pkg_path = repo_root.join(&pkg_config.path);
        let candidates: Vec<&Box<dyn Adapter>> = match &pkg_config.package_type {
            Some(ty) => {
                let adapter = adapters
                    .iter()
                    .find(|(types, _)| types.contains(&ty.as_str()))
                    .map(|(_, a)| a)
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "unknown type \"{ty}\" for package \"{}\" in changesetter.toml",
                            pkg_config.name
                        )
                    })?;
                vec![adapter]
            }
            None => adapters.iter().map(|(_, a)| a).collect(),
        };

        for adapter in candidates {
            let detected = adapter.detect_configured(&pkg_path).map_err(|e| {
                e.context(format!(
                    "[[package]] \"{}\" in changesetter.toml",
                    pkg_config.name
                ))
            })?;
            if let Some(mut pkg) = detected {
                // The configured name replaces the manifest's, so drop the
                // auto-detected entry for the same manifest instead of
                // keeping it under its old name.
                packages.retain(|p| !(p.path == pkg.path && p.package_type == pkg.package_type));
                pkg.name.clone_from(&pkg_config.name);
                packages.push(pkg);
                break;
            }
        }
    }

    check_unique_names(repo_root, &packages, config)?;

    let mut by_name = BTreeMap::new();
    for pkg in packages {
        by_name.entry(pkg.name.clone()).or_insert(pkg);
    }
    Ok(Detected {
        packages: by_name,
        skipped,
        ignored_unreadable: ignored,
    })
}

fn find_manifest_dirs(repo_root: &Path) -> anyhow::Result<Vec<PathBuf>> {
    if let Ok(dirs) = find_via_git(repo_root) {
        return Ok(dirs);
    }
    Ok(find_via_walk(repo_root))
}

fn find_via_git(repo_root: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let output = Command::new("git")
        .args(["ls-files", "-z", "--full-name"])
        .current_dir(repo_root)
        .output()?;

    if !output.status.success() {
        anyhow::bail!("git ls-files failed");
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut seen = std::collections::HashSet::new();

    // -z: without it git quotes paths with non-ASCII characters.
    for line in stdout.split('\0').filter(|l| !l.is_empty()) {
        let filename = Path::new(line)
            .file_name()
            .and_then(|f| f.to_str())
            .unwrap_or_default();

        if is_manifest(filename) {
            let dir = Path::new(line).parent().unwrap_or(Path::new(""));
            let full = repo_root.join(dir);
            if seen.insert(full.clone()) {
                dirs.push(full);
            }
        }
    }

    Ok(dirs)
}

fn find_via_walk(repo_root: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    walk_dir(repo_root, &mut dirs);
    dirs
}

fn walk_dir(current: &Path, dirs: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(current) else {
        return;
    };

    let mut has_manifest = false;
    let mut subdirs = Vec::new();

    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();

        if path.is_file() && is_manifest(&name_str) {
            has_manifest = true;
        } else if path.is_dir() && !EXCLUDED_DIRS.contains(&name_str.as_ref()) {
            subdirs.push(path);
        }
    }

    if has_manifest {
        dirs.push(current.to_path_buf());
    }

    for subdir in subdirs {
        walk_dir(&subdir, dirs);
    }
}

pub(crate) fn is_manifest(filename: &str) -> bool {
    matches!(
        filename,
        "Cargo.toml" | "package.json" | "pyproject.toml" | "Chart.yaml" | "project.godot"
    ) || filename.ends_with(".csproj")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn init_git(dir: &Path) {
        Command::new("git")
            .args(["init", "-q", "-b", "main"])
            .current_dir(dir)
            .output()
            .unwrap();
        Command::new("git")
            .args(["config", "user.email", "test@test.com"])
            .current_dir(dir)
            .output()
            .unwrap();
        Command::new("git")
            .args(["config", "user.name", "Test"])
            .current_dir(dir)
            .output()
            .unwrap();
        Command::new("git")
            .args(["config", "commit.gpgsign", "false"])
            .current_dir(dir)
            .output()
            .unwrap();
    }

    fn git_add_all(dir: &Path) {
        Command::new("git")
            .args(["add", "."])
            .current_dir(dir)
            .output()
            .unwrap();
        Command::new("git")
            .args(["commit", "-q", "-m", "init", "--allow-empty"])
            .current_dir(dir)
            .output()
            .unwrap();
    }

    #[test]
    fn detect_single_cargo_package() {
        let dir = tempfile::tempdir().unwrap();
        init_git(dir.path());
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"mylib\"\nversion = \"1.0.0\"\n",
        )
        .unwrap();
        git_add_all(dir.path());

        let config = Config::default();
        let pkgs = detect_packages(dir.path(), &config).unwrap();
        assert_eq!(pkgs.len(), 1);
        assert_eq!(pkgs[0].name, "mylib");
        assert_eq!(pkgs[0].package_type, PackageType::Cargo);
    }

    #[test]
    fn detect_a_package_under_a_non_ascii_path() {
        let dir = tempfile::tempdir().unwrap();
        init_git(dir.path());
        let pkg = dir.path().join("pakker").join("bøger");
        std::fs::create_dir_all(&pkg).unwrap();
        std::fs::write(
            pkg.join("package.json"),
            r#"{"name": "boger", "version": "1.0.0"}"#,
        )
        .unwrap();
        git_add_all(dir.path());

        let pkgs = detect_packages(dir.path(), &Config::default()).unwrap();
        assert_eq!(pkgs.len(), 1);
        assert_eq!(pkgs[0].name, "boger");
    }

    #[test]
    fn detect_npm_package() {
        let dir = tempfile::tempdir().unwrap();
        init_git(dir.path());
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"name": "my-app", "version": "2.0.0"}"#,
        )
        .unwrap();
        git_add_all(dir.path());

        let config = Config::default();
        let pkgs = detect_packages(dir.path(), &config).unwrap();
        assert_eq!(pkgs.len(), 1);
        assert_eq!(pkgs[0].name, "my-app");
        assert_eq!(pkgs[0].package_type, PackageType::Npm);
    }

    #[test]
    fn detect_polyglot() {
        let dir = tempfile::tempdir().unwrap();
        init_git(dir.path());
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"backend\"\nversion = \"1.0.0\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(dir.path().join("web")).unwrap();
        std::fs::write(
            dir.path().join("web/package.json"),
            r#"{"name": "frontend", "version": "1.0.0"}"#,
        )
        .unwrap();
        git_add_all(dir.path());

        let config = Config::default();
        let pkgs = detect_packages(dir.path(), &config).unwrap();
        assert_eq!(pkgs.len(), 2);
        let names: Vec<&str> = pkgs.iter().map(|p| p.name.as_str()).collect();
        assert!(names.contains(&"backend"));
        assert!(names.contains(&"frontend"));
    }

    #[test]
    fn ignore_filters_packages() {
        let dir = tempfile::tempdir().unwrap();
        init_git(dir.path());
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"mylib\"\nversion = \"1.0.0\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(dir.path().join("examples")).unwrap();
        std::fs::write(
            dir.path().join("examples/Cargo.toml"),
            "[package]\nname = \"example-app\"\nversion = \"0.0.0\"\n",
        )
        .unwrap();
        git_add_all(dir.path());

        let config = Config {
            ignore: vec!["example-app".to_string()],
            ..Default::default()
        };

        let pkgs = detect_packages(dir.path(), &config).unwrap();
        assert_eq!(pkgs.len(), 1);
        assert_eq!(pkgs[0].name, "mylib");
    }

    #[test]
    fn ignore_entries_that_match_nothing_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        init_git(dir.path());
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"mylib\"\nversion = \"1.0.0\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(dir.path().join("tools/gen")).unwrap();
        std::fs::write(
            dir.path().join("tools/gen/Cargo.toml"),
            "[package]\nname = \"codegen\"\nversion = \"0.0.0\"\n",
        )
        .unwrap();
        git_add_all(dir.path());

        let config = Config {
            ignore: [
                "mylib",
                "*gen",
                "tools/gen",
                "./tools/gen/",
                "tools\\gen",
                "./",
                "typo",
            ]
            .map(String::from)
            .to_vec(),
            ..Default::default()
        };
        let (pkgs, unmatched) = detect_with_ignore_report(dir.path(), &config).unwrap();
        assert!(pkgs.is_empty());
        let at = |entry: &str, pkg: Option<&str>| UnmatchedIgnore {
            entry: entry.into(),
            package_at_path: pkg.map(String::from),
        };
        assert_eq!(
            unmatched,
            [
                at("tools/gen", Some("codegen")),
                at("./tools/gen/", Some("codegen")),
                at("tools\\gen", Some("codegen")),
                at("./", Some("mylib")),
                at("typo", None),
            ]
        );
    }

    const GODOT_PROJECT: &str = "; Engine configuration file.

config_version=5

[application]

config/name=\"Slopocalypse\"
";

    #[test]
    fn detect_godot_project_with_version() {
        let dir = tempfile::tempdir().unwrap();
        init_git(dir.path());
        std::fs::write(
            dir.path().join("project.godot"),
            format!(
                "{GODOT_PROJECT}config/version=\"0.3.0\"
"
            ),
        )
        .unwrap();
        git_add_all(dir.path());

        let pkgs = detect_packages(dir.path(), &Config::default()).unwrap();
        assert_eq!(pkgs.len(), 1);
        assert_eq!(pkgs[0].name, "Slopocalypse");
        assert_eq!(pkgs[0].package_type, PackageType::Godot);
    }

    #[test]
    fn versionless_demo_project_does_not_make_a_monorepo() {
        let dir = tempfile::tempdir().unwrap();
        init_git(dir.path());
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[package]
name = \"mylib\"
version = \"1.0.0\"
",
        )
        .unwrap();
        std::fs::create_dir_all(dir.path().join("demo")).unwrap();
        std::fs::write(dir.path().join("demo/project.godot"), GODOT_PROJECT).unwrap();
        git_add_all(dir.path());

        let pkgs = detect_packages(dir.path(), &Config::default()).unwrap();
        let names: Vec<&str> = pkgs.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["mylib"]);
    }

    #[test]
    fn config_name_overrides_detected_name() {
        let dir = tempfile::tempdir().unwrap();
        init_git(dir.path());
        std::fs::write(dir.path().join("project.godot"), GODOT_PROJECT).unwrap();
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"name": "tooling", "version": "1.0.0", "private": true}"#,
        )
        .unwrap();
        git_add_all(dir.path());

        let config: Config = toml_edit::de::from_str(
            "ignore = [\"tooling\"]

[[package]]
name = \"slopocalypse\"
path = \".\"
type = \"godot\"
",
        )
        .unwrap();

        let pkgs = detect_packages(dir.path(), &config).unwrap();
        let names: Vec<&str> = pkgs.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["slopocalypse"]);
        assert_eq!(pkgs[0].package_type, PackageType::Godot);
    }

    #[test]
    fn config_type_picks_adapter() {
        let dir = tempfile::tempdir().unwrap();
        init_git(dir.path());
        std::fs::write(dir.path().join("project.godot"), GODOT_PROJECT).unwrap();
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"name": "tooling", "version": "1.0.0"}"#,
        )
        .unwrap();
        git_add_all(dir.path());

        // Without `type`, npm would be tried first and win for this path.
        let config: Config = toml_edit::de::from_str(
            "[[package]]
name = \"game\"
path = \".\"
type = \"godot\"
",
        )
        .unwrap();

        let pkgs = detect_packages(dir.path(), &config).unwrap();
        let game = pkgs.iter().find(|p| p.name == "game").unwrap();
        assert_eq!(game.package_type, PackageType::Godot);
        assert!(pkgs.iter().any(|p| p.name == "tooling"));
        assert!(!pkgs.iter().any(|p| p.name == "Slopocalypse"));
    }

    #[test]
    fn config_unknown_type_errors() {
        let dir = tempfile::tempdir().unwrap();
        let config: Config = toml_edit::de::from_str(
            "[[package]]
name = \"x\"
path = \".\"
type = \"gradle\"
",
        )
        .unwrap();
        let err = detect_packages(dir.path(), &config).unwrap_err();
        assert!(err.to_string().contains("gradle"));
    }

    fn repo(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        init_git(dir.path());
        for (path, content) in files {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        git_add_all(dir.path());
        dir
    }

    const MYLIB: (&str, &str) = (
        "Cargo.toml",
        "[package]\nname = \"mylib\"\nversion = \"1.0.0\"\n",
    );

    #[test]
    fn an_unparseable_version_skips_that_manifest_with_a_warning() {
        let dir = repo(&[
            MYLIB,
            (
                "tools/pyproject.toml",
                "[project]\nname = \"helper\"\nversion = \"0.1\"\n",
            ),
            (
                "fixtures/package.json",
                r#"{"name": "fixture", "version": "1.0.0+build"}"#,
            ),
        ]);

        let detected = detect_all(dir.path(), &Config::default()).unwrap();
        let names: Vec<&str> = detected.packages.keys().map(String::as_str).collect();
        assert_eq!(names, ["mylib"]);
        assert_eq!(detected.skipped.len(), 2, "{:?}", detected.skipped);
        assert!(
            detected
                .skipped
                .iter()
                .any(|w| w.contains("tools/pyproject.toml") && w.contains("\"0.1\"")),
            "{:?}",
            detected.skipped
        );
        assert!(
            detected
                .skipped
                .iter()
                .any(|w| w.contains("fixtures/package.json")),
            "{:?}",
            detected.skipped
        );
    }

    #[test]
    fn a_nameless_manifest_with_an_unparseable_version_says_how_to_silence_it() {
        let dir = repo(&[MYLIB, ("site/package.json", r#"{"version": "1.0"}"#)]);

        let detected = detect_all(dir.path(), &Config::default()).unwrap();
        assert_eq!(detected.skipped.len(), 1, "{:?}", detected.skipped);
        assert!(
            detected.skipped[0].contains("ignore = [\"\"]"),
            "{:?}",
            detected.skipped
        );

        let config = Config {
            ignore: vec![String::default()],
            ..Default::default()
        };
        assert!(detect_all(dir.path(), &config).unwrap().skipped.is_empty());
    }

    #[test]
    fn an_ignored_package_with_an_unparseable_version_is_skipped_quietly() {
        let dir = repo(&[
            MYLIB,
            (
                "tools/pyproject.toml",
                "[project]\nname = \"helper\"\nversion = \"1.0.0rc1\"\n",
            ),
        ]);
        let config = Config {
            ignore: vec!["helper".to_string()],
            ..Default::default()
        };

        let detected = detect_all(dir.path(), &config).unwrap();
        assert!(detected.skipped.is_empty(), "{:?}", detected.skipped);
        let (pkgs, unmatched) = detect_with_ignore_report(dir.path(), &config).unwrap();
        assert_eq!(pkgs.len(), 1);
        assert!(unmatched.is_empty(), "{unmatched:?}");
    }

    #[test]
    fn a_configured_package_with_an_unparseable_version_fails_naming_the_file() {
        let dir = repo(&[
            MYLIB,
            (
                "tools/pyproject.toml",
                "[project]\nname = \"helper\"\nversion = \"0.1\"\n",
            ),
        ]);
        let config: Config =
            toml_edit::de::from_str("[[package]]\nname = \"helper\"\npath = \"tools\"\n").unwrap();

        let err = format!("{:#}", detect_packages(dir.path(), &config).unwrap_err());
        assert!(err.contains("pyproject.toml"), "{err}");
        assert!(err.contains("\"0.1\""), "{err}");
    }

    #[test]
    fn two_packages_with_one_name_fail_naming_both_manifests() {
        let files = [
            ("package.json", r#"{"name": "web", "version": "1.0.0"}"#),
            (
                "chart/Chart.yaml",
                "apiVersion: v2\nname: web\nversion: 0.3.0\n",
            ),
        ];
        let dir = repo(&files);

        let err = detect_packages(dir.path(), &Config::default())
            .unwrap_err()
            .to_string();
        assert!(err.contains("\"web\""), "{err}");
        assert!(err.contains("package.json"), "{err}");
        assert!(err.contains("chart/Chart.yaml"), "{err}");
        assert!(err.contains("[[package]]"), "{err}");

        let renamed: Config = toml_edit::de::from_str(
            "[[package]]\nname = \"web-chart\"\npath = \"chart\"\ntype = \"helm\"\n",
        )
        .unwrap();
        let pkgs = detect_packages(dir.path(), &renamed).unwrap();
        let names: Vec<&str> = pkgs.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["web", "web-chart"]);
    }

    #[test]
    fn several_nameless_manifests_are_not_duplicates() {
        let dir = repo(&[
            MYLIB,
            ("package.json", r#"{"private": true}"#),
            ("docs/package.json", r#"{"private": true}"#),
        ]);
        assert!(detect_packages(dir.path(), &Config::default()).is_ok());
    }

    #[test]
    fn fallback_walk_skips_node_modules() {
        let dir = tempfile::tempdir().unwrap();
        // No git init, so walk fallback is used
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"mylib\"\nversion = \"1.0.0\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(dir.path().join("node_modules/foo")).unwrap();
        std::fs::write(
            dir.path().join("node_modules/foo/package.json"),
            r#"{"name": "foo", "version": "1.0.0"}"#,
        )
        .unwrap();

        let config = Config::default();
        let pkgs = detect_packages(dir.path(), &config).unwrap();
        assert_eq!(pkgs.len(), 1);
        assert_eq!(pkgs[0].name, "mylib");
    }
}
