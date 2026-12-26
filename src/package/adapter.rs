use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::errors::ChangesetterError;
use crate::package::types::{Package, Version};

pub trait Adapter {
    fn detect(&self, path: &Path) -> anyhow::Result<Option<Package>>;
    /// Detection for a path listed under `[[package]]` in changesetter.toml.
    /// Adapters that skip manifests during auto-detection (e.g. a Godot
    /// project without a version) can accept them here.
    fn detect_configured(&self, path: &Path) -> anyhow::Result<Option<Package>> {
        self.detect(path)
    }
    /// The file holding the version of the package at `path`.
    fn version_manifest(&self, path: &Path) -> anyhow::Result<PathBuf>;
    /// The version in `content`, which `manifest` names in errors.
    fn version_in(&self, content: &str, manifest: &Path) -> anyhow::Result<Version>;
    fn read_version(&self, path: &Path) -> anyhow::Result<Version> {
        let manifest = self.version_manifest(path)?;
        let content =
            std::fs::read_to_string(&manifest).map_err(|e| ChangesetterError::ManifestRead {
                path: manifest.clone(),
                reason: e.to_string(),
            })?;
        self.version_in(&content, &manifest)
    }
    fn write_version(&self, path: &Path, version: &Version) -> anyhow::Result<()>;
    /// Every dependency the package at `path` declares, in-repo or not.
    fn dependencies(&self, _path: &Path) -> anyhow::Result<Vec<Dependency>> {
        Ok(vec![])
    }
    /// `dependencies`, reusing manifests other packages' dependencies
    /// already parsed, such as a workspace root every member inherits from.
    fn dependencies_cached(
        &self,
        path: &Path,
        _cache: &mut ManifestCache,
    ) -> anyhow::Result<Vec<Dependency>> {
        self.dependencies(path)
    }
    /// `content`, the manifest declaring `dependency`, with its range set to
    /// `range` in the manifest's own syntax and any prefix such as
    /// `workspace:` kept. Returns the edited text, so a release can check
    /// every edit applies before it writes any.
    fn edit_dependency_range(
        &self,
        _content: &str,
        _dependency: &Dependency,
        _range: &str,
    ) -> anyhow::Result<String> {
        anyhow::bail!("changesetter can't update dependency ranges in this kind of manifest")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DependencyKind {
    Normal,
    Dev,
    Build,
    Peer,
    Optional,
}

/// One dependency as a manifest declares it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dependency {
    /// The package it refers to, which a renamed Cargo dependency gives
    /// under `package`.
    pub name: String,
    pub kind: DependencyKind,
    /// The version range, without a `workspace:` prefix. `None` when there
    /// is no range to keep current: a path-only crate, `workspace:*`, a
    /// chart from a remote repository.
    pub range: Option<String>,
    /// For a spec with no range of its own that the package manager
    /// replaces when publishing (`workspace:*`, `workspace:^`,
    /// `workspace:~`), the operator it publishes with in front of the
    /// dependency's version: `=`, `^` or `~`.
    pub published_as: Option<&'static str>,
    /// The manifest declaring the range, which for a Cargo dependency with
    /// `workspace = true` is the workspace root's.
    pub manifest: PathBuf,
    /// The table holding it in that manifest, such as `["dev-dependencies"]`.
    pub table: Vec<String>,
    /// Its key in that table.
    pub key: String,
}

/// Manifests parsed while reading dependencies, by path; `None` when there
/// is no file there.
#[derive(Default)]
pub struct ManifestCache {
    pub(crate) cargo: BTreeMap<PathBuf, Option<toml_edit::DocumentMut>>,
}
