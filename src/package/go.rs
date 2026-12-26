use std::path::Path;

use crate::errors::ChangesetterError;
use crate::package::adapter::Adapter;
use crate::package::types::{Package, PackageType, Version};
use crate::package::version_file;

/// A Go module. `go.mod` has no version, since Go reads versions from git
/// tags, so the version is kept in a `VERSION` file next to it. A module
/// without one is only a package when `[[package]]` lists it: it then reads
/// as `0.0.0` and the first release creates the file.
pub struct GoAdapter;

pub const MANIFEST: &str = "go.mod";

impl Adapter for GoAdapter {
    fn detect(&self, path: &Path) -> anyhow::Result<Option<Package>> {
        if !version_file::exists(path) {
            return Ok(None);
        }
        self.detect_configured(path)
    }

    fn detect_configured(&self, path: &Path) -> anyhow::Result<Option<Package>> {
        if !path.join(MANIFEST).is_file() {
            return Ok(None);
        }
        let module = module_path(path)?;
        let name = short_name(&module).to_string();
        let version = if version_file::exists(path) {
            version_file::read(path, Some(&name))?
        } else {
            Version::new(0, 0, 0)
        };
        Ok(Some(Package {
            name,
            path: path.to_path_buf(),
            package_type: PackageType::Go,
            version,
        }))
    }

    fn version_manifest(&self, path: &Path) -> anyhow::Result<std::path::PathBuf> {
        Ok(path.join(version_file::MANIFEST))
    }

    fn version_in(&self, content: &str, manifest: &Path) -> anyhow::Result<Version> {
        version_file::parse(content, manifest, None)
    }

    fn write_version(&self, path: &Path, version: &Version) -> anyhow::Result<()> {
        version_file::write(path, version)
    }
}

fn module_path(dir: &Path) -> anyhow::Result<String> {
    let file = dir.join(MANIFEST);
    let content = std::fs::read_to_string(&file).map_err(|e| ChangesetterError::ManifestRead {
        path: file.clone(),
        reason: e.to_string(),
    })?;
    let mut lines = content
        .lines()
        .map(|line| line.split("//").next().unwrap_or_default().trim());
    let directive = lines.by_ref().find_map(|line| {
        line.strip_prefix("module")
            .filter(|rest| rest.starts_with([' ', '\t', '"', '`', '(']))
            .map(str::trim)
    });
    let path = match directive {
        Some("(") => lines.find(|line| !line.is_empty()),
        inline => inline,
    };
    path.map(|path| path.trim_matches(['"', '`']).to_string())
        .filter(|module| !module.is_empty() && module != ")")
        .ok_or_else(|| anyhow::anyhow!("no module line in {}", file.display()))
}

/// Splits a module path into its base and the major version it names:
/// `/vN` from v2 on, or `.vN` from v0 on for `gopkg.in`.
fn split_major(module: &str) -> (&str, Option<u64>) {
    let (separator, lowest) = if module.starts_with("gopkg.in/") {
        (".v", 0)
    } else {
        ("/v", 2)
    };
    module
        .strip_suffix("-unstable")
        .filter(|_| separator == ".v")
        .unwrap_or(module)
        .rsplit_once(separator)
        .and_then(|(base, major)| Some((base, major_number(major)?)))
        .filter(|(_, major)| *major >= lowest)
        .map_or((module, None), |(base, major)| (base, Some(major)))
}

fn major_number(digits: &str) -> Option<u64> {
    let canonical = digits == "0" || !digits.starts_with('0');
    (canonical && digits.bytes().all(|b| b.is_ascii_digit()))
        .then(|| digits.parse().ok())
        .flatten()
}

fn short_name(module: &str) -> &str {
    let (base, _) = split_major(module);
    base.rsplit('/').next().unwrap_or(base)
}

/// The tag the `go` command looks for: `v1.2.3` for a module at the repo
/// root and `sub/dir/v1.2.3` for one below it. A major version directory
/// such as `sub/v2` isn't part of the prefix.
pub fn tag(dir: &str, version: &str) -> String {
    let (parent, last) = dir.rsplit_once('/').unwrap_or(("", dir));
    let major = version.split('.').next().unwrap_or_default();
    let is_major_dir = last
        .strip_prefix('v')
        .is_some_and(|n| n == major && major_number(n).is_some_and(|n| n >= 2));
    match if is_major_dir { parent } else { dir } {
        "" | "." => format!("v{version}"),
        prefix => format!("{prefix}/v{version}"),
    }
}

/// A warning when Go would refuse `version` for the module in `dir`,
/// because its path names another major version. Only a warning: a service
/// nobody imports can release v2 without changing its path.
pub fn major_warning(dir: &Path, name: &str, version: &Version) -> Option<String> {
    let module = module_path(dir).ok()?;
    let (base, named) = split_major(&module);
    let matches = match named {
        Some(major) => major == version.major,
        None => version.major < 2,
    };
    if matches {
        return None;
    }
    let expected = if module.starts_with("gopkg.in/") {
        format!("{base}.v{}", version.major)
    } else if version.major < 2 {
        base.to_string()
    } else {
        format!("{base}/v{}", version.major)
    };
    Some(format!(
        "warning: {name} {version} can't be imported as {module}: Go expects the module path {expected} in go.mod for v{}",
        version.major
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn module(go_mod: &str, version: Option<&str>) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(MANIFEST), go_mod).unwrap();
        if let Some(version) = version {
            std::fs::write(dir.path().join(version_file::MANIFEST), version).unwrap();
        }
        dir
    }

    #[test]
    fn a_module_with_a_version_file_is_detected() {
        let dir = module(
            "// Deprecated: no\nmodule github.com/acme/tools // x\n\ngo 1.24\n",
            Some("1.2.0\n"),
        );
        let pkg = GoAdapter.detect(dir.path()).unwrap().unwrap();
        assert_eq!(pkg.name, "tools");
        assert_eq!(pkg.version, Version::new(1, 2, 0));
        assert_eq!(pkg.package_type, PackageType::Go);
    }

    #[test]
    fn a_module_without_a_version_file_needs_configuration_and_starts_at_zero() {
        let dir = module("module example.com/api\n", None);
        assert!(GoAdapter.detect(dir.path()).unwrap().is_none());
        let pkg = GoAdapter.detect_configured(dir.path()).unwrap().unwrap();
        assert_eq!(pkg.version, Version::new(0, 0, 0));

        GoAdapter
            .write_version(dir.path(), &Version::new(0, 1, 0))
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("VERSION")).unwrap(),
            "0.1.0\n"
        );
    }

    #[test]
    fn a_module_path_in_a_block_or_in_quotes_is_read() {
        for go_mod in [
            "module (\n\t// c\n\texample.com/x\n)\n",
            "module \"example.com/x\"\n",
        ] {
            assert_eq!(
                module_path(module(go_mod, None).path()).unwrap(),
                "example.com/x"
            );
        }
    }

    #[test]
    fn the_name_leaves_out_the_major_version() {
        assert_eq!(short_name("github.com/acme/tools/v2"), "tools");
        assert_eq!(short_name("gopkg.in/yaml.v3"), "yaml");
        assert_eq!(short_name("gopkg.in/yaml.v3-unstable"), "yaml");
        assert_eq!(short_name("example.com/v1"), "v1");
        assert_eq!(short_name("tools"), "tools");
    }

    #[test]
    fn tags_follow_the_module_directory() {
        assert_eq!(tag(".", "1.2.0"), "v1.2.0");
        assert_eq!(tag("services/api", "1.2.0"), "services/api/v1.2.0");
        assert_eq!(tag("api/v2", "2.0.0"), "api/v2.0.0");
        assert_eq!(tag("v2", "2.0.0"), "v2.0.0");
        assert_eq!(tag("api/v2", "3.0.0"), "api/v2/v3.0.0");
        assert_eq!(tag("api/v1", "1.0.0"), "api/v1/v1.0.0");
    }

    #[test]
    fn a_major_version_the_module_path_does_not_name_warns() {
        let warn = |path: &str, version| {
            let dir = module(&format!("module {path}\n"), None);
            major_warning(dir.path(), "x", &version)
        };
        assert_eq!(warn("example.com/x", Version::new(1, 9, 0)), None);
        assert_eq!(warn("example.com/x/v2", Version::new(2, 0, 0)), None);
        assert_eq!(warn("gopkg.in/x.v1", Version::new(1, 0, 0)), None);
        let missing = warn("example.com/x", Version::new(2, 0, 0)).unwrap();
        assert!(missing.contains("example.com/x/v2"), "{missing}");
        let early = warn("example.com/x/v2", Version::new(1, 1, 0)).unwrap();
        assert!(early.contains("path example.com/x in"), "{early}");
    }
}
