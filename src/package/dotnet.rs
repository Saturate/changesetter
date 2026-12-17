use std::path::Path;

use crate::errors::ChangesetterError;
use crate::package::adapter::Adapter;
use crate::package::types::{Package, PackageType, Version, parse_manifest_version};

pub struct DotnetAdapter;

impl DotnetAdapter {
    fn find_csproj(dir: &Path) -> Option<std::path::PathBuf> {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return None;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file()
                && let Some(ext) = path.extension()
                && ext == "csproj"
            {
                return Some(path);
            }
        }
        None
    }

    fn extract_xml_element(content: &str, tag: &str) -> Option<String> {
        let (start, end) = property_span(content, tag)?;
        Some(content[start..end].trim().to_string())
    }

    /// `AssemblyName` comes first so a project that sets both keeps the
    /// name changesets and tags already use.
    fn package_name_from_csproj(content: &str, csproj_path: &Path) -> String {
        for property in ["AssemblyName", "PackageId"] {
            if let Some(name) = Self::extract_xml_element(content, property)
                && !name.is_empty()
            {
                return name;
            }
        }
        csproj_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_string()
    }
}

/// `content` with each `<!-- ... -->` comment blanked out with spaces, so
/// byte offsets still match `content` and markup inside a comment isn't
/// found. An unclosed comment runs to the end, as XML reads it.
fn without_comments(content: &str) -> String {
    let mut out = String::with_capacity(content.len());
    let mut from = 0;
    while let Some(open) = content[from..].find("<!--") {
        let start = from + open;
        let end = content[start + 4..]
            .find("-->")
            .map_or(content.len(), |e| start + 4 + e + 3);
        out.push_str(&content[from..start]);
        out.push_str(&" ".repeat(end - start));
        from = end;
    }
    out.push_str(&content[from..]);
    out
}

/// The byte range of the text of the first `<tag>` element inside a
/// `<PropertyGroup>`, outside comments. Elements elsewhere, like a
/// `<Version>` under a `<PackageReference>`, aren't project properties.
fn property_span(content: &str, tag: &str) -> Option<(usize, usize)> {
    const GROUP: &str = "<PropertyGroup";
    const GROUP_END: &str = "</PropertyGroup>";
    let masked = without_comments(content);
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let mut from = 0;
    while let Some(found) = masked[from..].find(GROUP) {
        let tag_start = from + found + GROUP.len();
        from = tag_start;
        if !masked[tag_start..].starts_with(|c: char| c == '>' || c.is_whitespace()) {
            continue;
        }
        let tag_end = tag_start + masked[tag_start..].find('>')?;
        if masked[..tag_end].ends_with('/') {
            continue;
        }
        let body_start = tag_end + 1;
        let body_end = masked[body_start..]
            .find(GROUP_END)
            .map_or(masked.len(), |i| body_start + i);
        let body = &masked[body_start..body_end];
        if let Some(i) = body.find(&open) {
            let start = body_start + i + open.len();
            let end = body[i + open.len()..].find(&close)? + start;
            return Some((start, end));
        }
        from = body_end;
    }
    None
}

impl Adapter for DotnetAdapter {
    fn detect(&self, path: &Path) -> anyhow::Result<Option<Package>> {
        let csproj_path =
            if path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("csproj") {
                path.to_path_buf()
            } else {
                match Self::find_csproj(path) {
                    Some(p) => p,
                    None => return Ok(None),
                }
            };

        let content =
            std::fs::read_to_string(&csproj_path).map_err(|e| ChangesetterError::ManifestRead {
                path: csproj_path.clone(),
                reason: e.to_string(),
            })?;

        let version_str = match Self::extract_xml_element(&content, "Version") {
            Some(v) if !v.is_empty() => v,
            _ => return Ok(None),
        };

        let name = Self::package_name_from_csproj(&content, &csproj_path);
        let version = parse_manifest_version(&version_str, &csproj_path, "<Version>", Some(&name))?;
        let dir = csproj_path.parent().unwrap_or_else(|| Path::new("."));

        Ok(Some(Package {
            name,
            path: dir.to_path_buf(),
            package_type: PackageType::Dotnet,
            version,
        }))
    }

    fn read_version(&self, path: &Path) -> anyhow::Result<Version> {
        let csproj_path = if path.is_file() {
            path.to_path_buf()
        } else {
            Self::find_csproj(path)
                .ok_or_else(|| anyhow::anyhow!("no .csproj file found in {}", path.display()))?
        };

        let content =
            std::fs::read_to_string(&csproj_path).map_err(|e| ChangesetterError::ManifestRead {
                path: csproj_path.clone(),
                reason: e.to_string(),
            })?;

        let version_str = Self::extract_xml_element(&content, "Version")
            .ok_or_else(|| anyhow::anyhow!("no <Version> found in {}", csproj_path.display()))?;

        Ok(parse_manifest_version(
            &version_str,
            &csproj_path,
            "<Version>",
            None,
        )?)
    }

    fn write_version(&self, path: &Path, version: &Version) -> anyhow::Result<()> {
        let csproj_path = if path.is_file() {
            path.to_path_buf()
        } else {
            Self::find_csproj(path)
                .ok_or_else(|| anyhow::anyhow!("no .csproj file found in {}", path.display()))?
        };

        let content =
            std::fs::read_to_string(&csproj_path).map_err(|e| ChangesetterError::ManifestRead {
                path: csproj_path.clone(),
                reason: e.to_string(),
            })?;

        let Some((start, end)) = property_span(&content, "Version") else {
            anyhow::bail!(
                "no <Version> element in a <PropertyGroup> in {}",
                csproj_path.display()
            );
        };
        let output = format!("{}{version}{}", &content[..start], &content[end..]);

        std::fs::write(&csproj_path, &output).map_err(|e| ChangesetterError::ManifestWrite {
            path: csproj_path,
            reason: e.to_string(),
        })?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIMPLE_CSPROJ: &str = r#"<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup>
    <TargetFramework>net8.0</TargetFramework>
    <Version>1.2.3</Version>
    <AssemblyName>MyLib</AssemblyName>
  </PropertyGroup>
</Project>
"#;

    const WITH_COMMENTS_CSPROJ: &str = r#"<Project Sdk="Microsoft.NET.Sdk">
  <!-- Build configuration -->
  <PropertyGroup Condition="'$(Configuration)' == 'Debug'">
    <OutputPath>bin\Debug</OutputPath>
  </PropertyGroup>

  <PropertyGroup>
    <TargetFramework>net8.0</TargetFramework>
    <!-- Package metadata -->
    <Version>2.0.0</Version>
    <PackageId>My.Cool.Package</PackageId>
    <Authors>Test Author</Authors>
  </PropertyGroup>

  <ItemGroup>
    <PackageReference Include="Newtonsoft.Json" Version="13.0.1" />
  </ItemGroup>
</Project>
"#;

    const NO_VERSION_CSPROJ: &str = r#"<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup>
    <TargetFramework>net8.0</TargetFramework>
  </PropertyGroup>
</Project>
"#;

    #[test]
    fn detect_simple_csproj() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("MyLib.csproj"), SIMPLE_CSPROJ).unwrap();

        let adapter = DotnetAdapter;
        let pkg = adapter.detect(dir.path()).unwrap().unwrap();
        assert_eq!(pkg.name, "MyLib");
        assert_eq!(pkg.version, Version::new(1, 2, 3));
        assert_eq!(pkg.package_type, PackageType::Dotnet);
    }

    #[test]
    fn detect_with_package_id() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("MyLib.csproj"), WITH_COMMENTS_CSPROJ).unwrap();

        let adapter = DotnetAdapter;
        let pkg = adapter.detect(dir.path()).unwrap().unwrap();
        assert_eq!(pkg.name, "My.Cool.Package");
        assert_eq!(pkg.version, Version::new(2, 0, 0));
    }

    #[test]
    fn detect_no_version_returns_none() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("MyLib.csproj"), NO_VERSION_CSPROJ).unwrap();

        let adapter = DotnetAdapter;
        assert!(adapter.detect(dir.path()).unwrap().is_none());
    }

    #[test]
    fn detect_no_csproj_returns_none() {
        let dir = tempfile::tempdir().unwrap();
        let adapter = DotnetAdapter;
        assert!(adapter.detect(dir.path()).unwrap().is_none());
    }

    #[test]
    fn detect_falls_back_to_filename_stem() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("FallbackName.csproj"),
            r#"<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup>
    <Version>0.1.0</Version>
  </PropertyGroup>
</Project>"#,
        )
        .unwrap();

        let adapter = DotnetAdapter;
        let pkg = adapter.detect(dir.path()).unwrap().unwrap();
        assert_eq!(pkg.name, "FallbackName");
    }

    #[test]
    fn read_write_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let csproj = dir.path().join("MyLib.csproj");
        std::fs::write(&csproj, SIMPLE_CSPROJ).unwrap();

        let adapter = DotnetAdapter;
        let v = adapter.read_version(dir.path()).unwrap();
        assert_eq!(v, Version::new(1, 2, 3));

        adapter
            .write_version(dir.path(), &Version::new(2, 0, 0))
            .unwrap();

        let v2 = adapter.read_version(dir.path()).unwrap();
        assert_eq!(v2, Version::new(2, 0, 0));
    }

    #[test]
    fn write_preserves_comments_and_structure() {
        let dir = tempfile::tempdir().unwrap();
        let csproj = dir.path().join("MyLib.csproj");
        std::fs::write(&csproj, WITH_COMMENTS_CSPROJ).unwrap();

        let adapter = DotnetAdapter;
        adapter
            .write_version(dir.path(), &Version::new(3, 0, 0))
            .unwrap();

        let content = std::fs::read_to_string(&csproj).unwrap();
        assert!(content.contains("<Version>3.0.0</Version>"));
        assert!(content.contains("<!-- Build configuration -->"));
        assert!(content.contains("<!-- Package metadata -->"));
        assert!(content.contains("<PackageId>My.Cool.Package</PackageId>"));
        assert!(content.contains("Condition=\"'$(Configuration)' == 'Debug'\""));
        assert!(content.contains("<PackageReference Include=\"Newtonsoft.Json\""));
    }

    #[test]
    fn read_version_from_file_path() {
        let dir = tempfile::tempdir().unwrap();
        let csproj = dir.path().join("MyLib.csproj");
        std::fs::write(&csproj, SIMPLE_CSPROJ).unwrap();

        let adapter = DotnetAdapter;
        let v = adapter.read_version(&csproj).unwrap();
        assert_eq!(v, Version::new(1, 2, 3));
    }

    const VERSIONS_OUTSIDE_PROPERTY_GROUP: &str = r#"<Project Sdk="Microsoft.NET.Sdk">
  <!-- Old scheme: <Version>0.0.2</Version> <PackageId>Old.Id</PackageId> -->
  <ItemGroup>
    <PackageReference Include="Newtonsoft.Json">
      <Version>13.0.1</Version>
    </PackageReference>
  </ItemGroup>
  <PropertyGroup Label="Package">
    <PackageId>Acme.App</PackageId>
    <Version>2.3.4</Version>
  </PropertyGroup>
</Project>
"#;

    #[test]
    fn versions_in_comments_and_item_groups_are_not_the_package_version() {
        let dir = tempfile::tempdir().unwrap();
        let csproj = dir.path().join("App.csproj");
        std::fs::write(&csproj, VERSIONS_OUTSIDE_PROPERTY_GROUP).unwrap();

        let pkg = DotnetAdapter.detect(dir.path()).unwrap().unwrap();
        assert_eq!(pkg.name, "Acme.App");
        assert_eq!(pkg.version, Version::new(2, 3, 4));

        DotnetAdapter
            .write_version(dir.path(), &Version::new(2, 4, 0))
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(&csproj).unwrap(),
            VERSIONS_OUTSIDE_PROPERTY_GROUP.replace("<Version>2.3.4<", "<Version>2.4.0<")
        );
    }

    #[test]
    fn assembly_name_wins_over_package_id() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("App.csproj"),
            "<Project>\n  <PropertyGroup>\n    <AssemblyName>Asm</AssemblyName>\n    <PackageId>Pkg</PackageId>\n    <Version>1.0.0</Version>\n  </PropertyGroup>\n</Project>\n",
        )
        .unwrap();
        assert_eq!(
            DotnetAdapter.detect(dir.path()).unwrap().unwrap().name,
            "Asm"
        );
    }
}
