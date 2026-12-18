//! Links in changelog entries: the pull request and commit an entry came
//! from, and issue references like `#123` or `PROJ-42` turned into links.

use std::collections::BTreeSet;

use crate::changeset::types::Origin;
use crate::config::ChangelogConfig;

/// A hosted repository's web URL and how it spells its pages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repo {
    pub url: String,
    pub forge: Forge,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Forge {
    GitHub,
    GitLab,
    AzureDevOps,
}

impl Forge {
    /// The name templates see in `forge`.
    pub fn name(self) -> &'static str {
        match self {
            Self::GitHub => "github",
            Self::GitLab => "gitlab",
            Self::AzureDevOps => "azure_devops",
        }
    }
}

/// A pull request as the forge refers to it in text it auto-links: `#7` on
/// GitHub, `!7` on GitLab and Azure DevOps, where `#7` is an issue or work
/// item.
pub fn pr_ref(forge: Forge, n: u64) -> String {
    match forge {
        Forge::GitHub => format!("#{n}"),
        Forge::GitLab | Forge::AzureDevOps => format!("!{n}"),
    }
}

impl Repo {
    /// The repo for a web URL, or a remote URL as `git remote get-url` gives
    /// it (`git@host:o/r.git`, `ssh://git@host/o/r`, `https://user@host/o/r`).
    /// Credentials and `.git` are dropped.
    pub fn parse(remote: &str) -> Option<Self> {
        let remote = remote.trim();
        let (scheme, host, path) = match remote.split_once("://") {
            Some((scheme, rest)) => {
                let scheme = scheme.to_lowercase();
                let (authority, path) = rest.split_once('/')?;
                let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
                match scheme.as_str() {
                    // A web URL keeps its scheme and port.
                    "https" | "http" => (scheme, host.to_string(), path.to_string()),
                    // An ssh port isn't the web server's.
                    "ssh" | "git" | "git+ssh" | "ssh+git" => (
                        "https".to_string(),
                        host.split(':').next().unwrap_or(host).to_string(),
                        path.to_string(),
                    ),
                    // file:// and the like have no web pages.
                    _ => return None,
                }
            }
            None => {
                // scp syntax, `[user@]host:path`. A local path isn't one,
                // and neither is a Windows drive (`C:/...`).
                let (authority, path) = remote.split_once(':')?;
                if authority.contains(['/', '\\']) {
                    return None;
                }
                let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
                if host.len() < 2 {
                    return None;
                }
                ("https".to_string(), host.to_string(), path.to_string())
            }
        };
        let mut path = path.trim_matches('/').trim_end_matches(".git").to_string();
        if host.is_empty() || path.is_empty() || host.contains(char::is_whitespace) {
            return None;
        }
        let host_l = host.to_lowercase();
        let hosted_azure =
            host_l.ends_with("dev.azure.com") || host_l.ends_with("visualstudio.com");
        // Azure DevOps Server runs on any host, but its repository URLs
        // all have a `/_git/` segment followed by the repository name; a
        // repository that is itself named `_git` has nothing after it.
        let known_other = ["github.com", "gitlab.com"]
            .iter()
            .any(|h| host_l == *h || host_l.ends_with(&format!(".{h}")));
        let forge = if hosted_azure || (!known_other && format!("/{path}").contains("/_git/")) {
            // ssh.dev.azure.com:v3/org/project/repo -> dev.azure.com/org/project/_git/repo
            if hosted_azure && let Some(rest) = path.strip_prefix("v3/") {
                let parts: Vec<&str> = rest.splitn(3, '/').collect();
                if let [org, project, repo] = parts[..] {
                    return Some(Self {
                        url: format!("https://dev.azure.com/{org}/{project}/_git/{repo}"),
                        forge: Forge::AzureDevOps,
                    });
                }
            }
            Forge::AzureDevOps
        } else if host_l.contains("gitlab") {
            Forge::GitLab
        } else {
            Forge::GitHub
        };
        if forge == Forge::AzureDevOps {
            path = path.trim_end_matches('/').to_string();
        }
        Some(Self {
            url: format!("{scheme}://{host}/{path}"),
            forge,
        })
    }

    pub fn pr_url(&self, n: u64) -> String {
        match self.forge {
            Forge::GitHub => format!("{}/pull/{n}", self.url),
            Forge::GitLab => format!("{}/-/merge_requests/{n}", self.url),
            Forge::AzureDevOps => format!("{}/pullrequest/{n}", self.url),
        }
    }

    pub fn commit_url(&self, sha: &str) -> String {
        match self.forge {
            Forge::GitHub | Forge::AzureDevOps => format!("{}/commit/{sha}", self.url),
            Forge::GitLab => format!("{}/-/commit/{sha}", self.url),
        }
    }

    /// The URL template for `#123`, where the forge has one: an issue, or
    /// on Azure DevOps a work item. Work items often live in another project
    /// than the repo, and an organization's URL takes you to the item's own.
    fn issue_url(&self) -> Option<String> {
        match self.forge {
            Forge::GitHub => Some(format!("{}/issues/{{id}}", self.url)),
            Forge::GitLab => Some(format!("{}/-/issues/{{id}}", self.url)),
            Forge::AzureDevOps => self
                .organization_url()
                .map(|org| format!("{org}/_workitems/edit/{{id}}")),
        }
    }

    /// `https://dev.azure.com/{org}`, `https://{org}.visualstudio.com` or
    /// an Azure DevOps Server collection such as
    /// `https://{server}/tfs/{collection}`: the URL before the project.
    fn organization_url(&self) -> Option<String> {
        let (project, _) = self.url.split_once("/_git/")?;
        let (scheme, rest) = project.split_once("://")?;
        let mut segments: Vec<&str> = rest.split('/').collect();
        let host = segments.first()?.to_ascii_lowercase();
        if host == "dev.azure.com" {
            segments.truncate(2);
        } else if segments.len() > 1 {
            segments.pop();
        }
        Some(format!("{scheme}://{}", segments.join("/")))
    }
}

/// How a changelog writes links, from `[changelog]`.
#[derive(Debug, Clone, Default)]
pub struct Linker {
    repo: Option<Repo>,
    /// (prefix, url template with `{id}`), longest prefix first.
    rules: Vec<(String, String)>,
}

impl Linker {
    /// `None` when `links` is off.
    pub fn new(config: &ChangelogConfig) -> Option<Self> {
        if !config.links {
            return None;
        }
        let repo = config.repo_url.as_deref().and_then(Repo::parse);
        let mut rules: Vec<(String, String)> = config
            .issue_links
            .iter()
            .map(|l| (l.prefix.clone(), l.url.clone()))
            .collect();
        if let Some(url) = repo.as_ref().and_then(Repo::issue_url) {
            let mut defaults = vec!["#"];
            if repo.as_ref().is_some_and(|r| r.forge == Forge::AzureDevOps) {
                defaults.push(WORK_ITEM_PREFIX);
            }
            for prefix in defaults {
                if !rules.iter().any(|(p, _)| p == prefix) {
                    rules.push((prefix.to_string(), url.clone()));
                }
            }
        }
        rules.sort_by_key(|(p, _)| std::cmp::Reverse(p.len()));
        Some(Self { repo, rules })
    }

    /// The page of work item `id`, from the `AB#` rule.
    pub fn work_item_url(&self, id: u64) -> Option<String> {
        self.rules
            .iter()
            .find(|(p, _)| p == WORK_ITEM_PREFIX)
            .map(|(_, url)| url.replace("{id}", &id.to_string()))
    }

    /// Which of `ids` `text` references: `AB#12`, `#12` where it links to
    /// the same place, or a link to the work item's page, in any project.
    fn work_items_in(&self, text: &str, ids: &BTreeSet<u64>) -> BTreeSet<u64> {
        let url = |prefix: &str| self.rules.iter().find(|(p, _)| p == prefix).map(|(_, u)| u);
        let mut prefixes = vec![WORK_ITEM_PREFIX];
        if url("#").is_some() && url("#") == url(WORK_ITEM_PREFIX) {
            prefixes.push("#");
        }
        let mut shown = mentions(text, &prefixes);
        shown.extend(ids.iter().filter(|&&id| {
            self.work_item_url(id)
                .is_some_and(|page| links_to(text, &page))
                || links_to(text, &format!("/_workitems/edit/{id}"))
        }));
        shown
    }

    /// The repository links point to, when one is known.
    pub fn repo(&self) -> Option<&Repo> {
        self.repo.as_ref()
    }

    /// " ([#24](…/pull/24), [AB#7](…), [a1b2c3d](…/commit/…))" for an
    /// entry's origin, with `!24` on GitLab and Azure DevOps, or the same
    /// without links where there's no URL. Empty without an origin.
    /// Work items `text` already references are left out.
    pub fn origin_suffix(&self, origin: Option<&Origin>, text: &str) -> String {
        let Some(origin) = origin else {
            return String::default();
        };
        let short = &origin.commit[..origin.commit.len().min(7)];
        let mut parts = Vec::new();
        match (&self.repo, origin.pr) {
            (Some(repo), Some(n)) => {
                parts.push(format!("[{}]({})", pr_ref(repo.forge, n), repo.pr_url(n)))
            }
            (None, Some(n)) => parts.push(format!("#{n}")),
            _ => {}
        }
        let shown = self.work_items_in(text, &origin.work_items);
        for &id in origin.work_items.difference(&shown) {
            let label = format!("{WORK_ITEM_PREFIX}{id}");
            match self.work_item_url(id) {
                Some(url) => parts.push(format!("[{label}]({url})")),
                None => parts.push(label),
            }
        }
        match &self.repo {
            Some(repo) => parts.push(format!("[{short}]({})", repo.commit_url(&origin.commit))),
            None => parts.push(short.to_string()),
        }
        format!(" ({})", parts.join(", "))
    }

    /// Turns issue references into links: a rule's prefix followed by
    /// digits, standing alone (not inside a word, path or URL). Code (fenced,
    /// indented or in backticks), existing links, link reference definitions,
    /// bare URLs and HTML tags and anchors are left alone.
    pub fn linkify(&self, text: &str) -> String {
        if self.rules.is_empty() {
            return text.to_string();
        }
        self.walk(text, |_| {})
    }

    /// Links the references in `text`, telling `found` about each one.
    fn walk(&self, text: &str, mut found: impl FnMut(&Link)) -> String {
        let fenced = crate::changelog::markdown::fenced_lines(text);
        let mut out = String::with_capacity(text.len());
        let mut blocks = Blocks::default();
        for (line, is_fenced) in text.split_inclusive('\n').zip(fenced) {
            let skip = blocks.is_code(line, is_fenced) || is_link_definition(line);
            if skip {
                out.push_str(line);
            } else {
                out.push_str(&self.linkify_line(line, &mut found));
            }
        }
        out
    }

    fn linkify_line(&self, line: &str, found: &mut impl FnMut(&Link)) -> String {
        let bytes = line.as_bytes();
        let mut out = String::with_capacity(line.len());
        let mut state = Inline::default();
        let mut i = 0;
        let mut last_link_end = None;
        while i < line.len() {
            let rest = &line[i..];
            // A run to copy as it is: a bare URL, or a link's "](".
            // Not inside link text: there a URL is just text, and copying it
            // whole would swallow the link's "](".
            let verbatim = if state.plain() && state.bracket == 0 && starts_bare_url(bytes, i) {
                bare_url_len(rest)
            } else {
                state.step(rest)
            };
            if verbatim > 0 {
                out.push_str(&rest[..verbatim]);
                i += verbatim;
                continue;
            }
            // A range ("AB#18-AB#19"): a hyphen right after a reference
            // starts the next one, where it otherwise joins words.
            let after_range = i > 0 && last_link_end == Some(i - 1) && bytes[i - 1] == b'-';
            if state.free()
                && (after_range || starts_token(line, i))
                && let Some(link) = self.link_at(rest)
            {
                found(&link);
                out.push_str(&link.markdown);
                i += link.len;
                last_link_end = Some(i);
                continue;
            }
            let c = rest.chars().next().unwrap_or(' ');
            out.push(c);
            i += c.len_utf8();
        }
        out
    }

    /// The link for a reference at the start of `rest`, if a rule matches.
    fn link_at(&self, rest: &str) -> Option<Link> {
        let (prefix, url, digits) = self.rule_at(rest)?;
        let len = prefix.len() + digits;
        let id = &rest[prefix.len()..len];
        Some(Link {
            markdown: format!("[{}]({})", &rest[..len], url.replace("{id}", id)),
            len,
            id: id.to_string(),
        })
    }

    fn rule_at<'a>(&'a self, rest: &str) -> Option<(&'a str, &'a str, usize)> {
        self.rules.iter().find_map(|(prefix, url)| {
            let after = rest.strip_prefix(prefix.as_str())?;
            let digits = after.bytes().take_while(u8::is_ascii_digit).count();
            // A word character right after the digits makes it part of a word
            // ("#4a", "#4_x"); a closing "_" for emphasis ("_#4_") does not.
            let tail = &after.as_bytes()[digits..];
            let joined = match tail {
                [b, ..] if b.is_ascii_alphanumeric() => true,
                [b'_', b, ..] => b.is_ascii_alphanumeric() || *b == b'_',
                _ => false,
            };
            // No issue or work item is number 0, and one too large for a
            // u64 isn't a number anything would be filed under.
            let number = after[..digits].parse::<u64>().is_ok_and(|n| n > 0);
            (number && !joined).then_some((prefix.as_str(), url.as_str(), digits))
        })
    }
}

/// Whether `text` has `url` with no more digits after it, so `…/edit/1`
/// doesn't match `…/edit/12`.
fn links_to(text: &str, url: &str) -> bool {
    text.match_indices(url)
        .any(|(i, _)| !text[i + url.len()..].starts_with(|c: char| c.is_ascii_digit()))
}

/// How Azure Boards references a work item from any forge's text: `AB#1234`.
pub const WORK_ITEM_PREFIX: &str = "AB#";

/// The work item ids `text` mentions as one of `prefixes` and digits, by the
/// rules `linkify` finds references with.
pub fn mentions(text: &str, prefixes: &[&str]) -> BTreeSet<u64> {
    let mut rules: Vec<(String, String)> = prefixes
        .iter()
        .map(|p| (p.to_string(), String::default()))
        .collect();
    rules.sort_by_key(|(p, _)| std::cmp::Reverse(p.len()));
    let scanner = Linker { repo: None, rules };
    let mut ids = BTreeSet::new();
    scanner.walk(text, |link| {
        if let Ok(id) = link.id.parse() {
            ids.insert(id);
        }
    });
    ids
}

/// Whether a reference may start at byte `i`: at the start of the line, or
/// after a character that can't be part of a word, path, URL or entity, or
/// escape it (`\#12`).
fn starts_token(line: &str, i: usize) -> bool {
    match line[..i].chars().next_back() {
        None => true,
        // Any letter or digit, in any script, makes it part of a word;
        // punctuation like "—" or "“" doesn't.
        Some(prev) => !(prev.is_alphanumeric() || "/-&#.:@=\\".contains(prev)),
    }
}

/// A reference turned into a markdown link, and how many bytes of the text
/// it replaces.
struct Link {
    markdown: String,
    len: usize,
    id: String,
}

/// Where a scan of one line is: inside code, link text, a link's URL or an
/// HTML tag or anchor, where references aren't linked.
#[derive(Default)]
struct Inline {
    in_code: bool,
    bracket: usize,
    /// Parentheses open in a link's URL; 0 when not in one.
    url_depth: usize,
    in_tag: bool,
    in_anchor: bool,
}

impl Inline {
    /// Outside code, tags and link URLs, where a bare URL can start.
    fn plain(&self) -> bool {
        !self.in_code && !self.in_tag && self.url_depth == 0
    }

    /// Where a reference may be linked.
    fn free(&self) -> bool {
        self.plain() && self.bracket == 0 && !self.in_anchor
    }

    /// Updates the state for the character at the start of `rest`. Returns
    /// how many bytes to copy as they are (2 for a link's "](") or 0.
    fn step(&mut self, rest: &str) -> usize {
        let Some(c) = rest.chars().next() else {
            return 0;
        };
        match c {
            '`' if !self.in_tag => self.in_code = !self.in_code,
            '[' if self.plain() => self.bracket += 1,
            ']' if self.plain() => {
                self.bracket = self.bracket.saturating_sub(1);
                if rest[1..].starts_with('(') {
                    self.url_depth = 1;
                    return 2;
                }
            }
            '(' if self.url_depth > 0 => self.url_depth += 1,
            ')' if self.url_depth > 0 => self.url_depth -= 1,
            '<' if !self.in_code && self.url_depth == 0 && is_tag_start(rest) => {
                self.open_tag(rest)
            }
            '>' if self.in_tag => self.in_tag = false,
            _ => {}
        }
        0
    }

    fn open_tag(&mut self, rest: &str) {
        self.in_tag = true;
        let lower = rest.get(..4).unwrap_or(rest).to_ascii_lowercase();
        if lower.starts_with("<a ") || lower.starts_with("<a>") {
            self.in_anchor = true;
        } else if lower.starts_with("</a") {
            self.in_anchor = false;
        }
    }
}

/// How long a bare URL at the start of `rest` is: up to the next space or `<`.
fn bare_url_len(rest: &str) -> usize {
    rest.char_indices()
        .find(|(_, c)| c.is_whitespace() || *c == '<')
        .map_or(rest.len(), |(i, _)| i)
}

/// A URL written out in text (`https://…`, `www.…`), at the start of a
/// word. Everything up to the next space belongs to it.
fn starts_bare_url(bytes: &[u8], i: usize) -> bool {
    if i > 0 && !(bytes[i - 1].is_ascii_whitespace() || b"(\"'".contains(&bytes[i - 1])) {
        return false;
    }
    let rest = &bytes[i..];
    if rest.len() >= 4 && rest[..4].eq_ignore_ascii_case(b"www.") {
        return true;
    }
    let scheme = rest
        .iter()
        .take_while(|b| b.is_ascii_alphanumeric() || b"+.-".contains(b))
        .count();
    scheme > 0 && rest[0].is_ascii_alphabetic() && rest[scheme..].starts_with(b"://")
}

/// An HTML tag (`<a href=…>`, `</a>`, `<br/>`): `<` then a letter, `/` or
/// `!`, closed by `>` on the same line. `x<y` isn't one.
fn is_tag_start(rest: &str) -> bool {
    rest[1..].starts_with(|c: char| c.is_ascii_alphabetic() || c == '/' || c == '!')
        && rest[1..].contains('>')
}

/// `[label]: url`, indented at most 3 spaces.
/// Its destination has to look like one (a URL, path or anchor), so a line
/// like `[BREAKING]: drop node (#22)` is still text.
fn is_link_definition(line: &str) -> bool {
    let t = line.trim_start_matches(' ');
    if line.len() - t.len() > 3 || !t.starts_with('[') {
        return false;
    }
    let Some(close) = t.find("]:").filter(|&i| i > 1) else {
        return false;
    };
    let dest = t[close + 2..].split_whitespace().next().unwrap_or("");
    dest.contains("://")
        || dest.starts_with(['/', '#', '<', '.'])
        || dest.to_ascii_lowercase().starts_with("www.")
        || dest.starts_with("mailto:")
}

/// Tracks which lines are indented code, outside fences: 4 or more spaces
/// past the current list item's content, after a blank line or more code.
/// Inside a list item, its content's indent counts as the margin.
#[derive(Default)]
struct Blocks {
    list_indent: Option<usize>,
    after_blank: bool,
    in_code: bool,
}

impl Blocks {
    fn is_code(&mut self, line: &str, fenced: bool) -> bool {
        let text = line.trim_end_matches(['\n', '\r']);
        if fenced {
            self.after_blank = false;
            self.in_code = false;
            return true;
        }
        if text.trim().is_empty() {
            self.after_blank = true;
            return self.in_code;
        }
        let expanded = text.replace('\t', "    ");
        let indent = expanded.len() - expanded.trim_start_matches(' ').len();
        let margin = self.list_indent.unwrap_or(0);
        let code = indent >= margin + 4 && (self.after_blank || self.in_code);
        if !code {
            if let Some(item) = crate::changelog::groups::list_item_text(&expanded) {
                self.list_indent = Some(expanded.len() - item.len());
            } else if indent == 0 && self.after_blank {
                self.list_indent = None;
            }
        }
        self.after_blank = false;
        self.in_code = code;
        code
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::IssueLink;

    #[test]
    fn repo_from_remotes() {
        let gh = Repo::parse("git@github.com:Saturate/changesetter.git").unwrap();
        assert_eq!(gh.url, "https://github.com/Saturate/changesetter");
        assert_eq!(gh.forge, Forge::GitHub);
        assert_eq!(
            Repo::parse("https://x-access-token:secret@github.com/o/r.git")
                .unwrap()
                .url,
            "https://github.com/o/r"
        );
        assert_eq!(
            Repo::parse("ssh://git@gitlab.example.com:2222/g/sub/r.git").unwrap(),
            Repo {
                url: "https://gitlab.example.com/g/sub/r".into(),
                forge: Forge::GitLab
            }
        );
        assert_eq!(
            Repo::parse("git@ssh.dev.azure.com:v3/org/proj/repo").unwrap(),
            Repo {
                url: "https://dev.azure.com/org/proj/_git/repo".into(),
                forge: Forge::AzureDevOps
            }
        );
        assert_eq!(
            Repo::parse("https://org@dev.azure.com/org/proj/_git/repo")
                .unwrap()
                .url,
            "https://dev.azure.com/org/proj/_git/repo"
        );
        assert_eq!(Repo::parse("/local/path"), None);
    }

    fn linker(repo: Option<&str>, extra: &[(&str, &str)]) -> Linker {
        let config = ChangelogConfig {
            links: true,
            repo_url: repo.map(str::to_string),
            issue_links: extra
                .iter()
                .map(|(p, u)| IssueLink {
                    prefix: p.to_string(),
                    url: u.to_string(),
                })
                .collect(),
            ..Default::default()
        };
        Linker::new(&config).unwrap()
    }

    #[test]
    fn origin_suffix_with_and_without_repo() {
        let origin = Origin {
            commit: "a1b2c3d4e5f6".into(),
            author: "Ada".into(),
            pr: Some(24),
            work_items: std::collections::BTreeSet::default(),
        };
        assert_eq!(
            linker(Some("https://github.com/o/r"), &[]).origin_suffix(Some(&origin), ""),
            " ([#24](https://github.com/o/r/pull/24), [a1b2c3d](https://github.com/o/r/commit/a1b2c3d4e5f6))"
        );
        assert_eq!(
            linker(None, &[]).origin_suffix(Some(&origin), ""),
            " (#24, a1b2c3d)"
        );
        let no_pr = Origin { pr: None, ..origin };
        assert_eq!(
            linker(None, &[]).origin_suffix(Some(&no_pr), ""),
            " (a1b2c3d)"
        );
        assert_eq!(linker(None, &[]).origin_suffix(None, ""), "");
    }

    #[test]
    fn origin_suffix_labels_pull_requests_as_the_forge_refers_to_them() {
        let origin = Origin {
            commit: "a1b2c3d".into(),
            author: "Ada".into(),
            pr: Some(42),
            work_items: std::collections::BTreeSet::default(),
        };
        assert_eq!(
            linker(Some("https://dev.azure.com/o/p/_git/r"), &[]).origin_suffix(Some(&origin), ""),
            " ([!42](https://dev.azure.com/o/p/_git/r/pullrequest/42), [a1b2c3d](https://dev.azure.com/o/p/_git/r/commit/a1b2c3d))"
        );
        assert_eq!(
            linker(Some("https://gitlab.com/o/r"), &[]).origin_suffix(Some(&origin), ""),
            " ([!42](https://gitlab.com/o/r/-/merge_requests/42), [a1b2c3d](https://gitlab.com/o/r/-/commit/a1b2c3d))"
        );
    }

    #[test]
    fn azure_devops_links_hash_and_ab_references_to_work_items() {
        let l = linker(Some("https://dev.azure.com/o/p/_git/r"), &[]);
        assert_eq!(
            l.linkify("Fix #12 and AB#34"),
            "Fix [#12](https://dev.azure.com/o/_workitems/edit/12) and [AB#34](https://dev.azure.com/o/_workitems/edit/34)"
        );
        let own = linker(
            Some("https://dev.azure.com/o/p/_git/r"),
            &[("AB#", "https://boards.example/{id}")],
        );
        assert_eq!(own.linkify("AB#5"), "[AB#5](https://boards.example/5)");
        assert_eq!(
            linker(Some("https://github.com/o/r"), &[]).linkify("AB#5"),
            "AB#5"
        );
    }

    #[test]
    fn azure_work_items_link_through_the_organization_whatever_their_project() {
        let page = |repo: &str| linker(Some(repo), &[]).work_item_url(5);
        assert_eq!(
            page("https://dev.azure.com/org/Integration%20Platform/_git/Repo"),
            Some("https://dev.azure.com/org/_workitems/edit/5".into())
        );
        assert_eq!(
            page("git@ssh.dev.azure.com:v3/org/proj/repo"),
            Some("https://dev.azure.com/org/_workitems/edit/5".into())
        );
        assert_eq!(
            page("https://dev.azure.com/org/_git/repo"),
            Some("https://dev.azure.com/org/_workitems/edit/5".into())
        );
        assert_eq!(
            page("https://org.visualstudio.com/proj/_git/repo"),
            Some("https://org.visualstudio.com/_workitems/edit/5".into())
        );
    }

    #[test]
    fn azure_devops_server_remotes_link_through_their_collection() {
        let l = linker(
            Some("https://tfs.corp.example/tfs/DefaultCollection/Integration%20Platform/_git/Repo"),
            &[],
        );
        assert_eq!(l.repo().unwrap().forge, Forge::AzureDevOps);
        assert_eq!(
            l.linkify("Fix #77"),
            "Fix [#77](https://tfs.corp.example/tfs/DefaultCollection/_workitems/edit/77)"
        );
        assert_eq!(
            l.repo().unwrap().pr_url(12),
            "https://tfs.corp.example/tfs/DefaultCollection/Integration%20Platform/_git/Repo/pullrequest/12"
        );

        let port = Repo::parse("http://ado.corp.example:8080/tfs/Main/Proj/_git/Repo.git").unwrap();
        assert_eq!(
            port,
            Repo {
                url: "http://ado.corp.example:8080/tfs/Main/Proj/_git/Repo".into(),
                forge: Forge::AzureDevOps
            }
        );
        assert_eq!(
            linker(Some(&port.url), &[]).work_item_url(5),
            Some("http://ado.corp.example:8080/tfs/Main/_workitems/edit/5".into())
        );

        assert_eq!(
            Repo::parse("ssh://ado.corp.example:22/Main/Proj/_git/Repo").unwrap(),
            Repo {
                url: "https://ado.corp.example/Main/Proj/_git/Repo".into(),
                forge: Forge::AzureDevOps
            }
        );
    }

    #[test]
    fn a_server_url_without_a_project_needs_the_work_item_url_set() {
        let repo = "https://ado.corp.example/tfs/Main/_git/Repo";
        assert_eq!(
            linker(Some(repo), &[]).work_item_url(5),
            Some("https://ado.corp.example/tfs/_workitems/edit/5".into())
        );
        let set = linker(
            Some(repo),
            &[(
                "AB#",
                "https://ado.corp.example/tfs/Main/_workitems/edit/{id}",
            )],
        );
        assert_eq!(
            set.work_item_url(5),
            Some("https://ado.corp.example/tfs/Main/_workitems/edit/5".into())
        );
    }

    #[test]
    fn a_git_segment_on_github_or_gitlab_is_not_azure_devops() {
        assert_eq!(
            Repo::parse("https://gitlab.com/group/_git/repo")
                .unwrap()
                .forge,
            Forge::GitLab
        );
        assert_eq!(
            Repo::parse("git@github.com:owner/_git/repo.git")
                .unwrap()
                .forge,
            Forge::GitHub
        );
        assert_eq!(
            Repo::parse("ssh://git@ssh.github.com:443/owner/_git/repo")
                .unwrap()
                .forge,
            Forge::GitHub
        );
    }

    #[test]
    fn a_repository_named_git_is_not_azure_devops() {
        for remote in [
            "https://github.com/owner/_git",
            "git@github.com:owner/_git.git",
        ] {
            assert_eq!(
                Repo::parse(remote).unwrap(),
                Repo {
                    url: "https://github.com/owner/_git".into(),
                    forge: Forge::GitHub
                },
                "{remote}"
            );
        }
        assert_eq!(
            Repo::parse("https://gitlab.example.com/group/_git")
                .unwrap()
                .forge,
            Forge::GitLab
        );
    }

    #[test]
    fn work_item_mentions_in_a_range_and_out_of_range() {
        assert_eq!(
            mentions(
                "AB#18-AB#19, AB#0 and AB#99999999999999999999",
                &[WORK_ITEM_PREFIX]
            ),
            BTreeSet::from([18, 19])
        );
        let l = linker(Some("https://dev.azure.com/o/p/_git/r"), &[]);
        let wi = |n: u32| format!("[AB#{n}](https://dev.azure.com/o/_workitems/edit/{n})");
        assert_eq!(
            l.linkify("AB#18-AB#19, AB#0 and AB#99999999999999999999"),
            format!("{}-{}, AB#0 and AB#99999999999999999999", wi(18), wi(19))
        );
        assert_eq!(gh().linkify("x-#4 a/b-#5"), "x-#4 a/b-#5");
    }

    #[test]
    fn origin_suffix_lists_work_items_after_the_pull_request() {
        let origin = Origin {
            commit: "a1b2c3d".into(),
            author: "Ada".into(),
            pr: Some(42),
            work_items: [7, 9].into(),
        };
        assert_eq!(
            linker(Some("https://dev.azure.com/o/p/_git/r"), &[]).origin_suffix(Some(&origin), ""),
            " ([!42](https://dev.azure.com/o/p/_git/r/pullrequest/42), \
             [AB#7](https://dev.azure.com/o/_workitems/edit/7), \
             [AB#9](https://dev.azure.com/o/_workitems/edit/9), \
             [a1b2c3d](https://dev.azure.com/o/p/_git/r/commit/a1b2c3d))"
        );
        assert_eq!(
            linker(Some("https://github.com/o/r"), &[]).origin_suffix(Some(&origin), ""),
            " ([#42](https://github.com/o/r/pull/42), AB#7, AB#9, [a1b2c3d](https://github.com/o/r/commit/a1b2c3d))"
        );
        assert_eq!(
            linker(
                Some("https://github.com/o/r"),
                &[("AB#", "https://dev.azure.com/o/p/_workitems/edit/{id}")]
            )
            .origin_suffix(Some(&origin), ""),
            " ([#42](https://github.com/o/r/pull/42), \
             [AB#7](https://dev.azure.com/o/p/_workitems/edit/7), \
             [AB#9](https://dev.azure.com/o/p/_workitems/edit/9), \
             [a1b2c3d](https://github.com/o/r/commit/a1b2c3d))"
        );
    }

    #[test]
    fn origin_suffix_leaves_out_work_items_the_entry_already_references() {
        let origin = Origin {
            commit: "a1b2c3d".into(),
            author: "Ada".into(),
            pr: None,
            work_items: [12, 13].into(),
        };
        let azure = linker(Some("https://dev.azure.com/o/p/_git/r"), &[]);
        let wi = |n: u32| format!("[AB#{n}](https://dev.azure.com/o/_workitems/edit/{n})");
        let commit = "[a1b2c3d](https://dev.azure.com/o/p/_git/r/commit/a1b2c3d)";
        assert_eq!(
            azure.origin_suffix(Some(&origin), "Fix #12"),
            format!(" ({}, {commit})", wi(13))
        );
        assert_eq!(
            azure.origin_suffix(Some(&origin), "Fix AB#13 and `AB#12`"),
            format!(" ({}, {commit})", wi(12))
        );
        assert_eq!(
            azure.origin_suffix(
                Some(&origin),
                "Fixes [the crash](https://dev.azure.com/o/Other%20Project/_workitems/edit/12) \
                 and https://dev.azure.com/o/_workitems/edit/130"
            ),
            format!(" ({}, {commit})", wi(13))
        );
        assert_eq!(
            linker(Some("https://github.com/o/r"), &[]).origin_suffix(Some(&origin), "Fix #12"),
            " (AB#12, AB#13, [a1b2c3d](https://github.com/o/r/commit/a1b2c3d))"
        );
    }

    #[test]
    fn mentions_skip_code_links_and_words() {
        assert_eq!(
            mentions(
                "AB#1, `AB#2`, [AB#3](x), xAB#4, AB#5x, AB#1 and AB#6.",
                &[WORK_ITEM_PREFIX]
            ),
            BTreeSet::from([1, 6])
        );
        assert_eq!(
            mentions("AB#7 and #8, !9", &[WORK_ITEM_PREFIX, "#"]),
            BTreeSet::from([7, 8])
        );
        assert_eq!(mentions("AB#7 and #8", &["#"]), BTreeSet::from([8]));
    }

    #[test]
    fn pr_ref_uses_bang_where_hash_means_an_issue_or_work_item() {
        assert_eq!(pr_ref(Forge::GitHub, 7), "#7");
        assert_eq!(pr_ref(Forge::GitLab, 7), "!7");
        assert_eq!(pr_ref(Forge::AzureDevOps, 7), "!7");
    }

    #[test]
    fn linkify_issue_references() {
        let l = linker(
            Some("https://github.com/o/r"),
            &[("PROJ-", "https://jira.example.com/browse/PROJ-{id}")],
        );
        assert_eq!(
            l.linkify("Fix #12 and PROJ-7, not #x or a#3."),
            "Fix [#12](https://github.com/o/r/issues/12) and [PROJ-7](https://jira.example.com/browse/PROJ-7), not #x or a#3."
        );
        // Code, existing links, URLs and entities stay as they are.
        let left = "`#1` [#2](u) <https://x/#3> https://x/y#4 &#5; ##6 #7a\n```\n#8\n```\n";
        assert_eq!(l.linkify(left), left);
        assert_eq!(l.linkify("(#9)"), "([#9](https://github.com/o/r/issues/9))");
    }

    #[test]
    fn no_default_issue_rule_without_repo() {
        assert_eq!(linker(None, &[]).linkify("Fix #12"), "Fix #12");
    }

    fn gh() -> Linker {
        linker(Some("https://github.com/o/r"), &[])
    }

    #[test]
    fn linkify_leaves_markdown_structures_alone() {
        let l = gh();
        for text in [
            "Escaped \\#12",
            "[ref]: https://e.com/a?#20",
            "See https://e.com/a?x=1&y=(2)#21 for more",
            "www.example.com/#22",
            "[x](https://e.com/(a)#14) after",
            "<a href=\"u\">#13</a>",
            "Para\n\n    code #19\n",
            "- item\n\n      code #23\n",
            "- item\n\n\t```\n\t#24\n\t```\n",
            "- item\n\n    ```\n    #25\n    ```\n",
            "- a\n  - b\n\n      ~~~\n      #26\n      ~~~\n",
            "- ```\n  #27\n  ```\n",
        ] {
            assert_eq!(l.linkify(text), text, "{text:?}");
        }
    }

    #[test]
    fn linkify_review_misses() {
        let l = gh();
        let link = |n: u32| format!("[#{n}](https://github.com/o/r/issues/{n})");
        assert_eq!(
            l.linkify("[see https://x.com](u) fixes #10"),
            format!("[see https://x.com](u) fixes {}", link(10))
        );
        assert_eq!(l.linkify("_#4_"), format!("_{}_", link(4)));
        assert_eq!(l.linkify("Fix—#15"), format!("Fix—{}", link(15)));
        assert_eq!(l.linkify("“#16”"), format!("“{}”", link(16)));
        assert_eq!(l.linkify("café#3"), "café#3");
        assert_eq!(
            l.linkify("[BREAKING]: drop node (#22)"),
            format!("[BREAKING]: drop node ({})", link(22))
        );
        let def = "[ref]: ./docs/a.md#12";
        assert_eq!(l.linkify(def), def);
    }

    #[test]
    fn linkify_still_finds_references_near_structures() {
        let l = gh();
        assert_eq!(
            l.linkify("x<y #17"),
            "x<y [#17](https://github.com/o/r/issues/17)"
        );
        assert_eq!(
            l.linkify("[x](https://e.com/(a)) and #15"),
            "[x](https://e.com/(a)) and [#15](https://github.com/o/r/issues/15)"
        );
        assert_eq!(
            l.linkify("- item\n  more #24\n"),
            "- item\n  more [#24](https://github.com/o/r/issues/24)\n"
        );
        assert_eq!(
            l.linkify("<b>#25</b>"),
            "<b>[#25](https://github.com/o/r/issues/25)</b>"
        );
        assert_eq!(
            l.linkify("ü #26"),
            "ü [#26](https://github.com/o/r/issues/26)"
        );
    }

    #[test]
    fn remotes_without_web_pages() {
        for remote in [
            "file:///srv/repo.git",
            "C:/code/origin.git",
            "C:\\code\\origin.git",
            "./relative:path",
            "/srv/repo.git",
        ] {
            assert_eq!(Repo::parse(remote), None, "{remote}");
        }
        assert_eq!(
            Repo::parse("git://github.com/o/r.git").unwrap().url,
            "https://github.com/o/r"
        );
        assert_eq!(
            Repo::parse("https://gitlab.acme.com:8443/g/r").unwrap().url,
            "https://gitlab.acme.com:8443/g/r"
        );
        assert_eq!(
            Repo::parse("http://git.internal/o/r").unwrap().url,
            "http://git.internal/o/r"
        );
    }
}
