use std::path::Path;

use crate::errors::ChangesetterError;
use crate::package::adapter::{Adapter, Dependency, DependencyKind, ManifestCache};
use crate::package::text::{set_toml_string, toml_to_string};
use crate::package::types::{Package, PackageType, Version, parse_manifest_version};

pub struct CargoAdapter;

impl CargoAdapter {
    fn read_document(path: &Path) -> anyhow::Result<toml_edit::DocumentMut> {
        let content =
            std::fs::read_to_string(path).map_err(|e| ChangesetterError::ManifestRead {
                path: path.to_path_buf(),
                reason: e.to_string(),
            })?;
        Self::parse_document(&content, path)
    }

    fn parse_document(content: &str, path: &Path) -> anyhow::Result<toml_edit::DocumentMut> {
        let doc: toml_edit::DocumentMut =
            content
                .parse()
                .map_err(|e: toml_edit::TomlError| ChangesetterError::ManifestRead {
                    path: path.to_path_buf(),
                    reason: e.to_string(),
                })?;
        Ok(doc)
    }
}

/// Whether `[package]` has `version.workspace = true`.
fn inherits_version(doc: &toml_edit::DocumentMut) -> bool {
    doc.get("package")
        .and_then(|p| p.get("version"))
        .and_then(|v| v.as_table_like())
        .and_then(|t| t.get("workspace"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

fn workspace_version(doc: &toml_edit::DocumentMut) -> Option<&str> {
    doc.get("workspace")
        .and_then(|w| w.get("package"))
        .and_then(|p| p.get("version"))
        .and_then(|v| v.as_str())
}

/// A crate that inherits a version from a workspace root in another file
/// shares that version with every other crate inheriting it. Bumping it on
/// its own would change theirs too without releasing them, so it's refused.
fn inherited_elsewhere(cargo_toml: &Path) -> anyhow::Error {
    anyhow::anyhow!(
        "{} has version.workspace = true, so its version is the workspace root's, shared with every crate that inherits it; release the workspace root instead, or give this crate a version of its own",
        cargo_toml.display()
    )
}

impl CargoAdapter {
    fn detect_inner(&self, path: &Path, configured: bool) -> anyhow::Result<Option<Package>> {
        let cargo_toml = path.join("Cargo.toml");
        if !cargo_toml.exists() {
            return Ok(None);
        }

        let doc = Self::read_document(&cargo_toml)?;

        if let Some(pkg) = doc.get("package") {
            let name = pkg
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();

            // A root crate inheriting from its own [workspace.package] is
            // the workspace's release: one version for every crate that
            // inherits it, written to [workspace.package].
            if inherits_version(&doc) {
                let Some(version_str) = workspace_version(&doc) else {
                    if configured {
                        return Err(inherited_elsewhere(&cargo_toml));
                    }
                    return Ok(None);
                };
                let version = parse_manifest_version(
                    version_str,
                    &cargo_toml,
                    "workspace.package.version",
                    Some(&name),
                )?;
                return Ok(Some(Package {
                    name,
                    path: path.to_path_buf(),
                    package_type: PackageType::CargoWorkspace,
                    version,
                }));
            }

            let version_item = pkg.get("version");
            let version_str = version_item.and_then(|v| v.as_str()).unwrap_or("0.0.0");
            let version = parse_manifest_version(version_str, &cargo_toml, "version", Some(&name))?;

            return Ok(Some(Package {
                name,
                path: path.to_path_buf(),
                package_type: PackageType::Cargo,
                version,
            }));
        }

        if let Some(ws) = doc.get("workspace")
            && let Some(ws_pkg) = ws.get("package")
        {
            let name = ws_pkg
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            let Some(version_str) = ws_pkg.get("version").and_then(|v| v.as_str()) else {
                return Ok(None);
            };
            let version = parse_manifest_version(
                version_str,
                &cargo_toml,
                "workspace.package.version",
                Some(&name),
            )?;

            return Ok(Some(Package {
                name,
                path: path.to_path_buf(),
                package_type: PackageType::CargoWorkspace,
                version,
            }));
        }

        Ok(None)
    }
}

impl Adapter for CargoAdapter {
    fn detect(&self, path: &Path) -> anyhow::Result<Option<Package>> {
        self.detect_inner(path, false)
    }

    fn detect_configured(&self, path: &Path) -> anyhow::Result<Option<Package>> {
        self.detect_inner(path, true)
    }

    fn version_manifest(&self, path: &Path) -> anyhow::Result<std::path::PathBuf> {
        Ok(if path.is_file() {
            path.to_path_buf()
        } else {
            path.join("Cargo.toml")
        })
    }

    fn version_in(&self, content: &str, manifest: &Path) -> anyhow::Result<Version> {
        let doc = Self::parse_document(content, manifest)?;

        if let Some(v) = doc
            .get("package")
            .and_then(|p| p.get("version"))
            .and_then(|v| v.as_str())
        {
            return Ok(parse_manifest_version(v, manifest, "version", None)?);
        }

        if let Some(v) = workspace_version(&doc) {
            return Ok(parse_manifest_version(
                v,
                manifest,
                "workspace.package.version",
                None,
            )?);
        }
        if inherits_version(&doc) {
            return Err(inherited_elsewhere(manifest));
        }

        anyhow::bail!("no version found in {}", manifest.display());
    }

    fn write_version(&self, path: &Path, version: &Version) -> anyhow::Result<()> {
        let cargo_toml = if path.is_file() {
            path.to_path_buf()
        } else {
            path.join("Cargo.toml")
        };
        let original =
            std::fs::read_to_string(&cargo_toml).map_err(|e| ChangesetterError::ManifestRead {
                path: cargo_toml.clone(),
                reason: e.to_string(),
            })?;
        let mut doc = Self::read_document(&cargo_toml)?;

        let own_version = doc
            .get("package")
            .and_then(|p| p.get("version"))
            .is_some_and(|v| v.is_str());
        if own_version {
            set_toml_string(&mut doc["package"]["version"], &version.to_string());
        } else if workspace_version(&doc).is_some() {
            set_toml_string(
                &mut doc["workspace"]["package"]["version"],
                &version.to_string(),
            );
        } else if inherits_version(&doc) {
            return Err(inherited_elsewhere(&cargo_toml));
        } else {
            anyhow::bail!("no version field to update in {}", cargo_toml.display());
        }

        std::fs::write(&cargo_toml, toml_to_string(&doc, &original)).map_err(|e| {
            ChangesetterError::ManifestWrite {
                path: cargo_toml,
                reason: e.to_string(),
            }
        })?;

        Ok(())
    }

    fn dependencies(&self, path: &Path) -> anyhow::Result<Vec<Dependency>> {
        self.dependencies_cached(path, &mut ManifestCache::default())
    }

    fn dependencies_cached(
        &self,
        path: &Path,
        cache: &mut ManifestCache,
    ) -> anyhow::Result<Vec<Dependency>> {
        let cargo_toml = if path.is_file() {
            path.to_path_buf()
        } else {
            path.join("Cargo.toml")
        };
        if !cargo_toml.exists() {
            return Ok(vec![]);
        }
        let doc = Self::read_document(&cargo_toml)?;
        let mut deps = Vec::new();
        for (table, kind) in dependency_tables(&doc) {
            let Some(entries) = table_at(doc.as_item(), &table) else {
                continue;
            };
            for (key, item) in entries.iter() {
                deps.push(declared(&cargo_toml, &table, key, item, kind, cache)?);
            }
        }
        Ok(deps)
    }

    fn edit_dependency_range(
        &self,
        content: &str,
        dependency: &Dependency,
        range: &str,
    ) -> anyhow::Result<String> {
        let mut doc: toml_edit::DocumentMut = content.parse()?;
        let mut item = doc.as_item_mut();
        for key in &dependency.table {
            item = item
                .as_table_like_mut()
                .and_then(|t| t.get_mut(key))
                .ok_or_else(|| anyhow::anyhow!("no [{key}] table"))?;
        }
        let entry = item
            .as_table_like_mut()
            .and_then(|t| t.get_mut(&dependency.key))
            .ok_or_else(|| anyhow::anyhow!("no dependency {}", dependency.key))?;
        let version = match entry.as_table_like_mut() {
            Some(t) => t.get_mut("version"),
            None => Some(entry),
        };
        let Some(value) = version.and_then(|v| v.as_value_mut()) else {
            anyhow::bail!("dependency {} has no version", dependency.key);
        };
        let decor = value.decor().clone();
        *value = toml_edit::Value::from(range);
        *value.decor_mut() = decor;
        Ok(toml_to_string(&doc, content))
    }
}

/// Every dependency table in a manifest, `[target.*]` ones included.
fn dependency_tables(doc: &toml_edit::DocumentMut) -> Vec<(Vec<String>, DependencyKind)> {
    let kinds = [
        ("dependencies", DependencyKind::Normal),
        ("dev-dependencies", DependencyKind::Dev),
        ("build-dependencies", DependencyKind::Build),
    ];
    let mut tables: Vec<(Vec<String>, DependencyKind)> = kinds
        .iter()
        .map(|(name, kind)| (vec![(*name).to_string()], *kind))
        .collect();
    if let Some(targets) = doc.get("target").and_then(|t| t.as_table_like()) {
        for (target, _) in targets.iter() {
            for (name, kind) in kinds {
                tables.push((
                    vec!["target".to_string(), target.to_string(), name.to_string()],
                    kind,
                ));
            }
        }
    }
    tables
}

fn table_at<'a>(
    item: &'a toml_edit::Item,
    path: &[String],
) -> Option<&'a dyn toml_edit::TableLike> {
    let mut item = item;
    for key in path {
        item = item.as_table_like()?.get(key)?;
    }
    item.as_table_like()
}

/// The dependency `key = item` in `table`, following `workspace = true` to
/// the workspace root, where its range is declared.
fn declared(
    manifest: &Path,
    table: &[String],
    key: &str,
    item: &toml_edit::Item,
    kind: DependencyKind,
    cache: &mut ManifestCache,
) -> anyhow::Result<Dependency> {
    let inherited = item
        .as_table_like()
        .and_then(|t| t.get("workspace"))
        .and_then(|w| w.as_bool())
        .unwrap_or(false);
    if inherited
        && let Some(root) = workspace_root(manifest, cache)?
        && let Some(Some(doc)) = cache.cargo.get(&root)
    {
        let table = vec!["workspace".to_string(), "dependencies".to_string()];
        if let Some(item) = table_at(doc.as_item(), &table).and_then(|t| t.get(key)) {
            return Ok(Dependency {
                name: package_name(key, item),
                kind,
                range: version_of(item),
                published_as: None,
                manifest: root,
                table,
                key: key.to_string(),
            });
        }
    }
    Ok(Dependency {
        name: package_name(key, item),
        kind,
        range: version_of(item),
        published_as: None,
        manifest: manifest.to_path_buf(),
        table: table.to_vec(),
        key: key.to_string(),
    })
}

fn package_name(key: &str, item: &toml_edit::Item) -> String {
    item.as_table_like()
        .and_then(|t| t.get("package"))
        .and_then(|p| p.as_str())
        .unwrap_or(key)
        .to_string()
}

fn version_of(item: &toml_edit::Item) -> Option<String> {
    match item.as_table_like() {
        Some(t) => t.get("version").and_then(|v| v.as_str()),
        None => item.as_str(),
    }
    .map(str::to_string)
}

/// The member crates of the workspace rooted at the directory `root` whose
/// `[package]` has `version.workspace = true`, by name and directory. They
/// share the workspace version, so they're released with the workspace's
/// package and ranges pinning them move with it.
pub fn inheriting_members(root: &Path) -> Vec<(String, std::path::PathBuf)> {
    let Ok(doc) = CargoAdapter::read_document(&root.join("Cargo.toml")) else {
        return Vec::new();
    };
    let list = |key: &str| -> Vec<String> {
        doc.get("workspace")
            .and_then(|w| w.get(key))
            .and_then(|m| m.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    };
    let excluded: Vec<std::path::PathBuf> = list("exclude").iter().map(|e| root.join(e)).collect();
    let mut members = Vec::new();
    for pattern in list("members") {
        for dir in member_dirs(root, &pattern) {
            if dir == root || excluded.contains(&dir) {
                continue;
            }
            let Ok(member) = CargoAdapter::read_document(&dir.join("Cargo.toml")) else {
                continue;
            };
            let name = member
                .get("package")
                .and_then(|p| p.get("name"))
                .and_then(|n| n.as_str());
            if let Some(name) = name
                && inherits_version(&member)
            {
                members.push((name.to_string(), dir));
            }
        }
    }
    members
}

/// The directories a `[workspace] members` entry names, with `*` and `?`
/// matched one path segment at a time, as Cargo does.
fn member_dirs(root: &Path, pattern: &str) -> Vec<std::path::PathBuf> {
    let mut dirs = vec![root.to_path_buf()];
    for segment in pattern.split('/').filter(|s| !s.is_empty() && *s != ".") {
        if segment.contains(['*', '?']) {
            dirs = dirs
                .iter()
                .filter_map(|d| std::fs::read_dir(d).ok())
                .flat_map(|entries| entries.flatten())
                .filter(|e| {
                    e.path().is_dir()
                        && crate::config::glob_match(segment, &e.file_name().to_string_lossy())
                })
                .map(|e| e.path())
                .collect();
        } else {
            dirs = dirs.into_iter().map(|d| d.join(segment)).collect();
        }
    }
    dirs.sort();
    dirs
}

/// The nearest manifest at or above `manifest` with a `[workspace]` table.
fn workspace_root(
    manifest: &Path,
    cache: &mut ManifestCache,
) -> anyhow::Result<Option<std::path::PathBuf>> {
    let mut dir = manifest.parent();
    while let Some(d) = dir {
        let candidate = d.join("Cargo.toml");
        if cached_document(&candidate, cache)?.is_some_and(|doc| doc.contains_key("workspace")) {
            return Ok(Some(candidate));
        }
        dir = d.parent();
    }
    Ok(None)
}

fn cached_document<'a>(
    path: &Path,
    cache: &'a mut ManifestCache,
) -> anyhow::Result<Option<&'a toml_edit::DocumentMut>> {
    if !cache.cargo.contains_key(path) {
        let doc = if path.exists() {
            Some(CargoAdapter::read_document(path)?)
        } else {
            None
        };
        cache.cargo.insert(path.to_path_buf(), doc);
    }
    Ok(cache.cargo.get(path).and_then(Option::as_ref))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_single_crate() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("Cargo.toml"),
            r#"[package]
name = "mylib"
version = "1.2.3"
edition = "2024"
"#,
        )
        .unwrap();

        let adapter = CargoAdapter;
        let pkg = adapter.detect(dir.path()).unwrap().unwrap();
        assert_eq!(pkg.name, "mylib");
        assert_eq!(pkg.version, Version::new(1, 2, 3));
        assert_eq!(pkg.package_type, PackageType::Cargo);
    }

    #[test]
    fn detect_workspace() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("Cargo.toml"),
            r#"[workspace]
members = ["crates/*"]

[workspace.package]
name = "my-workspace"
version = "0.5.0"
"#,
        )
        .unwrap();

        let adapter = CargoAdapter;
        let pkg = adapter.detect(dir.path()).unwrap().unwrap();
        assert_eq!(pkg.name, "my-workspace");
        assert_eq!(pkg.version, Version::new(0, 5, 0));
        assert_eq!(pkg.package_type, PackageType::CargoWorkspace);
    }

    #[test]
    fn workspace_root_is_parsed_once_per_cache() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Cargo.toml");
        std::fs::write(
            &root,
            "[workspace]\nmembers = [\"a\", \"b\"]\n\n[workspace.dependencies]\nx = { path = \"x\", version = \"1.0.0\" }\n",
        )
        .unwrap();
        for member in ["a", "b"] {
            std::fs::create_dir_all(dir.path().join(member)).unwrap();
            std::fs::write(
                dir.path().join(member).join("Cargo.toml"),
                format!("[package]\nname = \"{member}\"\nversion = \"1.0.0\"\n\n[dependencies]\nx.workspace = true\n"),
            )
            .unwrap();
        }

        let mut cache = ManifestCache::default();
        let a = CargoAdapter
            .dependencies_cached(&dir.path().join("a"), &mut cache)
            .unwrap();
        assert_eq!(a[0].range.as_deref(), Some("1.0.0"));
        assert_eq!(a[0].manifest, root);
        // Only a re-read would see this.
        std::fs::write(&root, "[workspace]\n").unwrap();
        let b = CargoAdapter
            .dependencies_cached(&dir.path().join("b"), &mut cache)
            .unwrap();
        assert_eq!(b[0].range.as_deref(), Some("1.0.0"));
    }

    #[test]
    fn detect_no_cargo_toml() {
        let dir = tempfile::tempdir().unwrap();
        let adapter = CargoAdapter;
        assert!(adapter.detect(dir.path()).unwrap().is_none());
    }

    #[test]
    fn read_write_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let cargo_toml = dir.path().join("Cargo.toml");
        std::fs::write(
            &cargo_toml,
            r#"[package]
name = "mylib"
version = "1.0.0"
edition = "2024"

[dependencies]
serde = "1"
"#,
        )
        .unwrap();

        let adapter = CargoAdapter;
        let v = adapter.read_version(dir.path()).unwrap();
        assert_eq!(v, Version::new(1, 0, 0));

        let new_v = Version::new(1, 1, 0);
        adapter.write_version(dir.path(), &new_v).unwrap();

        let v2 = adapter.read_version(dir.path()).unwrap();
        assert_eq!(v2, Version::new(1, 1, 0));

        // Verify other fields preserved
        let content = std::fs::read_to_string(&cargo_toml).unwrap();
        assert!(content.contains("name = \"mylib\""));
        assert!(content.contains("serde = \"1\""));
        assert!(content.contains("edition = \"2024\""));
    }

    #[test]
    fn write_keeps_the_version_line_comment_and_line_endings() {
        let dir = tempfile::tempdir().unwrap();
        let cargo_toml = dir.path().join("Cargo.toml");
        std::fs::write(
            &cargo_toml,
            "[package]\r\nname = \"mylib\"\r\nversion = \"1.0.0\" # bumped by changesetter\r\nedition = \"2024\"\r\n",
        )
        .unwrap();

        CargoAdapter
            .write_version(dir.path(), &Version::new(1, 1, 0))
            .unwrap();

        assert_eq!(
            std::fs::read_to_string(&cargo_toml).unwrap(),
            "[package]\r\nname = \"mylib\"\r\nversion = \"1.1.0\" # bumped by changesetter\r\nedition = \"2024\"\r\n"
        );
    }

    #[test]
    fn writing_a_dependency_range_keeps_line_endings() {
        let dir = tempfile::tempdir().unwrap();
        let cargo_toml = dir.path().join("Cargo.toml");
        let before = "[package]\r\nname = \"a\"\r\nversion = \"1.0.0\"\r\n\r\n[dependencies]\r\nb = { path = \"../b\", version = \"1.0.0\" }\r\n";
        std::fs::write(&cargo_toml, before).unwrap();

        let dependency = CargoAdapter
            .dependencies(dir.path())
            .unwrap()
            .into_iter()
            .find(|d| d.name == "b")
            .unwrap();
        let after = CargoAdapter
            .edit_dependency_range(before, &dependency, "2.0.0")
            .unwrap();

        assert_eq!(
            after,
            before.replace("version = \"1.0.0\" }", "version = \"2.0.0\" }")
        );
    }

    #[test]
    fn write_workspace_version() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("Cargo.toml"),
            r#"[workspace]
members = ["crates/*"]

[workspace.package]
name = "my-ws"
version = "0.1.0"
"#,
        )
        .unwrap();

        let adapter = CargoAdapter;
        adapter
            .write_version(dir.path(), &Version::new(0, 2, 0))
            .unwrap();
        let v = adapter.read_version(dir.path()).unwrap();
        assert_eq!(v, Version::new(0, 2, 0));
    }

    const ROOT_CRATE_INHERITING: &str = "[package]\nname = \"app\"\nversion.workspace = true # shared\nedition = \"2024\"\n\n[workspace]\nmembers = [\"crates/*\"]\n\n[workspace.package]\nversion = \"1.2.0\"\n";

    #[test]
    fn root_crate_inheriting_its_own_workspace_version_is_released() {
        let dir = tempfile::tempdir().unwrap();
        let cargo_toml = dir.path().join("Cargo.toml");
        std::fs::write(&cargo_toml, ROOT_CRATE_INHERITING).unwrap();

        let pkg = CargoAdapter.detect(dir.path()).unwrap().unwrap();
        assert_eq!(pkg.name, "app");
        assert_eq!(pkg.version, Version::new(1, 2, 0));
        assert_eq!(pkg.package_type, PackageType::CargoWorkspace);

        CargoAdapter
            .write_version(dir.path(), &Version::new(1, 3, 0))
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(&cargo_toml).unwrap(),
            ROOT_CRATE_INHERITING.replace("\"1.2.0\"", "\"1.3.0\"")
        );
        assert_eq!(
            CargoAdapter.read_version(dir.path()).unwrap(),
            Version::new(1, 3, 0)
        );
    }

    #[test]
    fn a_configured_member_inheriting_the_workspace_version_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let cargo_toml = dir.path().join("Cargo.toml");
        std::fs::write(
            &cargo_toml,
            "[package]\nname = \"member\"\nversion.workspace = true\n",
        )
        .unwrap();

        let err = CargoAdapter
            .detect_configured(dir.path())
            .unwrap_err()
            .to_string();
        assert!(err.contains("version.workspace = true"), "{err}");
        assert!(err.contains(&cargo_toml.display().to_string()), "{err}");

        let err = CargoAdapter
            .write_version(dir.path(), &Version::new(1, 0, 0))
            .unwrap_err()
            .to_string();
        assert!(err.contains("version.workspace = true"), "{err}");
        assert_eq!(
            std::fs::read_to_string(&cargo_toml).unwrap(),
            "[package]\nname = \"member\"\nversion.workspace = true\n"
        );
    }

    #[test]
    fn detect_skips_workspace_inherited_version() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("Cargo.toml"),
            r#"[package]
name = "member-crate"
version.workspace = true
edition = "2024"
"#,
        )
        .unwrap();

        let adapter = CargoAdapter;
        assert!(adapter.detect(dir.path()).unwrap().is_none());
    }
}
