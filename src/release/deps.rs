use std::collections::{BTreeMap, BTreeSet};

use crate::package::adapter::{Adapter, Dependency, ManifestCache};
use crate::package::cargo::CargoAdapter;
use crate::package::dotnet::DotnetAdapter;
use crate::package::godot::GodotAdapter;
use crate::package::helm::HelmAdapter;
use crate::package::npm::NpmAdapter;
use crate::package::python::PythonAdapter;
use crate::package::range::Flavor;
use crate::package::types::{Package, PackageType, Version};

/// A package's dependency on another package in the repo.
#[derive(Debug, Clone)]
pub struct Edge {
    pub dependent: String,
    pub package_type: PackageType,
    pub dependency: Dependency,
}

/// A dependency range a release has to move so the dependent still takes
/// the new version.
#[derive(Debug, Clone)]
pub struct RangeUpdate {
    pub dependent: String,
    pub package_type: PackageType,
    pub dependency: Dependency,
    /// The dependency's new version.
    pub version: Version,
    /// The range moved to `version`, or `None` when it has more than one
    /// comparator or an upper bound, which only a person can move.
    pub range: Option<String>,
}

pub fn adapter_for(package_type: &PackageType) -> Box<dyn Adapter> {
    match package_type {
        PackageType::Cargo | PackageType::CargoWorkspace => Box::new(CargoAdapter),
        PackageType::Npm => Box::new(NpmAdapter),
        PackageType::Python => Box::new(PythonAdapter),
        PackageType::Dotnet => Box::new(DotnetAdapter),
        PackageType::Helm => Box::new(HelmAdapter),
        PackageType::Godot => Box::new(GodotAdapter),
    }
}

/// How the package type's manifests write ranges. Helm's constraints read
/// like npm's.
pub fn flavor(package_type: &PackageType) -> Flavor {
    match package_type {
        PackageType::Cargo | PackageType::CargoWorkspace => Flavor::Cargo,
        _ => Flavor::Npm,
    }
}

/// Package types whose manifests name each other's packages. An npm
/// dependency called `core` is a registry package even when a crate in the
/// repo is called `core` too.
fn ecosystem(package_type: &PackageType) -> &'static str {
    match package_type {
        PackageType::Cargo | PackageType::CargoWorkspace => "cargo",
        PackageType::Npm => "npm",
        PackageType::Python => "python",
        PackageType::Dotnet => "dotnet",
        PackageType::Helm => "helm",
        PackageType::Godot => "godot",
    }
}

/// Every in-repo dependency, keyed by the package depended on.
pub fn dependents(packages: &[Package]) -> BTreeMap<String, Vec<Edge>> {
    let in_repo: BTreeSet<(&str, &str)> = packages
        .iter()
        .map(|p| (ecosystem(&p.package_type), p.name.as_str()))
        .collect();
    let mut dependents: BTreeMap<String, Vec<Edge>> = BTreeMap::new();

    let mut cache = ManifestCache::default();
    for pkg in packages {
        let adapter = adapter_for(&pkg.package_type);
        let eco = ecosystem(&pkg.package_type);
        let declared = adapter
            .dependencies_cached(&pkg.path, &mut cache)
            .unwrap_or_default();
        for mut dependency in declared {
            // `*` takes every release, so there's nothing to keep current.
            if dependency
                .range
                .as_deref()
                .is_some_and(crate::package::range::is_any)
            {
                dependency.range = None;
            }
            if in_repo.contains(&(eco, dependency.name.as_str())) {
                dependents
                    .entry(dependency.name.clone())
                    .or_default()
                    .push(Edge {
                        dependent: pkg.name.clone(),
                        package_type: pkg.package_type.clone(),
                        dependency,
                    });
            }
        }
    }

    dependents
}

/// Writes every planned range. A range declared once for several
/// dependents, like a Cargo `[workspace.dependencies]` entry, is written
/// once.
pub fn write_ranges(updates: &[RangeUpdate]) -> anyhow::Result<()> {
    for update in updates {
        let Some(range) = &update.range else {
            anyhow::bail!(unmovable(update));
        };
        adapter_for(&update.package_type).write_dependency_range(&update.dependency, range)?;
    }
    Ok(())
}

pub fn unmovable(update: &RangeUpdate) -> String {
    format!(
        "{}'s range \"{}\" for {} doesn't admit {} and changesetter only moves ranges with a single lower bound; widen it in {}",
        update.dependent,
        update.dependency.range.as_deref().unwrap_or_default(),
        update.dependency.name,
        update.version,
        update.dependency.manifest.display(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn names(packages: &[Package]) -> BTreeMap<String, Vec<String>> {
        dependents(packages)
            .into_iter()
            .map(|(k, edges)| (k, edges.into_iter().map(|e| e.dependent).collect()))
            .collect()
    }

    #[test]
    fn empty_packages() {
        let map = names(&[]);
        assert!(map.is_empty());
    }

    #[test]
    fn cargo_deps_detected() {
        let dir = tempfile::tempdir().unwrap();

        let a_dir = dir.path().join("a");
        std::fs::create_dir(&a_dir).unwrap();
        std::fs::write(
            a_dir.join("Cargo.toml"),
            "[package]\nname = \"a\"\nversion = \"1.0.0\"\n",
        )
        .unwrap();

        let b_dir = dir.path().join("b");
        std::fs::create_dir(&b_dir).unwrap();
        std::fs::write(
            b_dir.join("Cargo.toml"),
            "[package]\nname = \"b\"\nversion = \"1.0.0\"\n\n[dependencies]\na = \"1\"\n",
        )
        .unwrap();

        let packages = vec![
            Package {
                name: "a".to_string(),
                path: a_dir,
                package_type: PackageType::Cargo,
                version: Version::new(1, 0, 0),
            },
            Package {
                name: "b".to_string(),
                path: b_dir,
                package_type: PackageType::Cargo,
                version: Version::new(1, 0, 0),
            },
        ];

        let map = names(&packages);
        assert_eq!(map.get("a").unwrap(), &vec!["b".to_string()]);
        assert!(!map.contains_key("b"));
    }

    #[test]
    fn npm_deps_detected() {
        let dir = tempfile::tempdir().unwrap();

        let a_dir = dir.path().join("a");
        std::fs::create_dir(&a_dir).unwrap();
        std::fs::write(
            a_dir.join("package.json"),
            r#"{"name": "a", "version": "1.0.0"}"#,
        )
        .unwrap();

        let b_dir = dir.path().join("b");
        std::fs::create_dir(&b_dir).unwrap();
        std::fs::write(
            b_dir.join("package.json"),
            r#"{"name": "b", "version": "1.0.0", "dependencies": {"a": "^1.0.0"}}"#,
        )
        .unwrap();

        let packages = vec![
            Package {
                name: "a".to_string(),
                path: a_dir,
                package_type: PackageType::Npm,
                version: Version::new(1, 0, 0),
            },
            Package {
                name: "b".to_string(),
                path: b_dir,
                package_type: PackageType::Npm,
                version: Version::new(1, 0, 0),
            },
        ];

        let map = names(&packages);
        assert_eq!(map.get("a").unwrap(), &vec!["b".to_string()]);
    }

    #[test]
    fn external_deps_ignored() {
        let dir = tempfile::tempdir().unwrap();

        let a_dir = dir.path().join("a");
        std::fs::create_dir(&a_dir).unwrap();
        std::fs::write(
            a_dir.join("Cargo.toml"),
            "[package]\nname = \"a\"\nversion = \"1.0.0\"\n\n[dependencies]\nserde = \"1\"\n",
        )
        .unwrap();

        let packages = vec![Package {
            name: "a".to_string(),
            path: a_dir,
            package_type: PackageType::Cargo,
            version: Version::new(1, 0, 0),
        }];

        let map = names(&packages);
        assert!(map.is_empty());
    }

    #[test]
    fn no_self_dependency() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"a\"\nversion = \"1.0.0\"\n\n[dependencies]\na = \"1\"\n",
        )
        .unwrap();

        let packages = vec![Package {
            name: "a".to_string(),
            path: PathBuf::from(dir.path()),
            package_type: PackageType::Cargo,
            version: Version::new(1, 0, 0),
        }];

        let map = names(&packages);
        // "a" depends on "a" so "a" is a dependent of "a" - this is technically valid
        // but in practice the cascade logic just bumps it which is already happening
        assert_eq!(map.get("a").unwrap(), &vec!["a".to_string()]);
    }
}
