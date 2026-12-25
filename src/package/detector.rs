use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::config::Config;
use crate::package::adapter::Adapter;
use crate::package::cargo::CargoAdapter;
use crate::package::dotnet::DotnetAdapter;
use crate::package::go::GoAdapter;
use crate::package::godot::GodotAdapter;
use crate::package::helm::HelmAdapter;
use crate::package::npm::NpmAdapter;
use crate::package::python::PythonAdapter;
use crate::package::types::{ManifestVersionError, Package, PackageType};
use crate::package::version_file::VersionFileAdapter;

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
        warnings,
        ignored_unreadable,
    } = detect_all(repo_root, config)?;
    for warning in &warnings {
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

/// Every package kept, ignored ones included, warnings (manifests skipped
/// because they couldn't be read, names shared by several packages), and
/// the names of skipped manifests that `ignore` excludes anyway.
struct Detected {
    packages: BTreeMap<String, Package>,
    warnings: Vec<String>,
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

/// Checks packages that share a name. Only one of them can be versioned
/// under it, and which one is the first found, as it always was. That's a
/// warning while nothing uses the name. Once a pending changeset, a fixed
/// or linked group or another package's dependency uses it, it's an error:
/// the bump would silently go to whichever was found first. Two manifests
/// in one directory are one project shipped twice (napi-rs, maturin) and
/// only warn. Nameless manifests, like private workspace roots, are never
/// released and may repeat.
fn check_duplicate_names(
    repo_root: &Path,
    found: &[Package],
    kept: &BTreeMap<String, Package>,
    config: &Config,
) -> anyhow::Result<Vec<String>> {
    let mut by_name: BTreeMap<&str, Vec<&Package>> = BTreeMap::new();
    for pkg in found
        .iter()
        .filter(|p| !p.name.is_empty() && !config.is_ignored(&p.name))
    {
        by_name.entry(&pkg.name).or_default().push(pkg);
    }
    let rename = "give all but one a different name with a [[package]] entry in changesetter.toml (name, path and type), which replaces the manifest's name";
    let mut warnings = Vec::new();
    for (name, same) in by_name.into_iter().filter(|(_, same)| same.len() > 1) {
        let places: Vec<String> = same.iter().map(|p| place(repo_root, p)).collect();
        let places = places.join(", ");
        let one_dir = same.iter().all(|p| p.path == same[0].path);
        let users = if one_dir {
            Vec::new()
        } else {
            name_users(repo_root, name, found, config)
        };
        if !users.is_empty() {
            anyhow::bail!(
                "{} packages are named \"{name}\": {places}, and the name is used by {}, which can't say which one it means; {rename}",
                same.len(),
                users.join(", ")
            );
        }
        let kept = kept
            .get(name)
            .map(|p| place(repo_root, p))
            .unwrap_or_default();
        warnings.push(format!(
            "warning: {} packages are named \"{name}\": {places}. Only {kept} is versioned; to version the others, {rename}",
            same.len()
        ));
    }
    Ok(warnings)
}

/// The manifest of `pkg` relative to the repo root, like `chart/Chart.yaml`.
fn place(repo_root: &Path, pkg: &Package) -> String {
    match crate::cli::status::repo_relative(repo_root, &pkg.path).as_str() {
        "." => manifest_file(pkg).to_string(),
        dir => format!("{dir}/{}", manifest_file(pkg)),
    }
}

/// What uses the package name `name`: pending changesets, fixed or linked
/// groups, and packages that depend on it.
fn name_users(repo_root: &Path, name: &str, found: &[Package], config: &Config) -> Vec<String> {
    let mut users = Vec::new();
    let changeset_dir = config.changeset_dir(repo_root);
    let dir = crate::cli::status::repo_relative(repo_root, &changeset_dir);
    // A changeset that can't be read fails the command later with its own
    // error, so here it just doesn't count.
    let changesets = crate::changeset::reader::read_changesets(&changeset_dir).unwrap_or_default();
    for cs in changesets
        .iter()
        .filter(|cs| cs.packages.contains_key(name))
    {
        users.push(format!(
            "{dir}/{}.md",
            cs.filename.as_deref().unwrap_or_default()
        ));
    }
    for (group, members) in &config.groups {
        if members
            .fixed
            .iter()
            .chain(&members.linked)
            .any(|m| crate::config::glob_match(m, name))
        {
            users.push(format!("[groups.{group}]"));
        }
    }
    for pkg in found.iter().filter(|p| p.name != name) {
        let deps = crate::release::deps::adapter_for(&pkg.package_type)
            .dependencies(&pkg.path)
            .unwrap_or_default();
        if deps.iter().any(|d| d.name == name) {
            users.push(format!("a dependency of \"{}\"", pkg.name));
        }
    }
    users
}

fn manifest_file(pkg: &Package) -> &'static str {
    match pkg.package_type {
        PackageType::Cargo | PackageType::CargoWorkspace => "Cargo.toml",
        PackageType::Npm => "package.json",
        PackageType::Python => "pyproject.toml",
        PackageType::Helm => "Chart.yaml",
        PackageType::Dotnet => "*.csproj",
        PackageType::Godot => "project.godot",
        PackageType::Go => crate::package::go::MANIFEST,
        PackageType::VersionFile => crate::package::version_file::MANIFEST,
    }
}

fn detect_all(repo_root: &Path, config: &Config) -> anyhow::Result<Detected> {
    let dirs = find_manifest_dirs(repo_root);

    let adapters: Vec<(&[&str], Box<dyn Adapter>)> = vec![
        (&["cargo", "cargo-workspace"], Box::new(CargoAdapter)),
        (&["npm"], Box::new(NpmAdapter)),
        (&["python"], Box::new(PythonAdapter)),
        (&["helm"], Box::new(HelmAdapter)),
        (&["dotnet"], Box::new(DotnetAdapter)),
        (&["godot"], Box::new(GodotAdapter)),
        (&["go"], Box::new(GoAdapter)),
        (&["version-file"], Box::new(VersionFileAdapter)),
    ];

    // Every package found, auto-detected ones first, then configured ones.
    let mut found: Vec<Package> = Vec::new();
    let mut configured: Vec<Package> = Vec::new();
    let mut warnings = Vec::new();
    let mut ignored = Vec::new();

    for dir in &dirs.all {
        for (types, adapter) in &adapters {
            let candidates = if *types == ["go"] {
                &dirs.versioned_go_modules
            } else {
                &dirs.with_manifest
            };
            if !candidates.contains(dir) {
                continue;
            }
            match adapter.detect(dir) {
                Ok(Some(pkg)) => found.push(pkg),
                Ok(None) => {}
                Err(err) => match ignored_unreadable(&err, config) {
                    Some(name) => ignored.push(name),
                    None => warnings.push(skip_warning(repo_root, dir, &err)),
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
            None => adapters
                .iter()
                .filter(|(types, _)| match *types {
                    ["version-file"] => false,
                    ["go"] => dirs.versioned_go_modules.contains(&pkg_path),
                    _ => true,
                })
                .map(|(_, a)| a)
                .collect(),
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
                let same_manifest = |p: &Package| {
                    p.path == pkg.path
                        && (p.package_type == pkg.package_type
                            || (p.package_type.keeps_version_in_version_file()
                                && pkg.package_type.keeps_version_in_version_file()))
                };
                found.retain(|p| !same_manifest(p));
                configured.retain(|p| !same_manifest(p));
                pkg.name.clone_from(&pkg_config.name);
                configured.push(pkg);
                break;
            }
        }
    }

    // Under a shared name the first auto-detected package is kept, unless a
    // configured one has the name.
    let mut packages: BTreeMap<String, Package> = BTreeMap::new();
    for pkg in &found {
        packages
            .entry(pkg.name.clone())
            .or_insert_with(|| pkg.clone());
    }
    for pkg in &configured {
        packages.insert(pkg.name.clone(), pkg.clone());
    }
    found.extend(configured);
    warnings.extend(check_duplicate_names(repo_root, &found, &packages, config)?);

    Ok(Detected {
        packages,
        warnings,
        ignored_unreadable: ignored,
    })
}

/// Directories to look for packages in. `VERSION` and `go.mod` don't make a
/// directory one on their own: many repos have a `VERSION` file that isn't
/// a package, and reading its directory would also find untracked manifests
/// beside it.
#[derive(Default)]
struct ManifestDirs {
    all: Vec<PathBuf>,
    with_manifest: BTreeSet<PathBuf>,
    versioned_go_modules: BTreeSet<PathBuf>,
}

impl ManifestDirs {
    fn from_files(files: impl Iterator<Item = PathBuf>) -> Self {
        let mut dirs = Self::default();
        let mut go_mod_dirs = BTreeSet::new();
        let mut version_file_dirs = BTreeSet::new();
        for file in files {
            let (Some(dir), Some(name)) =
                (file.parent(), file.file_name().and_then(|n| n.to_str()))
            else {
                continue;
            };
            if name == crate::package::go::MANIFEST {
                go_mod_dirs.insert(dir.to_path_buf());
            } else if name == crate::package::version_file::MANIFEST {
                version_file_dirs.insert(dir.to_path_buf());
            } else if is_manifest(name) && dirs.with_manifest.insert(dir.to_path_buf()) {
                dirs.all.push(dir.to_path_buf());
            }
        }
        dirs.versioned_go_modules = &go_mod_dirs & &version_file_dirs;
        dirs.all.extend(
            dirs.versioned_go_modules
                .difference(&dirs.with_manifest)
                .cloned(),
        );
        dirs
    }
}

fn find_manifest_dirs(repo_root: &Path) -> ManifestDirs {
    let files = tracked_files(repo_root).unwrap_or_else(|_| {
        let mut files = Vec::new();
        walk_dir(repo_root, &mut files);
        files
    });
    ManifestDirs::from_files(files.into_iter())
}

fn tracked_files(repo_root: &Path) -> anyhow::Result<Vec<PathBuf>> {
    // -z: without it git quotes paths with non-ASCII characters.
    let output = Command::new("git")
        .args(["ls-files", "-z", "--full-name"])
        .current_dir(repo_root)
        .output()?;

    if !output.status.success() {
        anyhow::bail!("git ls-files failed");
    }

    Ok(String::from_utf8_lossy(&output.stdout)
        .split('\0')
        .filter(|l| !l.is_empty())
        .map(|l| repo_root.join(l))
        .collect())
}

fn walk_dir(current: &Path, files: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(current) else {
        return;
    };

    let mut subdirs = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() {
            files.push(path);
        } else if path.is_dir()
            && !EXCLUDED_DIRS.contains(&entry.file_name().to_string_lossy().as_ref())
        {
            subdirs.push(path);
        }
    }

    for subdir in subdirs {
        walk_dir(&subdir, files);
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

    fn repo_with(files: &[(&str, &str)], untracked: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        init_git(dir.path());
        let write = |files: &[(&str, &str)]| {
            for (path, content) in files {
                let path = dir.path().join(path);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, content).unwrap();
            }
        };
        write(files);
        Command::new("git")
            .args(["add", "-A"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        write(untracked);
        dir
    }

    fn detected(dir: &Path) -> Vec<(String, String)> {
        let config = Config::load(dir).unwrap();
        detect_packages(dir, &config)
            .unwrap()
            .into_iter()
            .map(|p| (p.name, p.package_type.to_string()))
            .collect()
    }

    fn owned(packages: &[(&str, &str)]) -> Vec<(String, String)> {
        packages
            .iter()
            .map(|(n, t)| (n.to_string(), t.to_string()))
            .collect()
    }

    const WEB: (&str, &str) = ("package.json", r#"{"name":"web","version":"1.0.0"}"#);

    #[test]
    fn a_tracked_version_file_does_not_pull_in_an_untracked_manifest_beside_it() {
        let dir = repo_with(
            &[WEB, ("gen/VERSION", "3.0.0")],
            &[("gen/package.json", r#"{"name":"gen","version":"9.0.0"}"#)],
        );
        assert_eq!(detected(dir.path()), owned(&[("web", "npm")]));
    }

    #[test]
    fn a_go_module_does_not_pull_in_an_untracked_manifest_beside_it() {
        let dir = repo_with(
            &[("go.mod", "module example.com/svc\n"), ("VERSION", "1.0.0")],
            &[WEB],
        );
        assert_eq!(detected(dir.path()), owned(&[("svc", "go")]));
    }

    #[test]
    fn an_untracked_version_file_does_not_make_a_go_module_a_package() {
        let dir = repo_with(
            &[WEB, ("go.mod", "module example.com/svc\n")],
            &[("VERSION", "7.0.0")],
        );
        assert_eq!(detected(dir.path()), owned(&[("web", "npm")]));
    }

    #[test]
    fn a_configured_version_file_replaces_the_go_module_that_shares_it() {
        let dir = repo_with(
            &[
                ("go.mod", "module example.com/svc\n"),
                ("VERSION", "1.0.0"),
                (
                    "changesetter.toml",
                    "[[package]]\nname = \"image\"\npath = \".\"\ntype = \"version-file\"\n",
                ),
            ],
            &[],
        );
        assert_eq!(detected(dir.path()), owned(&[("image", "version-file")]));
    }

    #[test]
    fn an_entry_without_a_type_only_finds_what_auto_detection_would() {
        let entries = "[[package]]\nname = \"svc\"\npath = \"svc\"\n[[package]]\nname = \"py\"\npath = \"py\"\n";
        let dir = repo_with(
            &[
                WEB,
                ("svc/go.mod", "module example.com/svc\n"),
                (
                    "py/pyproject.toml",
                    "[project]\nname = \"py\"\ndynamic = [\"version\"]\n",
                ),
                ("py/VERSION", "1.0"),
                ("changesetter.toml", entries),
            ],
            &[],
        );
        assert_eq!(detected(dir.path()), owned(&[("web", "npm")]));

        let dir = repo_with(
            &[
                ("svc/go.mod", "module example.com/other\n"),
                ("svc/VERSION", "1.0.0"),
                (
                    "changesetter.toml",
                    "[[package]]\nname = \"svc\"\npath = \"svc\"\n",
                ),
            ],
            &[],
        );
        assert_eq!(detected(dir.path()), owned(&[("svc", "go")]));
    }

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
        assert_eq!(detected.warnings.len(), 2, "{:?}", detected.warnings);
        assert!(
            detected
                .warnings
                .iter()
                .any(|w| w.contains("tools/pyproject.toml") && w.contains("\"0.1\"")),
            "{:?}",
            detected.warnings
        );
        assert!(
            detected
                .warnings
                .iter()
                .any(|w| w.contains("fixtures/package.json")),
            "{:?}",
            detected.warnings
        );
    }

    #[test]
    fn a_nameless_manifest_with_an_unparseable_version_says_how_to_silence_it() {
        let dir = repo(&[MYLIB, ("site/package.json", r#"{"version": "1.0"}"#)]);

        let detected = detect_all(dir.path(), &Config::default()).unwrap();
        assert_eq!(detected.warnings.len(), 1, "{:?}", detected.warnings);
        assert!(
            detected.warnings[0].contains("ignore = [\"\"]"),
            "{:?}",
            detected.warnings
        );

        let config = Config {
            ignore: vec![String::default()],
            ..Default::default()
        };
        assert!(detect_all(dir.path(), &config).unwrap().warnings.is_empty());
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
        assert!(detected.warnings.is_empty(), "{:?}", detected.warnings);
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

    const WEB_TWICE: [(&str, &str); 2] = [
        ("package.json", r#"{"name": "web", "version": "1.0.0"}"#),
        (
            "chart/Chart.yaml",
            "apiVersion: v2\nname: web\nversion: 0.3.0\n",
        ),
    ];

    fn names(detected: &Detected) -> Vec<&str> {
        detected.packages.keys().map(String::as_str).collect()
    }

    #[test]
    fn an_unreferenced_duplicate_name_warns_and_keeps_the_first_found() {
        let dir = repo(&WEB_TWICE);

        let detected = detect_all(dir.path(), &Config::default()).unwrap();
        assert_eq!(names(&detected), ["web"]);
        assert_eq!(
            detected.packages["web"].package_type,
            PackageType::Helm,
            "chart/ sorts before package.json in git ls-files"
        );
        let warning = detected.warnings.join("\n");
        assert!(warning.contains("\"web\""), "{warning}");
        assert!(warning.contains("package.json"), "{warning}");
        assert!(warning.contains("chart/Chart.yaml"), "{warning}");
        assert!(warning.contains("[[package]]"), "{warning}");
    }

    #[test]
    fn a_duplicate_name_a_changeset_uses_fails_naming_both_manifests() {
        let mut files = WEB_TWICE.to_vec();
        files.push((".changeset/a.md", "---\nweb: patch\n---\n\nFix\n"));
        let dir = repo(&files);

        let err = detect_packages(dir.path(), &Config::default())
            .unwrap_err()
            .to_string();
        assert!(err.contains("\"web\""), "{err}");
        assert!(err.contains("package.json"), "{err}");
        assert!(err.contains("chart/Chart.yaml"), "{err}");
        assert!(err.contains(".changeset/a.md"), "{err}");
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
    fn a_duplicate_name_in_a_group_or_a_dependency_fails() {
        let dir = repo(&WEB_TWICE);
        let grouped: Config =
            toml_edit::de::from_str("[groups.ui]\nfixed = [\"web\", \"docs\"]\n").unwrap();
        let err = detect_packages(dir.path(), &grouped)
            .unwrap_err()
            .to_string();
        assert!(err.contains("groups.ui"), "{err}");

        let mut files = WEB_TWICE.to_vec();
        files.push((
            "app/package.json",
            r#"{"name": "app", "version": "1.0.0", "dependencies": {"web": "^1.0.0"}}"#,
        ));
        let dir = repo(&files);
        let err = detect_packages(dir.path(), &Config::default())
            .unwrap_err()
            .to_string();
        assert!(err.contains("\"app\""), "{err}");
    }

    #[test]
    fn a_private_workspace_root_sharing_a_package_name_is_caught() {
        let dir = repo(&[
            (
                "package.json",
                r#"{"name":"acme","private":true,"workspaces":["packages/*"],"version":"0.0.0"}"#,
            ),
            (
                "packages/acme/package.json",
                r#"{"name":"acme","version":"1.0.0"}"#,
            ),
            (".changeset/c.md", "---\nacme: minor\n---\n\nA change\n"),
        ]);
        let err = detect_packages(dir.path(), &Config::default())
            .unwrap_err()
            .to_string();
        assert!(err.contains("packages/acme/package.json"), "{err}");
    }

    #[test]
    fn one_project_in_two_manifests_in_one_directory_only_warns() {
        // napi-rs and maturin projects ship one crate through two
        // ecosystems from one directory, under one name.
        let dir = repo(&[
            (
                "Cargo.toml",
                "[package]\nname = \"fastlib\"\nversion = \"1.0.0\"\n",
            ),
            ("package.json", r#"{"name": "fastlib", "version": "1.0.0"}"#),
            (".changeset/a.md", "---\nfastlib: minor\n---\n\nA change\n"),
        ]);

        let detected = detect_all(dir.path(), &Config::default()).unwrap();
        assert_eq!(
            detected.packages["fastlib"].package_type,
            PackageType::Cargo
        );
        assert!(
            detected.warnings.iter().any(|w| w.contains("\"fastlib\"")),
            "{:?}",
            detected.warnings
        );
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
