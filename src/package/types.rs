use std::fmt;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Option<String>,
}

impl Version {
    pub fn new(major: u64, minor: u64, patch: u64) -> Self {
        Self {
            major,
            minor,
            patch,
            pre: None,
        }
    }

    pub fn parse(s: &str) -> Result<Self, VersionParseError> {
        let (version_part, pre) = match s.split_once('-') {
            Some((v, p)) => (v, Some(p.to_string())),
            None => (s, None),
        };

        let parts: Vec<&str> = version_part.split('.').collect();
        if parts.len() != 3 {
            return Err(VersionParseError(s.to_string()));
        }

        let major = parts[0]
            .parse()
            .map_err(|_| VersionParseError(s.to_string()))?;
        let minor = parts[1]
            .parse()
            .map_err(|_| VersionParseError(s.to_string()))?;
        let patch = parts[2]
            .parse()
            .map_err(|_| VersionParseError(s.to_string()))?;

        Ok(Self {
            major,
            minor,
            patch,
            pre,
        })
    }

    // A pre-release already sits on the release it leads up to: 2.0.0-rc.1
    // carries a major bump, 1.1.0-beta.0 a minor one. Bumping it by a level
    // it already carries releases it instead of skipping past it.
    pub fn bump_major(&self) -> Self {
        if self.pre.is_some() && self.minor == 0 && self.patch == 0 {
            return Self::new(self.major, 0, 0);
        }
        Self::new(self.major + 1, 0, 0)
    }

    pub fn bump_minor(&self) -> Self {
        if self.pre.is_some() && self.patch == 0 {
            return Self::new(self.major, self.minor, 0);
        }
        Self::new(self.major, self.minor + 1, 0)
    }

    pub fn bump_patch(&self) -> Self {
        if self.pre.is_some() {
            return Self::new(self.major, self.minor, self.patch);
        }
        Self::new(self.major, self.minor, self.patch + 1)
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if let Some(pre) = &self.pre {
            write!(f, "-{pre}")?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, thiserror::Error)]
#[error("invalid version string: {0}")]
pub struct VersionParseError(String);

/// A manifest whose version isn't `x.y.z`. Carries the package name, when
/// the manifest has one, so detection can skip an ignored package quietly.
#[derive(Debug, Clone, thiserror::Error)]
#[error(
    "{key} \"{value}\" in {} is not a semver version (expected x.y.z, e.g. \"1.0.0\")",
    manifest.display()
)]
pub struct ManifestVersionError {
    pub manifest: PathBuf,
    pub key: &'static str,
    pub value: String,
    pub name: Option<String>,
}

/// `Version::parse` for the `key` value read from `manifest`, with an error
/// that names the file.
pub(crate) fn parse_manifest_version(
    value: &str,
    manifest: &std::path::Path,
    key: &'static str,
    name: Option<&str>,
) -> Result<Version, ManifestVersionError> {
    Version::parse(value).map_err(|_| ManifestVersionError {
        manifest: manifest.to_path_buf(),
        key,
        value: value.to_string(),
        name: name.map(str::to_string),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PackageType {
    Cargo,
    CargoWorkspace,
    Npm,
    Python,
    Helm,
    Dotnet,
    Godot,
    Go,
    VersionFile,
}

impl PackageType {
    pub fn keeps_version_in_version_file(&self) -> bool {
        matches!(self, PackageType::Go | PackageType::VersionFile)
    }
}

impl fmt::Display for PackageType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PackageType::Cargo => write!(f, "cargo"),
            PackageType::CargoWorkspace => write!(f, "cargo-workspace"),
            PackageType::Npm => write!(f, "npm"),
            PackageType::Python => write!(f, "python"),
            PackageType::Helm => write!(f, "helm"),
            PackageType::Dotnet => write!(f, "dotnet"),
            PackageType::Godot => write!(f, "godot"),
            PackageType::Go => write!(f, "go"),
            PackageType::VersionFile => write!(f, "version-file"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Package {
    pub name: String,
    pub path: PathBuf,
    pub package_type: PackageType,
    pub version: Version,
}

impl Package {
    /// A Go module listed in the config that hasn't had its first release.
    /// Its `0.0.0` is a placeholder, so it has no tag.
    pub fn awaits_first_release(&self) -> bool {
        self.package_type == PackageType::Go && !crate::package::version_file::exists(&self.path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_parse_simple() {
        let v = Version::parse("1.2.3").unwrap();
        assert_eq!(v.major, 1);
        assert_eq!(v.minor, 2);
        assert_eq!(v.patch, 3);
        assert_eq!(v.pre, None);
    }

    #[test]
    fn version_parse_with_pre() {
        let v = Version::parse("1.0.0-rc.1").unwrap();
        assert_eq!(v.major, 1);
        assert_eq!(v.minor, 0);
        assert_eq!(v.patch, 0);
        assert_eq!(v.pre.as_deref(), Some("rc.1"));
    }

    #[test]
    fn version_parse_zero() {
        let v = Version::parse("0.0.0").unwrap();
        assert_eq!(v, Version::new(0, 0, 0));
    }

    #[test]
    fn version_parse_invalid() {
        assert!(Version::parse("1.2").is_err());
        assert!(Version::parse("abc").is_err());
        assert!(Version::parse("1.2.3.4").is_err());
        assert!(Version::parse("").is_err());
    }

    #[test]
    fn version_display() {
        assert_eq!(Version::new(1, 2, 3).to_string(), "1.2.3");

        let mut v = Version::new(1, 0, 0);
        v.pre = Some("beta.2".to_string());
        assert_eq!(v.to_string(), "1.0.0-beta.2");
    }

    #[test]
    fn version_bump_patch() {
        let v = Version::new(1, 2, 3).bump_patch();
        assert_eq!(v, Version::new(1, 2, 4));
    }

    #[test]
    fn version_bump_minor() {
        let v = Version::new(1, 2, 3).bump_minor();
        assert_eq!(v, Version::new(1, 3, 0));
    }

    #[test]
    fn version_bump_major() {
        let v = Version::new(1, 2, 3).bump_major();
        assert_eq!(v, Version::new(2, 0, 0));
    }

    #[test]
    fn bump_releases_a_pre_release_that_already_has_the_level() {
        let v = |s: &str| Version::parse(s).unwrap();
        assert_eq!(v("1.0.1-beta.0").bump_patch(), v("1.0.1"));
        assert_eq!(v("1.0.1-beta.0").bump_minor(), v("1.1.0"));
        assert_eq!(v("1.1.0-beta.0").bump_minor(), v("1.1.0"));
        assert_eq!(v("1.1.0-beta.0").bump_major(), v("2.0.0"));
        assert_eq!(v("2.0.0-rc.1").bump_major(), v("2.0.0"));
        assert_eq!(v("2.0.0-rc.1").bump_minor(), v("2.0.0"));
    }

    #[test]
    fn version_roundtrip() {
        let original = "3.14.159";
        let v = Version::parse(original).unwrap();
        assert_eq!(v.to_string(), original);
    }

    #[test]
    fn version_roundtrip_pre() {
        let original = "1.0.0-alpha.3";
        let v = Version::parse(original).unwrap();
        assert_eq!(v.to_string(), original);
    }
}
