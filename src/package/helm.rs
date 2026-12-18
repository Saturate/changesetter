use std::path::Path;

use crate::errors::ChangesetterError;
use crate::package::adapter::{Adapter, Dependency, DependencyKind};
use crate::package::types::{Package, PackageType, Version, parse_manifest_version};

pub struct HelmAdapter;

impl Adapter for HelmAdapter {
    fn detect(&self, path: &Path) -> anyhow::Result<Option<Package>> {
        let chart_yaml = path.join("Chart.yaml");
        if !chart_yaml.exists() {
            return Ok(None);
        }

        let content =
            std::fs::read_to_string(&chart_yaml).map_err(|e| ChangesetterError::ManifestRead {
                path: chart_yaml.clone(),
                reason: e.to_string(),
            })?;

        let doc: serde_yaml::Value =
            serde_yaml::from_str(&content).map_err(|e| ChangesetterError::ManifestRead {
                path: chart_yaml.clone(),
                reason: e.to_string(),
            })?;

        let name = doc
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();

        let version_str = doc
            .get("version")
            .and_then(|v| v.as_str())
            .unwrap_or("0.0.0");

        let version = parse_manifest_version(version_str, &chart_yaml, "version", Some(&name))?;

        Ok(Some(Package {
            name,
            path: path.to_path_buf(),
            package_type: PackageType::Helm,
            version,
        }))
    }

    fn read_version(&self, path: &Path) -> anyhow::Result<Version> {
        let chart_yaml = if path.is_file() {
            path.to_path_buf()
        } else {
            path.join("Chart.yaml")
        };

        let content =
            std::fs::read_to_string(&chart_yaml).map_err(|e| ChangesetterError::ManifestRead {
                path: chart_yaml.clone(),
                reason: e.to_string(),
            })?;

        let doc: serde_yaml::Value =
            serde_yaml::from_str(&content).map_err(|e| ChangesetterError::ManifestRead {
                path: chart_yaml.clone(),
                reason: e.to_string(),
            })?;

        let version_str = doc
            .get("version")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("no version found in {}", chart_yaml.display()))?;

        Ok(parse_manifest_version(
            version_str,
            &chart_yaml,
            "version",
            None,
        )?)
    }

    fn write_version(&self, path: &Path, version: &Version) -> anyhow::Result<()> {
        let chart_yaml = if path.is_file() {
            path.to_path_buf()
        } else {
            path.join("Chart.yaml")
        };

        let content =
            std::fs::read_to_string(&chart_yaml).map_err(|e| ChangesetterError::ManifestRead {
                path: chart_yaml.clone(),
                reason: e.to_string(),
            })?;

        let Some((start, end)) = top_level_version_span(&content) else {
            anyhow::bail!("no version field to update in {}", chart_yaml.display());
        };
        let result = format!("{}{version}{}", &content[..start], &content[end..]);

        std::fs::write(&chart_yaml, &result).map_err(|e| ChangesetterError::ManifestWrite {
            path: chart_yaml,
            reason: e.to_string(),
        })?;

        Ok(())
    }

    fn dependencies(&self, path: &Path) -> anyhow::Result<Vec<Dependency>> {
        let chart_yaml = if path.is_file() {
            path.to_path_buf()
        } else {
            path.join("Chart.yaml")
        };
        if !chart_yaml.exists() {
            return Ok(vec![]);
        }
        let content = std::fs::read_to_string(&chart_yaml)?;
        let doc: serde_yaml::Value = serde_yaml::from_str(&content)?;
        let mut deps = Vec::new();
        if let Some(dep_list) = doc.get("dependencies").and_then(|d| d.as_sequence()) {
            for dep in dep_list {
                let Some(name) = dep.get("name").and_then(|n| n.as_str()) else {
                    continue;
                };
                // Only a chart in this repo is released with this run; a
                // range on a remote chart is about someone else's releases.
                let local = dep
                    .get("repository")
                    .and_then(|r| r.as_str())
                    .is_some_and(|r| r.starts_with("file://"));
                let range = dep
                    .get("version")
                    .and_then(|v| v.as_str())
                    .filter(|_| local)
                    .filter(|r| !crate::package::range::is_any(r))
                    .map(str::to_string);
                deps.push(Dependency {
                    name: name.to_string(),
                    kind: DependencyKind::Normal,
                    range,
                    published_as: None,
                    manifest: chart_yaml.clone(),
                    table: vec!["dependencies".to_string()],
                    key: name.to_string(),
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
        set_chart_dependency_version(content, &dependency.key, range).ok_or_else(|| {
            anyhow::anyhow!(
                "no `version:` line for dependency {} under a block-style `dependencies:` list",
                dependency.key
            )
        })
    }
}

/// `content` with the `version:` of the `dependencies` entry named `name`
/// set to `range`, editing that one line so comments, quoting and the rest
/// of the file stay as written.
fn set_chart_dependency_version(content: &str, name: &str, range: &str) -> Option<String> {
    let lines: Vec<&str> = content.split_inclusive('\n').collect();
    let start = lines.iter().position(|l| l.trim_end() == "dependencies:")? + 1;
    let end = lines[start..]
        .iter()
        .position(|l| {
            let t = l.trim();
            !t.is_empty() && !t.starts_with('#') && !l.starts_with([' ', '\t', '-'])
        })
        .map_or(lines.len(), |i| start + i);
    let item_indent = lines[start..end]
        .iter()
        .find_map(|l| l.trim_start().starts_with("- ").then(|| indent(l)))?;
    let mut item_start = None;
    for i in start..=end {
        let boundary = i == end
            || (lines[i].trim_start().starts_with("- ") && indent(lines[i]) == item_indent);
        if !boundary {
            continue;
        }
        if let Some(from) = item_start {
            let item = from..i;
            let is_named = item
                .clone()
                .any(|j| field(lines[j], "name").is_some_and(|(_, v, _)| unquote(v) == name));
            if is_named {
                let j = item
                    .clone()
                    .find(|j| field(lines[*j], "version").is_some())?;
                let (before, value, after) = field(lines[j], "version")?;
                let quote = value.chars().next().filter(|c| matches!(c, '"' | '\''));
                let new = match quote {
                    Some(q) => format!("{q}{range}{q}"),
                    None => range.to_string(),
                };
                let mut out: String = lines[..j].concat();
                out.push_str(before);
                out.push_str(&new);
                out.push_str(after);
                out.push_str(&lines[j + 1..].concat());
                return Some(out);
            }
        }
        item_start = Some(i);
    }
    None
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

/// A `key: value` line, possibly the `- ` line opening a list item, split
/// into what comes before the value, the value as written, and the rest.
fn field<'a>(line: &'a str, key: &str) -> Option<(&'a str, &'a str, &'a str)> {
    let body = line.trim_start().trim_start_matches("- ").trim_start();
    let after_key = body.strip_prefix(key)?.strip_prefix(':')?;
    let value_start = line.len() - after_key.trim_start().len();
    let rest = &line[value_start..];
    let value_len = match rest.chars().next() {
        Some(q @ ('"' | '\'')) => rest[1..].find(q)? + 2,
        _ => rest
            .find(" #")
            .unwrap_or_else(|| rest.trim_end_matches(['\n', '\r']).len())
            .min(rest.trim_end().len()),
    };
    Some((&line[..value_start], &rest[..value_len], &rest[value_len..]))
}

fn unquote(value: &str) -> &str {
    value.trim().trim_matches(['"', '\''])
}

/// The byte range of the top-level `version:` value, inside its quotes if
/// it has them, so a rewrite keeps the quoting, a trailing comment and the
/// line ending. Only an unindented key counts: an indented `version:`
/// belongs to something nested, like an entry under `dependencies:`.
fn top_level_version_span(content: &str) -> Option<(usize, usize)> {
    let mut offset = 0;
    for line in content.split_inclusive('\n') {
        let line_start = offset;
        offset += line.len();
        let Some(after) = line.strip_prefix("version:") else {
            continue;
        };
        let text = after.trim_end_matches(['\n', '\r']);
        let value = text.trim_start_matches([' ', '\t']);
        let start = line_start + "version:".len() + (text.len() - value.len());
        let whole = value.len();
        let len = match value.chars().next() {
            Some(q @ ('"' | '\'')) => {
                let close = value[1..].find(q)?;
                return Some((start + 1, start + 1 + close));
            }
            _ => value
                .find(" #")
                .or_else(|| value.find("\t#"))
                .unwrap_or(whole),
        };
        let token = value[..len].trim_end_matches([' ', '\t']);
        return (!token.is_empty()).then_some((start, start + token.len()));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chart_dependency_version_is_set_on_its_own_line() {
        let chart = "name: app\nversion: 1.0.0\ndependencies:\n- name: other\n  version: 1.0.0\n- version: '~1.0.0'\n  name: core\n  repository: file://../core\nannotations:\n  version: x\n";
        assert_eq!(
            set_chart_dependency_version(chart, "core", "~2.0.0").unwrap(),
            chart.replace("'~1.0.0'", "'~2.0.0'")
        );
        assert_eq!(
            set_chart_dependency_version(chart, "other", "2.0.0").unwrap(),
            chart.replace(
                "- name: other\n  version: 1.0.0",
                "- name: other\n  version: 2.0.0"
            )
        );
        assert!(set_chart_dependency_version(chart, "missing", "2.0.0").is_none());
    }

    #[test]
    fn detect_helm_chart() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("Chart.yaml"),
            "apiVersion: v2\nname: my-chart\nversion: 1.2.3\nappVersion: \"4.5.6\"\ndescription: A test chart\n",
        )
        .unwrap();

        let adapter = HelmAdapter;
        let pkg = adapter.detect(dir.path()).unwrap().unwrap();
        assert_eq!(pkg.name, "my-chart");
        assert_eq!(pkg.version, Version::new(1, 2, 3));
        assert_eq!(pkg.package_type, PackageType::Helm);
    }

    #[test]
    fn detect_no_chart_yaml() {
        let dir = tempfile::tempdir().unwrap();
        let adapter = HelmAdapter;
        assert!(adapter.detect(dir.path()).unwrap().is_none());
    }

    #[test]
    fn read_write_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let chart_yaml = dir.path().join("Chart.yaml");
        std::fs::write(
            &chart_yaml,
            "apiVersion: v2\nname: my-chart\nversion: 1.0.0\nappVersion: \"2.0.0\"\ndescription: A Helm chart\ntype: application\n",
        )
        .unwrap();

        let adapter = HelmAdapter;
        let v = adapter.read_version(dir.path()).unwrap();
        assert_eq!(v, Version::new(1, 0, 0));

        adapter
            .write_version(dir.path(), &Version::new(1, 1, 0))
            .unwrap();

        let v2 = adapter.read_version(dir.path()).unwrap();
        assert_eq!(v2, Version::new(1, 1, 0));

        let content = std::fs::read_to_string(&chart_yaml).unwrap();
        assert!(
            content.contains("appVersion: \"2.0.0\""),
            "appVersion must not be touched"
        );
        assert!(content.contains("name: my-chart"));
        assert!(content.contains("description: A Helm chart"));
        assert!(content.contains("type: application"));
    }

    #[test]
    fn write_changes_the_chart_version_not_a_dependency_version() {
        let dir = tempfile::tempdir().unwrap();
        let chart_yaml = dir.path().join("Chart.yaml");
        let original = "apiVersion: v2\r\nname: web\r\ndependencies:\r\n  - name: redis\r\n    version: 1.3.0\r\nversion: \"1.2.0\" # chart version\r\nappVersion: \"1.0\"\r\n";
        std::fs::write(&chart_yaml, original).unwrap();

        HelmAdapter
            .write_version(dir.path(), &Version::new(1, 2, 1))
            .unwrap();

        assert_eq!(
            std::fs::read_to_string(&chart_yaml).unwrap(),
            original.replace("\"1.2.0\"", "\"1.2.1\"")
        );
    }

    #[test]
    fn write_preserves_field_order() {
        let dir = tempfile::tempdir().unwrap();
        let chart_yaml = dir.path().join("Chart.yaml");
        let original = "apiVersion: v2\nname: my-chart\nversion: 0.1.0\nappVersion: \"1.0.0\"\n# A comment\ndescription: Test\n";
        std::fs::write(&chart_yaml, original).unwrap();

        let adapter = HelmAdapter;
        adapter
            .write_version(dir.path(), &Version::new(0, 2, 0))
            .unwrap();

        let content = std::fs::read_to_string(&chart_yaml).unwrap();
        let lines: Vec<&str> = content.lines().collect();

        assert_eq!(lines[0], "apiVersion: v2");
        assert_eq!(lines[1], "name: my-chart");
        assert_eq!(lines[2], "version: 0.2.0");
        assert_eq!(lines[3], "appVersion: \"1.0.0\"");
        assert_eq!(lines[4], "# A comment");
        assert_eq!(lines[5], "description: Test");
    }
}
