use std::path::Path;

use crate::errors::ChangesetterError;
use crate::package::adapter::Adapter;
use crate::package::types::{
    ManifestVersionError, Package, PackageType, Version, parse_manifest_version,
};

/// A plain `VERSION` file, for something no other manifest describes, such
/// as a Docker image. Only read for a path listed under `[[package]]`: many
/// repos keep a `VERSION` file that isn't a package of its own.
pub struct VersionFileAdapter;

pub const MANIFEST: &str = "VERSION";

pub(crate) fn read(dir: &Path, name: Option<&str>) -> anyhow::Result<Version> {
    let file = dir.join(MANIFEST);
    parse(&read_text(&file)?, &file, name)
}

pub(crate) fn parse(content: &str, file: &Path, name: Option<&str>) -> anyhow::Result<Version> {
    let text = &content[version_span(content)];
    let version = parse_manifest_version(text, file, "version", name)?;
    if !version.pre.as_deref().is_none_or(is_pre_release) {
        anyhow::bail!(ManifestVersionError {
            manifest: file.to_path_buf(),
            key: "version",
            value: text.to_string(),
            name: name.map(str::to_string),
        });
    }
    Ok(version)
}

/// Whether `dir` has a file named exactly `VERSION`. A path lookup would
/// also find `version` on a file system that ignores case, and git would
/// then never commit what a release writes.
pub(crate) fn exists(dir: &Path) -> bool {
    dir.join(MANIFEST).is_file() && has_exact_name(dir)
}

fn has_exact_name(dir: &Path) -> bool {
    std::fs::read_dir(dir)
        .is_ok_and(|entries| entries.flatten().any(|entry| entry.file_name() == MANIFEST))
}

/// Refuses a `VERSION` that a release can't write, or couldn't read back.
/// `shown` is the file's path for the error.
pub(crate) fn check_writable(dir: &Path, version: &Version, shown: &str) -> anyhow::Result<()> {
    let file = dir.join(MANIFEST);
    if file.is_symlink() {
        anyhow::bail!(
            "{shown} is a symlink, and git wouldn't commit the version written through it. Replace it with a file."
        );
    }
    if file.exists() && !has_exact_name(dir) {
        anyhow::bail!(
            "{shown} can't be written: this file system ignores case, and a file or directory named like it is in the way. Rename that one with `git mv`."
        );
    }
    if file.is_dir() {
        anyhow::bail!("{shown} can't be written because it's a directory");
    }
    if !version.pre.as_deref().is_none_or(is_pre_release) {
        anyhow::bail!(
            "{version} can't be written to {shown}: a pre-release can only have letters, digits, `-` and `.`"
        );
    }
    Ok(())
}

pub(crate) fn write(dir: &Path, version: &Version) -> anyhow::Result<()> {
    let file = dir.join(MANIFEST);
    check_writable(dir, version, &file.display().to_string())?;
    let content = if exists(dir) {
        let mut content = read_text(&file)?;
        content.replace_range(version_span(&content), &version.to_string());
        content
    } else {
        format!("{version}\n")
    };
    std::fs::write(&file, content).map_err(|e| ChangesetterError::ManifestWrite {
        path: file,
        reason: e.to_string(),
    })?;
    Ok(())
}

fn read_text(file: &Path) -> Result<String, ChangesetterError> {
    std::fs::read_to_string(file).map_err(|e| ChangesetterError::ManifestRead {
        path: file.to_path_buf(),
        reason: e.to_string(),
    })
}

fn is_pre_release(pre: &str) -> bool {
    pre.split('.').all(|part| {
        !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

fn version_span(content: &str) -> std::ops::Range<usize> {
    let first_line = content.lines().next().unwrap_or_default();
    let unindented = first_line.trim_start();
    let number = unindented.strip_prefix('v').unwrap_or(unindented);
    let start = first_line.len() - number.len();
    start..start + number.trim_end().len()
}

impl Adapter for VersionFileAdapter {
    fn detect(&self, _path: &Path) -> anyhow::Result<Option<Package>> {
        Ok(None)
    }

    fn detect_configured(&self, path: &Path) -> anyhow::Result<Option<Package>> {
        if !exists(path) {
            return Ok(None);
        }
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let version = read(path, Some(&name))?;
        Ok(Some(Package {
            name,
            path: path.to_path_buf(),
            package_type: PackageType::VersionFile,
            version,
        }))
    }

    fn version_manifest(&self, path: &Path) -> anyhow::Result<std::path::PathBuf> {
        Ok(path.join(MANIFEST))
    }

    fn version_in(&self, content: &str, manifest: &Path) -> anyhow::Result<Version> {
        parse(content, manifest, None)
    }

    fn write_version(&self, path: &Path, version: &Version) -> anyhow::Result<()> {
        write(path, version)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rewritten(content: &str) -> String {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(MANIFEST), content).unwrap();
        VersionFileAdapter
            .write_version(dir.path(), &Version::new(1, 3, 0))
            .unwrap();
        std::fs::read_to_string(dir.path().join(MANIFEST)).unwrap()
    }

    #[test]
    fn write_keeps_the_v_prefix_line_ending_and_later_lines() {
        assert_eq!(rewritten("1.2.0\n"), "1.3.0\n");
        assert_eq!(rewritten("1.2.0"), "1.3.0");
        assert_eq!(
            rewritten("v1.2.0\r\nbuilt by ci\r\n"),
            "v1.3.0\r\nbuilt by ci\r\n"
        );
    }

    #[test]
    fn a_version_file_is_a_package_only_when_configured() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(MANIFEST), "v1.2.0\n").unwrap();

        assert!(VersionFileAdapter.detect(dir.path()).unwrap().is_none());
        let pkg = VersionFileAdapter
            .detect_configured(dir.path())
            .unwrap()
            .unwrap();
        assert_eq!(pkg.version, Version::new(1, 2, 0));
    }

    #[test]
    fn a_version_it_could_not_read_back_is_not_written() {
        let dir = tempfile::tempdir().unwrap();
        let version = Version::parse("1.1.0-beta_1.0").unwrap();
        assert!(
            VersionFileAdapter
                .write_version(dir.path(), &version)
                .is_err()
        );
        assert!(!dir.path().join(MANIFEST).exists());
    }

    #[test]
    fn a_directory_in_the_way_is_named_in_the_error() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(MANIFEST)).unwrap();
        let err = VersionFileAdapter
            .write_version(dir.path(), &Version::new(1, 0, 0))
            .unwrap_err()
            .to_string();
        assert!(err.contains("it's a directory"), "{err}");
    }

    #[test]
    fn a_lowercase_version_file_is_never_taken_for_version() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("version"), "1.2.0\n").unwrap();
        assert!(
            VersionFileAdapter
                .detect_configured(dir.path())
                .unwrap()
                .is_none()
        );

        let ignores_case = dir.path().join(MANIFEST).exists();
        let written = VersionFileAdapter.write_version(dir.path(), &Version::new(1, 3, 0));
        assert_eq!(written.is_err(), ignores_case);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("version")).unwrap(),
            "1.2.0\n"
        );
    }

    #[test]
    fn a_version_that_is_not_semver_names_the_file() {
        let dir = tempfile::tempdir().unwrap();
        for text in [
            "go1.22",
            "1.2.0-rc.1 (build 7)",
            "1.2.0-rc.1+meta",
            "1.2.0-",
            "",
        ] {
            std::fs::write(dir.path().join(MANIFEST), format!("{text}\n")).unwrap();
            let err = VersionFileAdapter
                .detect_configured(dir.path())
                .unwrap_err()
                .to_string();
            assert!(err.contains(text) && err.contains(MANIFEST), "{err}");
        }
        std::fs::write(dir.path().join(MANIFEST), "1.2.0-rc.1\n").unwrap();
        assert!(VersionFileAdapter.detect_configured(dir.path()).is_ok());
    }
}
