use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use crate::package::PackageType;
use serde::Deserialize;

use crate::errors::ChangesetterError;

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct Config {
    #[serde(rename = "package")]
    pub packages: Vec<PackageConfig>,
    #[serde(rename = "groups")]
    pub groups: BTreeMap<String, GroupConfig>,
    pub ignore: Vec<String>,
    pub update_internal_dependencies: Option<String>,
    pub changeset_dir: Option<String>,
    pub changelog: ChangelogConfig,
    pub tag: TagConfig,
    pub release: ReleaseConfig,
    pub hooks: HooksConfig,
    pub version_pr: VersionPrConfig,
}

/// `[version_pr]`: how the version PR's description is written.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(try_from = "RawVersionPr")]
pub struct VersionPrConfig {
    pub template: TemplateSource,
    /// Globs over a package's name or path, in the order their details are
    /// kept when the description is too long: later groups are cut first.
    pub priority: Vec<String>,
    /// Globs over a package's name or path for packages listed without a
    /// details section.
    pub concise: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TemplateSource {
    Preset(Preset),
    Inline(String),
    /// Relative to the repository root.
    File(String),
}

impl Default for TemplateSource {
    fn default() -> Self {
        Self::Preset(Preset::Sections)
    }
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Preset {
    Sections,
    Table,
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct RawVersionPr {
    preset: Option<Preset>,
    template: Option<String>,
    template_file: Option<String>,
    priority: Vec<String>,
    concise: Vec<String>,
}

impl TryFrom<RawVersionPr> for VersionPrConfig {
    type Error = String;

    fn try_from(raw: RawVersionPr) -> Result<Self, Self::Error> {
        let template = match (raw.preset, raw.template, raw.template_file) {
            (None, None, None) => TemplateSource::default(),
            (Some(preset), None, None) => TemplateSource::Preset(preset),
            (None, Some(inline), None) if inline.trim().is_empty() => {
                return Err("[version_pr]: template is empty".to_string());
            }
            (None, Some(inline), None) => TemplateSource::Inline(inline),
            (None, None, Some(file)) if file.trim().is_empty() => {
                return Err("[version_pr]: template_file is empty".to_string());
            }
            (None, None, Some(file)) => TemplateSource::File(file),
            _ => {
                return Err(
                    "[version_pr]: set only one of preset, template and template_file".to_string(),
                );
            }
        };
        Ok(Self {
            template,
            priority: raw.priority,
            concise: raw.concise,
        })
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct PackageConfig {
    pub name: String,
    pub path: String,
    #[serde(rename = "type")]
    pub package_type: Option<String>,
    pub members: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct GroupConfig {
    pub fixed: Vec<String>,
    pub linked: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct ChangelogConfig {
    pub file: String,
    pub per_package: bool,
    pub none_bump: String,
    pub none_bump_file: Option<String>,
    pub none_bump_heading: String,
    /// Group a version's entries by conventional type, using the default
    /// groups unless `groups` lists its own.
    pub group: bool,
    /// Ordered groups for a grouped changelog. Listing any turns grouping on.
    pub groups: Vec<ChangelogGroup>,
    /// Link each grouped entry to its pull request and commit, and turn
    /// issue references into links.
    pub links: bool,
    /// The repository's web URL for links. Read from the `origin` remote
    /// when `links` is on and this isn't set.
    pub repo_url: Option<String>,
    /// Extra issue references to link, like `PROJ-42` to a tracker.
    pub issue_links: Vec<IssueLink>,
    /// A package bumped by a dependency cascade gets the entries of the
    /// changesets behind the cascade, instead of a list of bumped versions.
    /// For repos where the dependent's changelog is the one people read.
    pub include_dependencies: bool,
    /// A minijinja template for the text under each new version heading.
    pub template: Option<String>,
    /// The same, read from this path relative to the repo root.
    pub template_file: Option<String>,
}

/// Where a changelog template comes from, when there is one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangelogTemplate<'a> {
    Inline(&'a str),
    File(&'a str),
}

/// One `[[changelog.issue_links]]` entry: `prefix` followed by digits links
/// to `url` with `{id}` replaced by the digits.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct IssueLink {
    pub prefix: String,
    pub url: String,
}

/// One `[[changelog.groups]]` entry. An entry goes to the first group it
/// matches: its type is in `types` (or `types` is empty) and its summary
/// matches `match` (or there's no `match`).
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ChangelogGroup {
    pub title: String,
    #[serde(default)]
    pub types: Vec<String>,
    /// A case-insensitive glob (`*`, `?`) over the entry's summary.
    #[serde(default, rename = "match")]
    pub pattern: Option<String>,
    /// Matching entries are left out of the changelog. They still count
    /// towards the bump.
    #[serde(default)]
    pub skip: bool,
    /// A glob over the package an entry was copied from by
    /// `include_dependencies`. A package's own entries never match a group
    /// with `from`.
    #[serde(default)]
    pub from: Option<String>,
}

impl ChangelogConfig {
    /// Whether version sections are grouped by type. Groups that only take
    /// entries copied from dependencies (`from`) don't group the package's
    /// own entries, which then read as in an ungrouped changelog.
    pub fn is_grouped(&self) -> bool {
        self.group || self.groups.iter().any(|g| g.from.is_none())
    }

    /// The `from` groups of a changelog that isn't grouped by type: they get
    /// headings of their own after the ungrouped entries.
    pub fn from_groups(&self) -> Vec<&ChangelogGroup> {
        if self.is_grouped() {
            return Vec::new();
        }
        self.groups.iter().filter(|g| g.from.is_some()).collect()
    }
}

impl ChangelogConfig {
    /// The configured template; `Config::load` has checked that at most one
    /// source is set and that it isn't empty.
    pub fn template(&self) -> Option<ChangelogTemplate<'_>> {
        match (&self.template, &self.template_file) {
            (Some(inline), _) => Some(ChangelogTemplate::Inline(inline)),
            (None, Some(file)) => Some(ChangelogTemplate::File(file)),
            (None, None) => None,
        }
    }
}

impl Default for ChangelogConfig {
    fn default() -> Self {
        Self {
            file: "CHANGELOG.md".to_string(),
            per_package: false,
            none_bump: "section".to_string(),
            none_bump_file: None,
            none_bump_heading: "Internal".to_string(),
            group: false,
            groups: Vec::new(),
            links: false,
            repo_url: None,
            issue_links: Vec::new(),
            include_dependencies: false,
            template: None,
            template_file: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct TagConfig {
    pub format: Option<String>,
    /// Globs over a package's name or repo-relative path. Matching packages
    /// are still versioned and get changelogs, but never a git tag.
    pub skip: Vec<String>,
}

impl TagConfig {
    /// Whether a package is left untagged. `path` is relative to the repo
    /// root with `/` separators, `.` for the root itself.
    pub fn is_skipped(&self, name: &str, path: &str) -> bool {
        self.skip
            .iter()
            .any(|pattern| glob_match(pattern, name) || glob_match(pattern, path))
    }

    /// The tag for a package's version, or `None` when `skip` leaves it
    /// untagged.
    pub fn tag_for(
        &self,
        name: &str,
        path: &str,
        package_type: Option<&PackageType>,
        version: &str,
        is_monorepo: bool,
    ) -> Option<String> {
        // A nameless package in a monorepo is a workspace root like
        // `{"private": true}`: no changeset can name it, and its tag would
        // be `@v0.0.0`.
        if self.is_skipped(name, path) || (is_monorepo && name.is_empty()) {
            return None;
        }
        Some(self.format_tag(name, path, package_type, version, is_monorepo))
    }

    pub fn format_tag(
        &self,
        name: &str,
        path: &str,
        package_type: Option<&PackageType>,
        version: &str,
        is_monorepo: bool,
    ) -> String {
        if let Some(fmt) = &self.format {
            return fmt.replace("{name}", name).replace("{version}", version);
        }
        if package_type == Some(&PackageType::Go) {
            return crate::package::go::tag(path, version);
        }
        if is_monorepo {
            format!("{name}@v{version}")
        } else {
            format!("v{version}")
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct ReleaseConfig {
    pub commit_message: String,
    pub tag_annotated: bool,
}

impl Default for ReleaseConfig {
    fn default() -> Self {
        Self {
            commit_message: "chore: release {versions}".to_string(),
            tag_annotated: true,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct HooksConfig {
    pub post_bump: Vec<String>,
}

impl Config {
    /// Whether `name` matches an `ignore` entry. Entries are glob patterns
    /// where `*` matches any run of characters (including none) and `?`
    /// matches one character; an entry without either must match exactly.
    pub fn is_ignored(&self, name: &str) -> bool {
        self.ignore.iter().any(|pattern| glob_match(pattern, name))
    }

    pub fn load(repo_root: &Path) -> anyhow::Result<Self> {
        let config_path = repo_root.join("changesetter.toml");
        if !config_path.exists() {
            return Ok(Self::default());
        }

        let content = std::fs::read_to_string(&config_path)?;
        let mut config: Config = toml_edit::de::from_str(&content)?;
        config.changeset_dir = config
            .changeset_dir
            .map(|dir| validate_changeset_dir(&dir))
            .transpose()?;
        validate_changelog_groups(&config.changelog)?;
        validate_issue_links(&config.changelog)?;
        validate_changelog_template(&config.changelog)?;
        if config.changelog.links && config.changelog.repo_url.is_none() {
            config.changelog.repo_url =
                crate::git::run_git(repo_root, &["remote", "get-url", "origin"])
                    .ok()
                    .flatten()
                    .map(|url| url.trim().to_string())
                    .filter(|url| !url.is_empty());
        }
        Ok(config)
    }

    pub fn changeset_dir(&self, repo_root: &Path) -> PathBuf {
        match &self.changeset_dir {
            Some(dir) => repo_root.join(dir),
            None => repo_root.join(".changeset"),
        }
    }

    pub fn changeset_dir_relative(&self) -> &str {
        match &self.changeset_dir {
            Some(dir) => dir.as_str(),
            None => ".changeset",
        }
    }
}

pub(crate) fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0, 0);
    // Position of the last `*` and the text index it is currently matched up to.
    let mut star: Option<(usize, usize)> = None;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if let Some((sp, st)) = star {
            // Let the last `*` swallow one more character and retry.
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

// A group with the none-bump heading's title would put two sections of that
// name in one version, and the none-bump one is found by its title when an
// Unreleased section is folded.
fn validate_changelog_groups(changelog: &ChangelogConfig) -> anyhow::Result<()> {
    if changelog.groups.iter().any(|g| g.title.trim().is_empty()) {
        anyhow::bail!("[[changelog.groups]] entries need a non-empty title");
    }
    if !changelog.include_dependencies
        && let Some(g) = changelog.groups.iter().find(|g| g.from.is_some())
    {
        anyhow::bail!(
            "[[changelog.groups]] \"{}\" has `from`, which only matches entries copied from dependencies; set include_dependencies = true",
            g.title
        );
    }
    let none = changelog.none_bump_heading.trim();
    if let Some(g) = changelog
        .from_groups()
        .into_iter()
        .find(|g| g.title.trim() == none)
    {
        anyhow::bail!(
            "none_bump_heading \"{none}\" is also the [[changelog.groups]] title \"{}\"; give the none_bump_heading another name",
            g.title
        );
    }
    if !changelog.is_grouped() {
        return Ok(());
    }
    let none = changelog.none_bump_heading.trim();
    let groups = crate::changelog::groups::groups(changelog);
    let titles = groups
        .iter()
        .map(|g| g.title.trim())
        .chain([crate::changelog::groups::FALLBACK_TITLE]);
    for title in titles {
        if title == none {
            let source = if title == crate::changelog::groups::FALLBACK_TITLE {
                "the group for entries no other group takes"
            } else if changelog.groups.iter().any(|g| g.title.trim() == title) {
                "a [[changelog.groups]] title"
            } else {
                "one of the default groups (group = true)"
            };
            anyhow::bail!(
                "none_bump_heading \"{none}\" is also {source}; give the none_bump_heading another name"
            );
        }
    }
    Ok(())
}

fn validate_changelog_template(changelog: &ChangelogConfig) -> anyhow::Result<()> {
    match (&changelog.template, &changelog.template_file) {
        (Some(_), Some(_)) => {
            anyhow::bail!("[changelog]: set only one of template and template_file")
        }
        (Some(t), None) if t.trim().is_empty() => anyhow::bail!("[changelog]: template is empty"),
        (None, Some(f)) if f.trim().is_empty() => {
            anyhow::bail!("[changelog]: template_file is empty")
        }
        _ => Ok(()),
    }
}

fn validate_issue_links(changelog: &ChangelogConfig) -> anyhow::Result<()> {
    for link in &changelog.issue_links {
        if link.prefix.is_empty() || link.prefix.chars().any(char::is_whitespace) {
            anyhow::bail!(
                "[[changelog.issue_links]] prefix {:?} must be non-empty with no spaces",
                link.prefix
            );
        }
        if !link.url.contains("{id}") {
            anyhow::bail!(
                "[[changelog.issue_links]] url {:?} needs an {{id}} placeholder",
                link.url
            );
        }
    }
    if let Some(url) = &changelog.repo_url
        && crate::changelog::links::Repo::parse(url).is_none()
    {
        anyhow::bail!("[changelog] repo_url {url:?} isn't a repository URL");
    }
    Ok(())
}

// The dir is used both as a filesystem path and as a git pathspec, so it has
// to stay inside the repo and must not end in `/` (callers append their own).
fn validate_changeset_dir(dir: &str) -> Result<String, ChangesetterError> {
    let invalid = |reason: &str| ChangesetterError::InvalidChangesetDir {
        dir: dir.to_string(),
        reason: reason.to_string(),
    };

    // `\` is a separator on Windows and a plain character elsewhere, so the
    // same config would point at different directories per platform.
    if dir.contains('\\') {
        return Err(invalid("must use `/` as the path separator"));
    }

    // Rebuilt from its parts, so `./changes` and `changes/` read as `changes`,
    // the way git prints paths.
    let mut parts = Vec::new();
    for component in Path::new(dir).components() {
        match component {
            Component::Prefix(_) | Component::RootDir => {
                return Err(invalid("must be a relative path inside the repository"));
            }
            Component::ParentDir => {
                return Err(invalid("must not contain `..`"));
            }
            Component::Normal(part) => parts.push(part.to_string_lossy().into_owned()),
            Component::CurDir => {}
        }
    }

    if parts.is_empty() {
        return Err(invalid("must name a directory below the repository root"));
    }

    Ok(parts.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nameless_monorepo_package_has_no_tag() {
        let tag = TagConfig::default();
        assert_eq!(tag.tag_for("", ".", None, "0.0.0", true), None);
        assert_eq!(
            tag.tag_for("", ".", None, "1.0.0", false).as_deref(),
            Some("v1.0.0")
        );
    }

    #[test]
    fn glob_match_patterns() {
        assert!(glob_match("examples", "examples"));
        assert!(!glob_match("examples", "examples2"));
        assert!(glob_match("*_core", "voxkit_core"));
        assert!(glob_match("*_core", "_core"));
        assert!(!glob_match("*_core", "voxkit_gd"));
        assert!(glob_match("mod-*-gd", "mod-a-b-gd"));
        assert!(glob_match("v?", "v1"));
        assert!(!glob_match("v?", "v"));
        assert!(glob_match("*", ""));
        assert!(glob_match("a*b*c", "aXXbYYbc"));
        assert!(!glob_match("a*b*c", "aXXbYY"));
        assert!(glob_match("", ""));
        assert!(!glob_match("", "x"));
        assert!(!glob_match("*_core", ""));
    }

    #[test]
    fn is_ignored_uses_globs() {
        let config = Config {
            ignore: vec!["".into(), "tools".into(), "*_core".into()],
            ..Default::default()
        };
        assert!(config.is_ignored(""));
        assert!(config.is_ignored("tools"));
        assert!(config.is_ignored("weapons_core"));
        assert!(!config.is_ignored("slopocalypse"));
    }

    #[test]
    fn tag_skip_matches_name_or_path() {
        let tag = TagConfig {
            format: None,
            skip: vec!["packages/*".into(), "@scope/internal-*".into()],
        };
        assert!(tag.is_skipped("@scope/ui", "packages/ui"));
        assert!(tag.is_skipped("@scope/internal-tool", "tools/x"));
        assert!(!tag.is_skipped("@scope/web", "apps/web"));
        assert_eq!(
            tag.tag_for("@scope/ui", "packages/ui", None, "1.0.0", true),
            None
        );
        assert_eq!(
            tag.tag_for("@scope/web", "apps/web", None, "1.0.0", true)
                .as_deref(),
            Some("@scope/web@v1.0.0")
        );
    }

    #[test]
    fn tag_skip_defaults_to_empty() {
        let config = Config::default();
        assert!(config.tag.skip.is_empty());
        assert!(!config.tag.is_skipped("anything", "."));
    }

    #[test]
    fn default_config() {
        let config = Config::default();
        assert!(config.packages.is_empty());
        assert!(config.ignore.is_empty());
        assert!(config.changeset_dir.is_none());
        assert_eq!(config.changeset_dir_relative(), ".changeset");
        assert_eq!(config.changelog.file, "CHANGELOG.md");
        assert!(!config.changelog.per_package);
        assert_eq!(config.changelog.none_bump, "section");
        assert_eq!(config.changelog.none_bump_heading, "Internal");
        assert!(config.release.tag_annotated);
        assert_eq!(config.release.commit_message, "chore: release {versions}");
    }

    #[test]
    fn load_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config::load(dir.path()).unwrap();
        assert!(config.packages.is_empty());
    }

    #[test]
    fn load_full_config() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("changesetter.toml"),
            r#"
ignore = ["examples"]
update_internal_dependencies = "patch"

[[package]]
name = "mylib"
path = "crates/mylib"
type = "cargo"

[[package]]
name = "my-frontend"
path = "apps/web"
type = "npm"

[groups.core]
fixed = ["core-lib", "core-macros"]

[changelog]
file = "CHANGELOG.md"
per_package = true
none_bump = "section"
none_bump_heading = "Other"

[tag]
format = "{name}@v{version}"

[release]
commit_message = "release: {versions}"
tag_annotated = false

[hooks]
post_bump = ["cargo check", "cargo fmt"]
"#,
        )
        .unwrap();

        let config = Config::load(dir.path()).unwrap();
        assert_eq!(config.packages.len(), 2);
        assert_eq!(config.packages[0].name, "mylib");
        assert_eq!(config.packages[1].name, "my-frontend");
        assert_eq!(config.ignore, vec!["examples"]);
        assert!(config.changelog.per_package);
        assert_eq!(config.changelog.none_bump_heading, "Other");
        assert_eq!(config.release.commit_message, "release: {versions}");
        assert!(!config.release.tag_annotated);
        assert_eq!(config.hooks.post_bump.len(), 2);
        assert_eq!(config.groups["core"].fixed, vec!["core-lib", "core-macros"]);
    }

    #[test]
    fn load_minimal_config() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("changesetter.toml"),
            "ignore = [\"test-fixtures\"]\n",
        )
        .unwrap();

        let config = Config::load(dir.path()).unwrap();
        assert_eq!(config.ignore, vec!["test-fixtures"]);
        assert_eq!(config.changelog.file, "CHANGELOG.md");
    }

    #[test]
    fn custom_changeset_dir() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("changesetter.toml"),
            "changeset_dir = \".changeset/changesets\"\n",
        )
        .unwrap();

        let config = Config::load(dir.path()).unwrap();
        assert_eq!(config.changeset_dir_relative(), ".changeset/changesets");
        assert_eq!(
            config.changeset_dir(dir.path()),
            dir.path().join(".changeset/changesets")
        );
    }

    fn load_changeset_dir(value: &str) -> anyhow::Result<Config> {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("changesetter.toml"),
            format!("changeset_dir = {value:?}\n"),
        )
        .unwrap();
        Config::load(dir.path())
    }

    #[test]
    fn changeset_dir_trailing_slash_normalised() {
        let config = load_changeset_dir(".changeset/").unwrap();
        assert_eq!(config.changeset_dir_relative(), ".changeset");

        let config = load_changeset_dir("docs/changesets//").unwrap();
        assert_eq!(config.changeset_dir_relative(), "docs/changesets");
    }

    #[test]
    fn changeset_dir_reads_as_git_prints_it() {
        assert_eq!(validate_changeset_dir("./changes").unwrap(), "changes");
        assert_eq!(
            validate_changeset_dir("meta/./changes/").unwrap(),
            "meta/changes"
        );
        assert_eq!(
            validate_changeset_dir("meta//changes").unwrap(),
            "meta/changes"
        );
    }

    #[test]
    fn changeset_dir_backslash_rejected() {
        for value in [".changeset\\\\", "..\\\\x", "C:\\\\x"] {
            let err = load_changeset_dir(value).unwrap_err();
            assert!(err.to_string().contains("`/`"), "{value}: {err}");
        }
    }

    #[test]
    fn changeset_dir_absolute_rejected() {
        let err = load_changeset_dir("/abs/changesets").unwrap_err();
        assert!(err.to_string().contains("relative path"), "{err}");
    }

    #[test]
    fn changeset_dir_parent_rejected() {
        for value in ["../changesets", ".changeset/../../x", ".."] {
            let err = load_changeset_dir(value).unwrap_err();
            assert!(err.to_string().contains("`..`"), "{value}: {err}");
        }
    }

    #[test]
    fn changeset_dir_repo_root_rejected() {
        for value in ["", ".", "./"] {
            assert!(load_changeset_dir(value).is_err(), "{value}");
        }
    }

    #[test]
    fn tag_format_single_package() {
        let tag = TagConfig::default();
        assert_eq!(tag.format_tag("mylib", ".", None, "1.0.0", false), "v1.0.0");
    }

    #[test]
    fn tag_format_monorepo() {
        let tag = TagConfig::default();
        assert_eq!(
            tag.format_tag("mylib", ".", None, "1.0.0", true),
            "mylib@v1.0.0"
        );
    }

    #[test]
    fn go_modules_get_the_tag_the_go_command_reads_unless_a_format_is_set() {
        let tag = |format: Option<&str>, path, is_monorepo| {
            TagConfig {
                format: format.map(str::to_string),
                ..Default::default()
            }
            .format_tag("api", path, Some(&PackageType::Go), "1.0.0", is_monorepo)
        };
        assert_eq!(tag(None, "services/api", true), "services/api/v1.0.0");
        assert_eq!(tag(None, "services/api", false), "services/api/v1.0.0");
        assert_eq!(tag(None, ".", true), "v1.0.0");
        assert_eq!(tag(Some("{name}-{version}"), ".", true), "api-1.0.0");
    }

    #[test]
    fn tag_format_custom() {
        let tag = TagConfig {
            format: Some("{name}-{version}".to_string()),
            ..Default::default()
        };
        assert_eq!(
            tag.format_tag("mylib", ".", None, "1.0.0", true),
            "mylib-1.0.0"
        );
    }

    fn load_str(toml: &str) -> anyhow::Result<Config> {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("changesetter.toml"), toml).unwrap();
        Config::load(dir.path())
    }

    #[test]
    fn version_pr_defaults_to_the_sections_preset() {
        let config = load_str("").unwrap();
        assert_eq!(
            config.version_pr.template,
            TemplateSource::Preset(Preset::Sections)
        );
        assert!(config.version_pr.priority.is_empty());
        assert!(config.version_pr.concise.is_empty());
    }

    #[test]
    fn version_pr_reads_one_template_source() {
        let inline = load_str("[version_pr]\ntemplate = \"{{ limit }}\"\n").unwrap();
        assert_eq!(
            inline.version_pr.template,
            TemplateSource::Inline("{{ limit }}".to_string())
        );
        let file = load_str("[version_pr]\ntemplate_file = \".changeset/pr.md.j2\"\n").unwrap();
        assert_eq!(
            file.version_pr.template,
            TemplateSource::File(".changeset/pr.md.j2".to_string())
        );
    }

    #[test]
    fn version_pr_rejects_more_than_one_template_source() {
        let err = load_str("[version_pr]\npreset = \"sections\"\ntemplate_file = \"pr.md.j2\"\n")
            .unwrap_err();
        assert!(
            format!("{err:#}").contains("set only one of preset, template and template_file"),
            "{err:#}"
        );
    }

    #[test]
    fn version_pr_rejects_an_empty_template() {
        let err = load_str("[version_pr]\ntemplate = \"  \"\n").unwrap_err();
        assert!(format!("{err:#}").contains("template is empty"), "{err:#}");
        let err = load_str("[version_pr]\ntemplate_file = \"\"\n").unwrap_err();
        assert!(
            format!("{err:#}").contains("template_file is empty"),
            "{err:#}"
        );
    }

    #[test]
    fn version_pr_rejects_unknown_keys_and_presets() {
        assert!(load_str("[version_pr]\ntempalte = \"x\"\n").is_err());
        assert!(load_str("[version_pr]\npreset = \"fancy\"\n").is_err());
    }

    #[test]
    fn changelog_groups_parse_in_order() {
        let config = load_str(
            r#"
[[changelog.groups]]
title = "Security"
match = "*security*"

[[changelog.groups]]
title = "Features"
types = ["feat"]

[[changelog.groups]]
title = "Hidden"
types = ["test"]
skip = true
"#,
        )
        .unwrap();
        let g = &config.changelog.groups;
        assert!(config.changelog.is_grouped());
        assert_eq!(g.len(), 3);
        assert_eq!(g[0].pattern.as_deref(), Some("*security*"));
        assert!(g[0].types.is_empty());
        assert_eq!(g[1].types, vec!["feat".to_string()]);
        assert!(g[2].skip);
    }

    #[test]
    fn changelog_is_flat_by_default() {
        assert!(!load_str("").unwrap().changelog.is_grouped());
        assert!(
            load_str("[changelog]\ngroup = true\n")
                .unwrap()
                .changelog
                .is_grouped()
        );
    }

    #[test]
    fn changelog_group_title_must_differ_from_none_heading() {
        let err = load_str("[[changelog.groups]]\ntitle = \"Internal\"\n")
            .unwrap_err()
            .to_string();
        assert!(err.contains("none_bump_heading"), "{err}");
        let err = load_str("[[changelog.groups]]\ntitle = \" \"\n")
            .unwrap_err()
            .to_string();
        assert!(err.contains("non-empty title"), "{err}");
    }

    #[test]
    fn none_heading_must_differ_from_default_and_fallback_groups() {
        for heading in ["Under the hood", "Other changes"] {
            let toml = format!(
                "[changelog]
group = true
none_bump_heading = \"{heading}\"
"
            );
            let err = load_str(&toml).unwrap_err().to_string();
            assert!(
                err.contains("give the none_bump_heading another name"),
                "{err}"
            );
        }
        // Without grouping, any heading is fine.
        assert!(
            load_str(
                "[changelog]
none_bump_heading = \"Other changes\"
"
            )
            .is_ok()
        );
    }

    #[test]
    fn links_read_the_origin_remote() {
        let dir = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .args(args)
                .current_dir(dir.path())
                .output()
                .unwrap()
        };
        git(&["init", "-q"]);
        git(&["remote", "add", "origin", "git@github.com:o/r.git"]);
        std::fs::write(
            dir.path().join("changesetter.toml"),
            "[changelog]\nlinks = true\n",
        )
        .unwrap();
        let config = Config::load(dir.path()).unwrap();
        assert_eq!(
            config.changelog.repo_url.as_deref(),
            Some("git@github.com:o/r.git")
        );

        // An explicit repo_url wins, and without links nothing is read.
        std::fs::write(
            dir.path().join("changesetter.toml"),
            "[changelog]\nlinks = true\nrepo_url = \"https://gitlab.com/g/r\"\n",
        )
        .unwrap();
        let config = Config::load(dir.path()).unwrap();
        assert_eq!(
            config.changelog.repo_url.as_deref(),
            Some("https://gitlab.com/g/r")
        );
        std::fs::write(dir.path().join("changesetter.toml"), "").unwrap();
        assert_eq!(Config::load(dir.path()).unwrap().changelog.repo_url, None);
    }

    #[test]
    fn a_changelog_template_has_one_non_empty_source() {
        assert_eq!(load_str("").unwrap().changelog.template(), None);
        let inline = load_str("[changelog]\ntemplate = \"{{ entries }}\"\n").unwrap();
        assert_eq!(
            inline.changelog.template(),
            Some(ChangelogTemplate::Inline("{{ entries }}"))
        );
        let file = load_str("[changelog]\ntemplate_file = \"c.md.j2\"\n").unwrap();
        assert_eq!(
            file.changelog.template(),
            Some(ChangelogTemplate::File("c.md.j2"))
        );
        for (toml, message) in [
            (
                "template = \"x\"\ntemplate_file = \"c.md.j2\"",
                "only one of template and template_file",
            ),
            ("template = \" \"", "template is empty"),
            ("template_file = \"\"", "template_file is empty"),
        ] {
            let err = load_str(&format!("[changelog]\n{toml}\n"))
                .unwrap_err()
                .to_string();
            assert!(err.contains(message), "{toml}: {err}");
        }
    }

    #[test]
    fn issue_links_are_checked() {
        let ok = load_str(
            "[changelog]\nlinks = true\n[[changelog.issue_links]]\nprefix = \"PROJ-\"\nurl = \"https://j/browse/PROJ-{id}\"\n",
        )
        .unwrap();
        assert_eq!(ok.changelog.issue_links[0].prefix, "PROJ-");
        let err = load_str("[[changelog.issue_links]]\nprefix = \"PROJ-\"\nurl = \"https://j\"\n")
            .unwrap_err()
            .to_string();
        assert!(err.contains("{id}"), "{err}");
        let err = load_str("[[changelog.issue_links]]\nprefix = \"\"\nurl = \"https://j/{id}\"\n")
            .unwrap_err()
            .to_string();
        assert!(err.contains("prefix"), "{err}");
        let err = load_str("[changelog]\nrepo_url = \"not a url\"\n")
            .unwrap_err()
            .to_string();
        assert!(err.contains("repo_url"), "{err}");
    }

    #[test]
    fn changelog_group_rejects_unknown_keys() {
        assert!(load_str("[[changelog.groups]]\ntitle = \"A\"\ntype = [\"feat\"]\n").is_err());
    }

    #[test]
    fn from_groups_need_include_dependencies() {
        let err =
            load_str("[changelog]\n[[changelog.groups]]\ntitle = \"From shared\"\nfrom = \"*\"\n")
                .unwrap_err()
                .to_string();
        assert!(err.contains("set include_dependencies = true"), "{err}");
        let config = load_str(
            "[changelog]\ninclude_dependencies = true\n[[changelog.groups]]\ntitle = \"From shared\"\nfrom = \"*\"\n",
        )
        .unwrap();
        assert!(!config.changelog.is_grouped());
        assert_eq!(config.changelog.from_groups().len(), 1);
    }

    #[test]
    fn a_heading_clash_names_the_default_group_it_clashes_with() {
        let err = load_str(
            "[changelog]\ngroup = true\ninclude_dependencies = true\nnone_bump_heading = \"Features\"\n[[changelog.groups]]\ntitle = \"From shared\"\nfrom = \"*\"\n",
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("one of the default groups"), "{err}");
    }
}
