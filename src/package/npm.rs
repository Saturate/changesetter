use std::path::Path;

use serde::Serialize;

use crate::errors::ChangesetterError;
use crate::package::adapter::{Adapter, Dependency, DependencyKind};
use crate::package::text::{uses_crlf, with_line_endings};
use crate::package::types::{Package, PackageType, Version, parse_manifest_version};

pub struct NpmAdapter;

impl Adapter for NpmAdapter {
    fn detect(&self, path: &Path) -> anyhow::Result<Option<Package>> {
        let pkg_json = path.join("package.json");
        if !pkg_json.exists() {
            return Ok(None);
        }

        let content =
            std::fs::read_to_string(&pkg_json).map_err(|e| ChangesetterError::ManifestRead {
                path: pkg_json.clone(),
                reason: e.to_string(),
            })?;

        let json: serde_json::Value =
            serde_json::from_str(&content).map_err(|e| ChangesetterError::ManifestRead {
                path: pkg_json.clone(),
                reason: e.to_string(),
            })?;

        let name = json
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();

        let version_str = json
            .get("version")
            .and_then(|v| v.as_str())
            .unwrap_or("0.0.0");

        let version = parse_manifest_version(version_str, &pkg_json, "version", Some(&name))?;

        Ok(Some(Package {
            name,
            path: path.to_path_buf(),
            package_type: PackageType::Npm,
            version,
        }))
    }

    fn read_version(&self, path: &Path) -> anyhow::Result<Version> {
        let pkg_json = if path.is_file() {
            path.to_path_buf()
        } else {
            path.join("package.json")
        };

        let content =
            std::fs::read_to_string(&pkg_json).map_err(|e| ChangesetterError::ManifestRead {
                path: pkg_json.clone(),
                reason: e.to_string(),
            })?;

        let json: serde_json::Value =
            serde_json::from_str(&content).map_err(|e| ChangesetterError::ManifestRead {
                path: pkg_json.clone(),
                reason: e.to_string(),
            })?;

        let version_str = json
            .get("version")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("no version field in {}", pkg_json.display()))?;

        Ok(parse_manifest_version(
            version_str,
            &pkg_json,
            "version",
            None,
        )?)
    }

    fn write_version(&self, path: &Path, version: &Version) -> anyhow::Result<()> {
        let pkg_json = if path.is_file() {
            path.to_path_buf()
        } else {
            path.join("package.json")
        };

        let content =
            std::fs::read_to_string(&pkg_json).map_err(|e| ChangesetterError::ManifestRead {
                path: pkg_json.clone(),
                reason: e.to_string(),
            })?;

        let mut json: serde_json::Value =
            serde_json::from_str(&content).map_err(|e| ChangesetterError::ManifestRead {
                path: pkg_json.clone(),
                reason: e.to_string(),
            })?;

        // Replacing just the value keeps everything else byte for byte:
        // escapes like `é` or `\/`, inline arrays, line endings. With the
        // key written twice the scanner finds the first and serde keeps the
        // last, so the result is read back before it's kept.
        let new_version = version.to_string();
        let spliced = json_string_span(&content, &["version"]).map(|span| {
            format!(
                "{}\"{new_version}\"{}",
                &content[..span.start],
                &content[span.end..]
            )
        });
        if let Some(output) = spliced
            && serde_json::from_str::<serde_json::Value>(&output)
                .ok()
                .and_then(|v| v.get("version").and_then(|v| v.as_str()).map(str::to_owned))
                .as_deref()
                == Some(new_version.as_str())
        {
            std::fs::write(&pkg_json, output).map_err(|e| ChangesetterError::ManifestWrite {
                path: pkg_json,
                reason: e.to_string(),
            })?;
            return Ok(());
        }

        let indent = detect_indent(&content);
        let had_trailing_newline = content.ends_with('\n');

        json["version"] = serde_json::Value::String(version.to_string());

        let formatter = serde_json::ser::PrettyFormatter::with_indent(indent.as_bytes());
        let mut buf = Vec::new();
        let mut ser = serde_json::Serializer::with_formatter(&mut buf, formatter);
        serde_json::Value::serialize(&json, &mut ser).map_err(|e| {
            ChangesetterError::ManifestWrite {
                path: pkg_json.clone(),
                reason: e.to_string(),
            }
        })?;

        let mut output = String::from_utf8(buf).map_err(|e| ChangesetterError::ManifestWrite {
            path: pkg_json.clone(),
            reason: e.to_string(),
        })?;

        if had_trailing_newline && !output.ends_with('\n') {
            output.push('\n');
        }
        let output = with_line_endings(&output, uses_crlf(&content));

        std::fs::write(&pkg_json, &output).map_err(|e| ChangesetterError::ManifestWrite {
            path: pkg_json,
            reason: e.to_string(),
        })?;

        Ok(())
    }

    fn dependencies(&self, path: &Path) -> anyhow::Result<Vec<Dependency>> {
        let pkg_json = if path.is_file() {
            path.to_path_buf()
        } else {
            path.join("package.json")
        };
        if !pkg_json.exists() {
            return Ok(vec![]);
        }
        let content = std::fs::read_to_string(&pkg_json)?;
        let json: serde_json::Value = serde_json::from_str(&content)?;
        let mut deps = Vec::new();
        for (field, kind) in DEPENDENCY_FIELDS {
            let Some(obj) = json.get(field).and_then(|v| v.as_object()) else {
                continue;
            };
            for (name, spec) in obj {
                deps.push(Dependency {
                    name: name.clone(),
                    kind,
                    range: spec.as_str().and_then(range_of),
                    published_as: spec.as_str().and_then(published_as),
                    manifest: pkg_json.clone(),
                    table: vec![field.to_string()],
                    key: name.clone(),
                });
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
        let keys: Vec<&str> = dependency
            .table
            .iter()
            .map(String::as_str)
            .chain([dependency.key.as_str()])
            .collect();
        let span = json_string_span(content, &keys).ok_or_else(|| {
            anyhow::anyhow!(
                "no {} range for {}",
                dependency.table.join("."),
                dependency.key
            )
        })?;
        let current: String = serde_json::from_str(&content[span.clone()])?;
        let spec = match current.strip_prefix("workspace:") {
            Some(_) => format!("workspace:{range}"),
            None => range.to_string(),
        };
        let mut output = content.to_string();
        output.replace_range(span, &serde_json::to_string(&spec)?);
        Ok(output)
    }
}

const DEPENDENCY_FIELDS: [(&str, DependencyKind); 4] = [
    ("dependencies", DependencyKind::Normal),
    ("devDependencies", DependencyKind::Dev),
    ("peerDependencies", DependencyKind::Peer),
    ("optionalDependencies", DependencyKind::Optional),
];

/// The range in a dependency spec. `workspace:*`, `workspace:^` and
/// `workspace:~` always take the local copy, so they have none to keep
/// current; neither has `*`.
fn range_of(spec: &str) -> Option<String> {
    let range = spec.strip_prefix("workspace:").unwrap_or(spec).trim();
    if matches!(range, "^" | "~") || crate::package::range::is_any(range) {
        return None;
    }
    Some(range.to_string())
}

/// The operator a `workspace:` shorthand is published with.
fn published_as(spec: &str) -> Option<&'static str> {
    match spec.strip_prefix("workspace:")?.trim() {
        "*" => Some("="),
        "^" => Some("^"),
        "~" => Some("~"),
        _ => None,
    }
}

/// Where the string value at `keys` sits in `json`, quotes included, so it
/// can be replaced without reformatting the rest of the file.
fn json_string_span(json: &str, keys: &[&str]) -> Option<std::ops::Range<usize>> {
    let mut scanner = JsonScanner {
        bytes: json.as_bytes(),
        pos: 0,
    };
    scanner.find(keys)
}

struct JsonScanner<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl JsonScanner<'_> {
    fn skip_ws(&mut self) {
        while self
            .bytes
            .get(self.pos)
            .is_some_and(|b| b.is_ascii_whitespace())
        {
            self.pos += 1;
        }
    }

    fn eat(&mut self, byte: u8) -> Option<()> {
        self.skip_ws();
        (self.bytes.get(self.pos) == Some(&byte)).then(|| self.pos += 1)
    }

    /// The span of the string starting at the cursor, quotes included.
    fn string(&mut self) -> Option<std::ops::Range<usize>> {
        self.skip_ws();
        let start = self.pos;
        self.eat(b'"')?;
        loop {
            match self.bytes.get(self.pos)? {
                b'\\' => self.pos += 2,
                b'"' => {
                    self.pos += 1;
                    return Some(start..self.pos);
                }
                _ => self.pos += 1,
            }
        }
    }

    fn skip_value(&mut self) -> Option<()> {
        self.skip_ws();
        match self.bytes.get(self.pos)? {
            b'"' => self.string().map(|_| ()),
            b'{' | b'[' => {
                let mut depth = 0usize;
                loop {
                    match self.bytes.get(self.pos)? {
                        b'"' => {
                            self.string()?;
                            continue;
                        }
                        b'{' | b'[' => depth += 1,
                        b'}' | b']' => {
                            depth -= 1;
                            if depth == 0 {
                                self.pos += 1;
                                return Some(());
                            }
                        }
                        _ => {}
                    }
                    self.pos += 1;
                }
            }
            _ => {
                while self
                    .bytes
                    .get(self.pos)
                    .is_some_and(|b| !matches!(b, b',' | b'}' | b']'))
                {
                    self.pos += 1;
                }
                Some(())
            }
        }
    }

    fn find(&mut self, keys: &[&str]) -> Option<std::ops::Range<usize>> {
        let (first, rest) = keys.split_first()?;
        self.eat(b'{')?;
        loop {
            self.skip_ws();
            if self.bytes.get(self.pos) == Some(&b'}') {
                return None;
            }
            let key = self.string()?;
            let key: String = serde_json::from_slice(&self.bytes[key]).ok()?;
            self.eat(b':')?;
            if key == *first {
                if rest.is_empty() {
                    self.skip_ws();
                    return self.string();
                }
                return self.find(rest);
            }
            self.skip_value()?;
            self.skip_ws();
            if self.bytes.get(self.pos) == Some(&b',') {
                self.pos += 1;
            }
        }
    }
}

fn detect_indent(content: &str) -> String {
    for line in content.lines().skip(1) {
        if line.starts_with('\t') {
            return "\t".to_string();
        }
        let spaces = line.len() - line.trim_start_matches(' ').len();
        if spaces > 0 {
            return " ".repeat(spaces);
        }
    }
    "  ".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_npm_package() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("package.json"),
            r#"{
  "name": "@myorg/utils",
  "version": "2.1.0"
}
"#,
        )
        .unwrap();

        let adapter = NpmAdapter;
        let pkg = adapter.detect(dir.path()).unwrap().unwrap();
        assert_eq!(pkg.name, "@myorg/utils");
        assert_eq!(pkg.version, Version::new(2, 1, 0));
        assert_eq!(pkg.package_type, PackageType::Npm);
    }

    #[test]
    fn dependency_range_is_replaced_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let pkg_json = dir.path().join("package.json");
        let content = "{\r\n\t\"name\": \"b\", \"files\": [\"dist\", {\"x\": \"}\\\"\"}],\r\n\t\"devDependencies\": {\"a\": \"^1.0.0\"},\r\n\t\"dependencies\": { \"z\": 1, \"a\" : \"workspace:~1.0.0\" }\r\n}";
        std::fs::write(&pkg_json, content).unwrap();

        let deps = NpmAdapter.dependencies(dir.path()).unwrap();
        let normal = deps
            .iter()
            .find(|d| d.kind == DependencyKind::Normal && d.name == "a")
            .unwrap();
        assert_eq!(normal.range.as_deref(), Some("~1.0.0"));
        assert_eq!(
            NpmAdapter
                .edit_dependency_range(content, normal, "~2.0.0")
                .unwrap(),
            content.replace("workspace:~1.0.0", "workspace:~2.0.0")
        );
    }

    #[test]
    fn workspace_shorthands_and_star_have_no_range() {
        assert_eq!(range_of("workspace:*"), None);
        assert_eq!(range_of("workspace:^"), None);
        assert_eq!(range_of("*"), None);
        assert_eq!(range_of("workspace:^1.2.0").as_deref(), Some("^1.2.0"));
    }

    #[test]
    fn detect_no_package_json() {
        let dir = tempfile::tempdir().unwrap();
        let adapter = NpmAdapter;
        assert!(adapter.detect(dir.path()).unwrap().is_none());
    }

    #[test]
    fn read_write_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let pkg_json = dir.path().join("package.json");
        std::fs::write(
            &pkg_json,
            r#"{
  "name": "my-app",
  "version": "1.0.0",
  "description": "A test app",
  "main": "index.js"
}
"#,
        )
        .unwrap();

        let adapter = NpmAdapter;
        let v = adapter.read_version(dir.path()).unwrap();
        assert_eq!(v, Version::new(1, 0, 0));

        adapter
            .write_version(dir.path(), &Version::new(1, 1, 0))
            .unwrap();

        let v2 = adapter.read_version(dir.path()).unwrap();
        assert_eq!(v2, Version::new(1, 1, 0));

        let content = std::fs::read_to_string(&pkg_json).unwrap();
        assert!(content.contains("\"name\": \"my-app\""));
        assert!(content.contains("\"main\": \"index.js\""));
        assert!(content.ends_with('\n'));
    }

    #[test]
    fn preserves_two_space_indent() {
        let dir = tempfile::tempdir().unwrap();
        let pkg_json = dir.path().join("package.json");
        std::fs::write(
            &pkg_json,
            "{\n  \"name\": \"test\",\n  \"version\": \"1.0.0\"\n}\n",
        )
        .unwrap();

        let adapter = NpmAdapter;
        adapter
            .write_version(dir.path(), &Version::new(2, 0, 0))
            .unwrap();

        let content = std::fs::read_to_string(&pkg_json).unwrap();
        assert!(content.contains("\n  \""));
    }

    #[test]
    fn write_changes_only_the_version_value() {
        let dir = tempfile::tempdir().unwrap();
        let pkg_json = dir.path().join("package.json");
        let before = "{\r\n  \"name\": \"caf\\u00e9\",\r\n  \"config\": {\"version\": \"9.9.9\"},\r\n  \"version\" : \"1.0.0\",\r\n  \"homepage\": \"https:\\/\\/x\",\r\n  \"keywords\": [ \"a\",\"b\" ]\r\n}\r\n";
        std::fs::write(&pkg_json, before).unwrap();

        NpmAdapter
            .write_version(dir.path(), &Version::new(1, 0, 1))
            .unwrap();

        assert_eq!(
            std::fs::read_to_string(&pkg_json).unwrap(),
            before.replace("\"version\" : \"1.0.0\"", "\"version\" : \"1.0.1\"")
        );
    }

    #[test]
    fn write_with_a_duplicated_version_key_changes_the_one_that_is_read() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"name": "w", "version": "1.0.1", "x": 1, "version": "1.0.0"}"#,
        )
        .unwrap();

        NpmAdapter
            .write_version(dir.path(), &Version::new(1, 0, 1))
            .unwrap();

        assert_eq!(
            NpmAdapter.read_version(dir.path()).unwrap(),
            Version::new(1, 0, 1)
        );
    }

    #[test]
    fn write_with_the_version_key_repeated_at_the_same_value_changes_the_one_read() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"name": "w", "version": "1.0.0", "x": 1, "version": "1.0.0"}"#,
        )
        .unwrap();

        NpmAdapter
            .write_version(dir.path(), &Version::new(1, 0, 1))
            .unwrap();

        assert_eq!(
            NpmAdapter.read_version(dir.path()).unwrap(),
            Version::new(1, 0, 1)
        );
    }

    #[test]
    fn write_adds_a_missing_version_in_the_file_line_endings() {
        let dir = tempfile::tempdir().unwrap();
        let pkg_json = dir.path().join("package.json");
        std::fs::write(&pkg_json, "{\r\n  \"name\": \"x\"\r\n}\r\n").unwrap();

        NpmAdapter
            .write_version(dir.path(), &Version::new(0, 1, 0))
            .unwrap();

        assert_eq!(
            std::fs::read_to_string(&pkg_json).unwrap(),
            "{\r\n  \"name\": \"x\",\r\n  \"version\": \"0.1.0\"\r\n}\r\n"
        );
    }

    #[test]
    fn preserves_four_space_indent() {
        let dir = tempfile::tempdir().unwrap();
        let pkg_json = dir.path().join("package.json");
        std::fs::write(
            &pkg_json,
            "{\n    \"name\": \"test\",\n    \"version\": \"1.0.0\"\n}\n",
        )
        .unwrap();

        let adapter = NpmAdapter;
        adapter
            .write_version(dir.path(), &Version::new(2, 0, 0))
            .unwrap();

        let content = std::fs::read_to_string(&pkg_json).unwrap();
        assert!(content.contains("\n    \""));
    }
}
