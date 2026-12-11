//! The pull request APIs `version-pr` talks to: finding the version PR a
//! commit merged, creating or updating the open one, and finding the pull
//! request behind a squash merge whose message doesn't name it.

use std::collections::{BTreeSet, HashMap};

use anyhow::Context;

pub const VERSION_BRANCH: &str = "changesetter/version-packages";
pub const VERSION_LABEL: &str = "changesetter:version";

/// A completed version PR whose merge commit is the one being released.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergedPr {
    pub id: u64,
    /// The PR's merge commit, which gets the tags.
    pub commit: String,
    /// The commit the PR merged into, when the API says. Versions that differ
    /// between it and the merge were released by the PR.
    pub target_commit: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenPr {
    pub id: u64,
    pub url: Option<String>,
}

pub trait Forge {
    /// The version PR merged as `commit`. A failed lookup is an error, never
    /// `None`: reading it as "not a version PR merge" would skip a release
    /// with a green build.
    fn merged_version_pr(&self, commit: &str) -> anyhow::Result<Option<MergedPr>>;
    fn open_version_pr(&self) -> anyhow::Result<Option<OpenPr>>;
    fn create_version_pr(&self, title: &str, body: &str) -> anyhow::Result<OpenPr>;
    fn update_version_pr(&self, pr: &OpenPr, body: &str) -> anyhow::Result<()>;
    /// The newest merged version PR whose merge `commit` contains, for when
    /// `commit` itself isn't one: the run for that merge may have been
    /// cancelled, or failed after tagging part of it. Re-releasing it only
    /// creates what's missing, so offering it again is safe.
    fn recover_merged_version_pr(&self, _commit: &str) -> anyhow::Result<Option<MergedPr>> {
        Ok(None)
    }
    /// Creates a release for an existing tag unless the forge already has
    /// one. Returns its URL when this call created it.
    fn publish_release(&self, _release: &ReleaseInfo) -> anyhow::Result<Option<String>> {
        anyhow::bail!("this provider has no releases to publish")
    }
    /// The pull request merged as each of `commits`, by lowercase commit id,
    /// for commits whose message names none: a squash merge with a message
    /// of its own. Forges whose merge messages name the pull request leave
    /// this empty.
    fn prs_merged_as(&self, _commits: &[String]) -> anyhow::Result<HashMap<String, u64>> {
        Ok(HashMap::new())
    }
    /// The work items each of `prs` is linked to or names in its
    /// description. A pull request the forge doesn't have is left out.
    /// `None` from forges without work items.
    fn work_items_of(&self, _prs: &[u64]) -> anyhow::Result<Option<HashMap<u64, BTreeSet<u64>>>> {
        Ok(None)
    }
    /// The longest description the forge accepts, in characters.
    fn body_limit(&self) -> usize;
    /// The commit the pipeline was triggered for, from the CI environment.
    fn ci_commit(&self) -> Option<String>;
    /// Why the pipeline runs and for which ref, from the CI environment.
    fn ci_build(&self) -> CiBuild;
}

/// What the CI environment says about the build. Empty outside CI.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CiBuild {
    /// A pull request validation build.
    pub pull_request: bool,
    /// The full ref the build is for, such as `refs/heads/main`.
    pub source_ref: Option<String>,
}

/// A release page for a tag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub tag: String,
    /// The commit the tag is on. Sent as `target_commitish`, so a missing
    /// tag is never created at the default branch's tip.
    pub commit: String,
    pub title: String,
    pub notes: String,
    pub prerelease: bool,
    pub draft: bool,
}

fn env(name: &str) -> anyhow::Result<String> {
    match std::env::var(name) {
        Ok(v) if !v.trim().is_empty() => Ok(v.trim().to_string()),
        _ => anyhow::bail!("{name} is not set"),
    }
}

fn optional_env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

fn agent() -> ureq::Agent {
    // The OS trust store, so agents behind a TLS-inspecting proxy with a
    // company CA work like every other tool on them.
    let tls = ureq::tls::TlsConfig::builder()
        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
        .build();
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .tls_config(tls)
        .user_agent(concat!("changesetter/", env!("CARGO_PKG_VERSION")))
        .timeout_global(Some(std::time::Duration::from_secs(60)))
        .build()
        .into()
}

/// Percent-encodes one URL path segment or query value.
fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Standard base64 with padding, for a Basic auth header.
fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, &b)| n | u32::from(b) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                let sextet = usize::try_from((n >> (18 - 6 * i)) & 63).unwrap_or_default();
                out.push(char::from(ALPHABET[sextet]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Tries per request when the server answers 429 Too Many Requests.
const MAX_ATTEMPTS: usize = 3;
/// The wait without a usable `Retry-After`, and the longest one honoured, so
/// a throttled run fails in minutes rather than hanging the job.
const DEFAULT_RETRY_WAIT: std::time::Duration = std::time::Duration::from_secs(5);
const MAX_RETRY_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

/// `Retry-After` in seconds, the form Azure DevOps and GitHub send.
fn retry_after(header: Option<&str>) -> std::time::Duration {
    header
        .and_then(|v| v.trim().parse().ok())
        .map_or(DEFAULT_RETRY_WAIT, std::time::Duration::from_secs)
        .min(MAX_RETRY_WAIT)
}

/// The Authorization header for an Azure DevOps token. The job's
/// `System.AccessToken` is a JWT and goes as a bearer token; a personal
/// access token is only accepted as Basic auth, with an empty user name.
/// A JWT is three dot-separated parts, the first base64url JSON, which
/// always starts `eyJ` (`{"`).
fn azure_auth(token: &str) -> String {
    if token.starts_with("eyJ") && token.split('.').count() == 3 {
        format!("Bearer {token}")
    } else {
        format!("Basic {}", base64(format!(":{token}").as_bytes()))
    }
}

/// A response's status, its body parsed as JSON if it is JSON, and its text.
type Reply = (u16, Option<serde_json::Value>, String);

struct Http {
    agent: ureq::Agent,
    auth: String,
    extra: Vec<(&'static str, &'static str)>,
}

impl Http {
    /// Sends a request and returns the status and the parsed JSON body, if
    /// the body is JSON. A 429 is retried after the `Retry-After` wait, a few
    /// times at most: the server refused it unprocessed, so a retried POST
    /// can't create anything twice.
    fn send(
        &self,
        what: &str,
        method: &str,
        url: &str,
        body: Option<&serde_json::Value>,
    ) -> anyhow::Result<Reply> {
        let mut attempt = 1;
        loop {
            let (wait, reply) = self.send_once(what, method, url, body)?;
            if reply.0 != 429 || attempt >= MAX_ATTEMPTS {
                return Ok(reply);
            }
            eprintln!(
                "{what}: throttled (HTTP 429), retrying in {}s",
                wait.as_secs()
            );
            std::thread::sleep(wait);
            attempt += 1;
        }
    }

    /// One try: how long `Retry-After` says to wait, and the reply `send`
    /// returns.
    fn send_once(
        &self,
        what: &str,
        method: &str,
        url: &str,
        body: Option<&serde_json::Value>,
    ) -> anyhow::Result<(std::time::Duration, Reply)> {
        let mut req = ureq::http::Request::builder()
            .method(method)
            .uri(url)
            .header("Authorization", &self.auth);
        if !self.extra.iter().any(|(k, _)| *k == "Accept") {
            req = req.header("Accept", "application/json");
        }
        for (k, v) in &self.extra {
            req = req.header(*k, *v);
        }
        let payload = match body {
            Some(b) => {
                req = req.header("Content-Type", "application/json");
                serde_json::to_vec(b)?
            }
            None => Vec::new(),
        };
        let req = req.body(payload)?;
        let mut res = self
            .agent
            .run(req)
            .with_context(|| format!("{what} failed"))?;
        let status = res.status().as_u16();
        let wait = retry_after(
            res.headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok()),
        );
        let text = res.body_mut().read_to_string().unwrap_or_default();
        let parsed = serde_json::from_str(&text).ok();
        Ok((wait, (status, parsed, text)))
    }

    /// The JSON body of a 2xx response. Azure DevOps answers a missing or
    /// under-scoped token with a 203 HTML sign-in page, so a 2xx that isn't
    /// JSON is a failure too.
    fn json(
        &self,
        what: &str,
        method: &str,
        url: &str,
        body: Option<&serde_json::Value>,
    ) -> anyhow::Result<serde_json::Value> {
        let (status, parsed, text) = self.send(what, method, url, body)?;
        match parsed {
            Some(v) if (200..300).contains(&status) && (v.is_object() || v.is_array()) => Ok(v),
            _ => Err(http_error(what, status, &text)),
        }
    }
}

/// A full commit id (SHA-1 or SHA-256). Values from an API response reach
/// git as arguments, so anything else, such as one starting with `-`, is
/// refused rather than passed on.
fn sha(value: &str, what: &str) -> anyhow::Result<String> {
    let ok = matches!(value.len(), 40 | 64) && value.chars().all(|c| c.is_ascii_hexdigit());
    if !ok {
        anyhow::bail!("{what} is not a commit id: {:?}", snippet(value));
    }
    Ok(value.to_lowercase())
}

/// At most 300 characters of an API response, for error messages.
fn snippet(text: &str) -> String {
    text.chars().take(300).collect()
}

fn http_error(what: &str, status: u16, text: &str) -> anyhow::Error {
    anyhow::anyhow!("{what} failed: HTTP {status} {}", snippet(text))
}

fn id_of(v: &serde_json::Value, key: &str) -> Option<u64> {
    v.get(key).and_then(serde_json::Value::as_u64)
}

// ---------- Azure DevOps ----------

pub struct Azure {
    http: Http,
    /// `{collection}{project}/_apis/git/repositories/{repo}/`
    api: String,
    web: String,
    target_branch: String,
}

impl Azure {
    /// Reads what an Azure Pipelines job provides: `SYSTEM_ACCESSTOKEN`
    /// (mapped in with `env:`), `SYSTEM_COLLECTIONURI`,
    /// `SYSTEM_TEAMPROJECT` and `BUILD_REPOSITORY_ID`.
    pub fn from_env(target_branch: &str) -> anyhow::Result<Self> {
        let token = env("SYSTEM_ACCESSTOKEN").context(
            "map the job token in with `env: SYSTEM_ACCESSTOKEN: $(System.AccessToken)`",
        )?;
        Self::new(
            &env("SYSTEM_COLLECTIONURI")?,
            &env("SYSTEM_TEAMPROJECT")?,
            &env("BUILD_REPOSITORY_ID")?,
            optional_env("BUILD_REPOSITORY_NAME").as_deref(),
            &token,
            target_branch,
        )
    }

    pub fn new(
        collection: &str,
        project: &str,
        repo_id: &str,
        repo_name: Option<&str>,
        token: &str,
        target_branch: &str,
    ) -> anyhow::Result<Self> {
        let collection = if collection.ends_with('/') {
            collection.to_string()
        } else {
            format!("{collection}/")
        };
        let project = encode(project);
        let api = format!(
            "{collection}{project}/_apis/git/repositories/{}/",
            encode(repo_id)
        );
        let web = format!(
            "{collection}{project}/_git/{}/pullrequest/",
            encode(repo_name.filter(|n| !n.is_empty()).unwrap_or(repo_id))
        );
        Ok(Self {
            http: Http {
                agent: agent(),
                auth: azure_auth(token),
                extra: Vec::new(),
            },
            api,
            web,
            target_branch: target_branch.to_string(),
        })
    }

    fn source_ref() -> String {
        format!("refs/heads/{VERSION_BRANCH}")
    }

    fn target_ref(&self) -> String {
        format!("refs/heads/{}", self.target_branch)
    }

    /// Whether `merge` is in the history of `commit`, asked of the API
    /// rather than local history, which a shallow checkout doesn't have.
    /// `commonCommit` is the merge base of the two, so it is `merge` exactly
    /// when `merge` is an ancestor of `commit`. A commit the server can't
    /// find or relate, as after a history rewrite, gets a 404 or a 400
    /// (TF401175): the merge isn't in that history either.
    fn contains(&self, commit: &str, merge: &str) -> anyhow::Result<bool> {
        let what = "Version PR merge ancestry check";
        // $top=1: only the merge base is read, not the changed files.
        let url = format!(
            "{}diffs/commits?baseVersion={merge}&baseVersionType=commit&targetVersion={}&targetVersionType=commit&$top=1&api-version=7.1",
            self.api,
            encode(commit)
        );
        match self.http.send(what, "GET", &url, None)? {
            (404, _, _) => Ok(false),
            (400, _, text) => {
                eprintln!(
                    "warning: {}; treating version PR merge {merge} as not in {commit}'s history",
                    http_error(what, 400, &text)
                );
                Ok(false)
            }
            (status, Some(diff), _) if (200..300).contains(&status) && diff.is_object() => Ok(diff
                ["commonCommit"]
                .as_str()
                .is_some_and(|c| c.eq_ignore_ascii_case(merge))),
            (status, _, text) => Err(http_error(what, status, &text)),
        }
    }

    fn open(&self, id: u64) -> OpenPr {
        OpenPr {
            id,
            url: Some(format!("{}{id}", self.web)),
        }
    }
}

impl Azure {
    /// The completed pull requests whose merge commit is one of `commits`,
    /// each with the commit it merged as.
    fn completed_merged_as(
        &self,
        commits: &[&str],
    ) -> anyhow::Result<Vec<(String, serde_json::Value)>> {
        let body = serde_json::json!({
            "queries": [{ "type": "lastMergeCommit", "items": commits }],
        });
        let data = self.http.json(
            "Pull request query",
            "POST",
            &format!("{}pullrequestquery?api-version=7.1", self.api),
            Some(&body),
        )?;
        let Some(results) = data.get("results").and_then(|r| r.as_array()) else {
            anyhow::bail!(
                "Pull request query returned no results array: {}",
                snippet(&data.to_string())
            );
        };
        let mut found = Vec::new();
        for (sha, list) in results
            .iter()
            .filter_map(|by_commit| by_commit.as_object())
            .flat_map(|m| m.iter())
        {
            let Some(commit) = commits.iter().find(|c| c.eq_ignore_ascii_case(sha)) else {
                continue;
            };
            for pr in list.as_array().into_iter().flatten() {
                let merged_as = pr["lastMergeCommit"]["commitId"]
                    .as_str()
                    .is_some_and(|c| c.eq_ignore_ascii_case(commit));
                if pr["status"] == "completed" && merged_as {
                    found.push((commit.to_lowercase(), pr.clone()));
                }
            }
        }
        Ok(found)
    }
}

/// Commits per pull request query. Azure DevOps documents no limit; this
/// keeps each request body small.
const QUERY_BATCH: usize = 100;

impl Forge for Azure {
    // Looks the commit up by merge commit instead of listing completed
    // version PRs: the newest completed one stays "merged" forever, so every
    // later push would look like a version PR merge.
    fn merged_version_pr(&self, commit: &str) -> anyhow::Result<Option<MergedPr>> {
        let source = Self::source_ref();
        let found = self
            .completed_merged_as(&[commit])?
            .into_iter()
            .map(|(_, pr)| pr)
            .find(|pr| pr["sourceRefName"] == source.as_str());
        let Some(pr) = found else { return Ok(None) };
        let Some(id) = id_of(&pr, "pullRequestId") else {
            return Ok(None);
        };
        let target_commit = pr["lastMergeTargetCommit"]["commitId"]
            .as_str()
            .map(|c| sha(c, "lastMergeTargetCommit"))
            .transpose()?;
        Ok(Some(MergedPr {
            id,
            commit: commit.to_lowercase(),
            target_commit,
        }))
    }

    // By target branch too: a pipeline for another base has its own PR.
    fn open_version_pr(&self) -> anyhow::Result<Option<OpenPr>> {
        let url = format!(
            "{}pullrequests?searchCriteria.status=active&searchCriteria.sourceRefName={}&searchCriteria.targetRefName={}&$top=1&api-version=7.1",
            self.api,
            encode(&Self::source_ref()),
            encode(&self.target_ref())
        );
        let data = self
            .http
            .json("Open version PR lookup", "GET", &url, None)?;
        Ok(data["value"]
            .as_array()
            .and_then(|v| v.first())
            .and_then(|pr| id_of(pr, "pullRequestId"))
            .map(|id| self.open(id)))
    }

    fn create_version_pr(&self, title: &str, body: &str) -> anyhow::Result<OpenPr> {
        let payload = serde_json::json!({
            "sourceRefName": Self::source_ref(),
            "targetRefName": self.target_ref(),
            "title": title,
            "description": body,
        });
        let data = self.http.json(
            "Creating version PR",
            "POST",
            &format!("{}pullrequests?api-version=7.1", self.api),
            Some(&payload),
        )?;
        let id = id_of(&data, "pullRequestId").ok_or_else(|| {
            anyhow::anyhow!(
                "Creating version PR returned no id: {}",
                snippet(&data.to_string())
            )
        })?;
        // Only a marker for people: nothing reads it back. The first use
        // creates the tag, which needs "Create tag definition" on the
        // project, so a refusal leaves the PR unlabelled instead of failing.
        let what = "Labelling the version PR";
        let url = format!("{}pullRequests/{id}/labels?api-version=7.1", self.api);
        let label = serde_json::json!({ "name": VERSION_LABEL });
        match self.http.send(what, "POST", &url, Some(&label)) {
            Ok((status, _, _)) if (200..300).contains(&status) => {}
            Ok((status, _, text)) => {
                eprintln!("warning: {}", http_error(what, status, &text));
            }
            Err(e) => eprintln!("warning: {e:#}"),
        }
        Ok(self.open(id))
    }

    fn update_version_pr(&self, pr: &OpenPr, body: &str) -> anyhow::Result<()> {
        self.http.json(
            &format!("Updating version PR #{}", pr.id),
            "PATCH",
            &format!("{}pullrequests/{}?api-version=7.1", self.api, pr.id),
            Some(&serde_json::json!({ "description": body })),
        )?;
        Ok(())
    }

    fn recover_merged_version_pr(&self, commit: &str) -> anyhow::Result<Option<MergedPr>> {
        let source = Self::source_ref();
        let url = format!(
            "{}pullrequests?searchCriteria.status=completed&searchCriteria.sourceRefName={}&searchCriteria.targetRefName={}&$top=100&api-version=7.1",
            self.api,
            encode(&source),
            encode(&self.target_ref())
        );
        let data = self
            .http
            .json("Merged version PR lookup", "GET", &url, None)?;
        let last = data["value"].as_array().and_then(|prs| {
            prs.iter()
                .filter(|pr| pr["status"] == "completed" && pr["sourceRefName"] == source.as_str())
                // The API documents no order, so a page of 100 is read and the
                // newest picked here.
                // closedDate is UTC with a varying number of fractional
                // digits, so only its whole seconds sort as text; the id
                // breaks a tie.
                .max_by_key(|pr| {
                    let closed = pr["closedDate"].as_str().unwrap_or_default();
                    (
                        closed.get(..19).unwrap_or(closed).to_string(),
                        id_of(pr, "pullRequestId"),
                    )
                })
        });
        let Some(pr) = last else { return Ok(None) };
        let (Some(id), Some(merged_as)) = (
            id_of(pr, "pullRequestId"),
            pr["lastMergeCommit"]["commitId"].as_str(),
        ) else {
            return Ok(None);
        };
        let merge = sha(merged_as, "lastMergeCommit")?;
        if !self.contains(commit, &merge)? {
            return Ok(None);
        }
        let target_commit = pr["lastMergeTargetCommit"]["commitId"]
            .as_str()
            .map(|c| sha(c, "lastMergeTargetCommit"))
            .transpose()?;
        Ok(Some(MergedPr {
            id,
            commit: merge,
            target_commit,
        }))
    }

    fn prs_merged_as(&self, commits: &[String]) -> anyhow::Result<HashMap<String, u64>> {
        let mut prs = HashMap::new();
        for batch in commits.chunks(QUERY_BATCH) {
            let batch: Vec<&str> = batch.iter().map(String::as_str).collect();
            for (commit, pr) in self.completed_merged_as(&batch)? {
                if let Some(id) = id_of(&pr, "pullRequestId") {
                    // Two PRs completed as the same commit is rare; the
                    // lowest id keeps the answer the same from run to run.
                    prs.entry(commit)
                        .and_modify(|n: &mut u64| *n = (*n).min(id))
                        .or_insert(id);
                }
            }
        }
        Ok(prs)
    }

    fn work_items_of(&self, prs: &[u64]) -> anyhow::Result<Option<HashMap<u64, BTreeSet<u64>>>> {
        use crate::changelog::links::{WORK_ITEM_PREFIX, mentions};
        eprintln!("Looking up the work items of {} pull request(s)", prs.len());
        let mut found = HashMap::new();
        for &id in prs {
            let what = "Pull request lookup";
            let url = format!(
                "{}pullrequests/{id}?includeWorkItemRefs=true&api-version=7.1",
                self.api
            );
            // A number read from a merge message can belong to another
            // repository's history, such as one migrated from GitHub.
            let pr = match self.http.send(what, "GET", &url, None)? {
                (404, _, _) => continue,
                (status, Some(v), _) if (200..300).contains(&status) && v.is_object() => v,
                (status, _, text) => return Err(http_error(what, status, &text)),
            };
            let description = pr["description"].as_str().unwrap_or_default();
            // Only `AB#`: a bare `#1` in prose ("#1 priority", "#333333")
            // is rarely a work item, and linked ones are in workItemRefs.
            let mut ids = mentions(description, &[WORK_ITEM_PREFIX]);
            ids.extend(
                pr["workItemRefs"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|r| match &r["id"] {
                        serde_json::Value::String(s) => s.parse().ok(),
                        v => v.as_u64(),
                    }),
            );
            found.insert(id, ids);
        }
        Ok(Some(found))
    }

    fn body_limit(&self) -> usize {
        crate::release::pr_body::AZURE_LIMIT
    }

    fn ci_commit(&self) -> Option<String> {
        optional_env("BUILD_SOURCEVERSION")
    }

    fn ci_build(&self) -> CiBuild {
        CiBuild {
            pull_request: optional_env("BUILD_REASON").as_deref() == Some("PullRequest"),
            source_ref: optional_env("BUILD_SOURCEBRANCH").filter(|r| !r.trim().is_empty()),
        }
    }
}

// ---------- GitHub ----------

pub struct GitHub {
    http: Http,
    /// `{api}/repos/{owner}/{repo}/`
    api: String,
    owner: String,
    target_branch: String,
}

impl GitHub {
    /// Reads `GITHUB_TOKEN` (or `GH_TOKEN`), `GITHUB_REPOSITORY` and
    /// `GITHUB_API_URL`, which GitHub Actions sets except for the token.
    pub fn from_env(target_branch: &str) -> anyhow::Result<Self> {
        let token = env("GITHUB_TOKEN")
            .or_else(|_| env("GH_TOKEN"))
            .context("set GITHUB_TOKEN (or GH_TOKEN) to a token that can write pull requests")?;
        let api = env("GITHUB_API_URL").unwrap_or_else(|_| "https://api.github.com".to_string());
        Self::new(&api, &env("GITHUB_REPOSITORY")?, &token, target_branch)
    }

    pub fn new(
        api: &str,
        repository: &str,
        token: &str,
        target_branch: &str,
    ) -> anyhow::Result<Self> {
        let Some((owner, name)) = repository.split_once('/') else {
            anyhow::bail!("GITHUB_REPOSITORY must be owner/name, got {repository:?}");
        };
        Ok(Self {
            http: Http {
                agent: agent(),
                auth: format!("Bearer {token}"),
                extra: vec![
                    ("Accept", "application/vnd.github+json"),
                    ("X-GitHub-Api-Version", "2022-11-28"),
                ],
            },
            api: format!(
                "{}/repos/{}/{}/",
                api.trim_end_matches('/'),
                encode(owner),
                encode(name)
            ),
            owner: owner.to_string(),
            target_branch: target_branch.to_string(),
        })
    }

    /// Whether the release list has a release for `tag`, drafts included.
    /// Newest first, so a draft made by a recent run is on the first pages.
    fn draft_release_exists(&self, tag: &str) -> anyhow::Result<bool> {
        for page in 1..=10 {
            let data = self.http.json(
                "Listing GitHub Releases",
                "GET",
                &format!("{}releases?per_page=100&page={page}", self.api),
                None,
            )?;
            let Some(list) = data.as_array() else {
                return Ok(false);
            };
            if list.iter().any(|r| r["tag_name"] == tag) {
                return Ok(true);
            }
            if list.len() < 100 {
                return Ok(false);
            }
        }
        Ok(false)
    }

    fn open(pr: &serde_json::Value) -> Option<OpenPr> {
        Some(OpenPr {
            id: id_of(pr, "number")?,
            url: pr["html_url"].as_str().map(str::to_string),
        })
    }
}

fn has_version_label(pr: &serde_json::Value) -> bool {
    pr["labels"]
        .as_array()
        .is_some_and(|l| l.iter().any(|l| l["name"] == VERSION_LABEL))
}

impl Forge for GitHub {
    // The PRs associated with the commit rather than a search over merged
    // PRs: the search index can lag right after the merge.
    fn merged_version_pr(&self, commit: &str) -> anyhow::Result<Option<MergedPr>> {
        let data = self.http.json(
            "Pull request lookup",
            "GET",
            &format!("{}commits/{}/pulls", self.api, encode(commit)),
            None,
        )?;
        let Some(prs) = data.as_array() else {
            anyhow::bail!(
                "Pull request lookup returned no list: {}",
                snippet(&data.to_string())
            );
        };
        Ok(prs
            .iter()
            .find(|pr| {
                pr["merge_commit_sha"]
                    .as_str()
                    .is_some_and(|c| c.eq_ignore_ascii_case(commit))
                    && !pr["merged_at"].is_null()
                    && pr["head"]["ref"] == VERSION_BRANCH
                    && has_version_label(pr)
            })
            .and_then(|pr| {
                Some(MergedPr {
                    id: id_of(pr, "number")?,
                    commit: commit.to_lowercase(),
                    // GitHub's base.sha is the base tip when the PR was last
                    // synced, not the merge's parent; the caller uses ^1.
                    target_commit: None,
                })
            }))
    }

    fn open_version_pr(&self) -> anyhow::Result<Option<OpenPr>> {
        let url = format!(
            "{}pulls?state=open&head={}&per_page=1",
            self.api,
            encode(&format!("{}:{VERSION_BRANCH}", self.owner))
        );
        let data = self
            .http
            .json("Open version PR lookup", "GET", &url, None)?;
        Ok(data.as_array().and_then(|v| v.first()).and_then(Self::open))
    }

    fn create_version_pr(&self, title: &str, body: &str) -> anyhow::Result<OpenPr> {
        let data = self.http.json(
            "Creating version PR",
            "POST",
            &format!("{}pulls", self.api),
            Some(&serde_json::json!({
                "title": title,
                "head": VERSION_BRANCH,
                "base": self.target_branch,
                "body": body,
            })),
        )?;
        let pr = Self::open(&data).ok_or_else(|| {
            anyhow::anyhow!(
                "Creating version PR returned no number: {}",
                snippet(&data.to_string())
            )
        })?;
        // The label is how a later run recognises the merge. 422 is "already
        // exists".
        let what = "Creating the changesetter:version label";
        let (status, _, text) = self.http.send(
            what,
            "POST",
            &format!("{}labels", self.api),
            Some(&serde_json::json!({
                "name": VERSION_LABEL,
                "color": "6e40c9",
                "description": "Changesetter version PR",
            })),
        )?;
        if !(200..300).contains(&status) && status != 422 {
            return Err(http_error(what, status, &text));
        }
        self.http.json(
            &format!("Labelling version PR #{}", pr.id),
            "POST",
            &format!("{}issues/{}/labels", self.api, pr.id),
            Some(&serde_json::json!({ "labels": [VERSION_LABEL] })),
        )?;
        Ok(pr)
    }

    fn update_version_pr(&self, pr: &OpenPr, body: &str) -> anyhow::Result<()> {
        self.http.json(
            &format!("Updating version PR #{}", pr.id),
            "PATCH",
            &format!("{}pulls/{}", self.api, pr.id),
            Some(&serde_json::json!({ "body": body })),
        )?;
        self.http.json(
            &format!("Labelling version PR #{}", pr.id),
            "POST",
            &format!("{}issues/{}/labels", self.api, pr.id),
            Some(&serde_json::json!({ "labels": [VERSION_LABEL] })),
        )?;
        Ok(())
    }

    fn recover_merged_version_pr(&self, commit: &str) -> anyhow::Result<Option<MergedPr>> {
        let url = format!(
            "{}pulls?state=closed&head={}&sort=updated&direction=desc&per_page=20",
            self.api,
            encode(&format!("{}:{VERSION_BRANCH}", self.owner))
        );
        let data = self
            .http
            .json("Merged version PR lookup", "GET", &url, None)?;
        let last = data.as_array().and_then(|prs| {
            prs.iter()
                .filter(|pr| pr["merged_at"].is_string() && has_version_label(pr))
                // RFC 3339 in UTC, so the text order is the time order.
                .max_by_key(|pr| pr["merged_at"].as_str().unwrap_or_default().to_string())
        });
        let Some(pr) = last else { return Ok(None) };
        let (Some(id), Some(sha)) = (id_of(pr, "number"), pr["merge_commit_sha"].as_str()) else {
            return Ok(None);
        };
        // Asked of the API rather than local history, which a shallow
        // checkout doesn't have. "behind" or "diverged" means the merge isn't
        // in `commit`, as on a branch that was reset past it.
        // A 404 is GitHub's answer for commits with no common history, as
        // after a history rewrite: then the merge isn't in `commit` either.
        let merge = self::sha(sha, "merge_commit_sha")?;
        let what = "Version PR merge ancestry check";
        // per_page=1: only `status` is read, and the full comparison lists up
        // to 250 commits and their files.
        let url = format!(
            "{}compare/{merge}...{}?per_page=1",
            self.api,
            encode(commit)
        );
        let (status, compare, text) = self.http.send(what, "GET", &url, None)?;
        let contained = match status {
            200..=299 => matches!(
                compare.as_ref().and_then(|c| c["status"].as_str()),
                Some("ahead" | "identical")
            ),
            404 => false,
            _ => return Err(http_error(what, status, &text)),
        };
        Ok(contained.then_some(MergedPr {
            id,
            commit: merge,
            target_commit: None,
        }))
    }

    fn publish_release(&self, release: &ReleaseInfo) -> anyhow::Result<Option<String>> {
        let what = format!("Looking up GitHub Release {}", release.tag);
        let url = format!("{}releases/tags/{}", self.api, encode(&release.tag));
        let (status, _, text) = self.http.send(&what, "GET", &url, None)?;
        match status {
            200..=299 => return Ok(None),
            404 => {}
            _ => return Err(http_error(&what, status, &text)),
        }
        // releases/tags/{tag} only finds published releases; a draft for the
        // tag is only in the release list.
        if self.draft_release_exists(&release.tag)? {
            return Ok(None);
        }
        let data = self.http.json(
            &format!("Creating GitHub Release {}", release.tag),
            "POST",
            &format!("{}releases", self.api),
            Some(&serde_json::json!({
                "tag_name": release.tag,
                "target_commitish": release.commit,
                "name": release.title,
                "body": release.notes,
                "draft": release.draft,
                "prerelease": release.prerelease,
            })),
        )?;
        Ok(Some(
            data["html_url"].as_str().unwrap_or_default().to_string(),
        ))
    }

    fn body_limit(&self) -> usize {
        crate::release::pr_body::GITHUB_LIMIT
    }

    fn ci_commit(&self) -> Option<String> {
        optional_env("GITHUB_SHA")
    }

    fn ci_build(&self) -> CiBuild {
        CiBuild {
            pull_request: matches!(
                optional_env("GITHUB_EVENT_NAME").as_deref(),
                Some("pull_request" | "pull_request_target")
            ),
            source_ref: optional_env("GITHUB_REF").filter(|r| !r.trim().is_empty()),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::sync::{Arc, Mutex};

    #[derive(Debug, Clone)]
    pub(crate) struct Seen {
        pub method: String,
        pub path: String,
        pub auth: String,
        pub body: serde_json::Value,
    }

    /// A one-request-per-connection HTTP server on localhost. A 429 says
    /// `Retry-After: 0`, so retries don't slow the tests down.
    pub(crate) fn serve(
        reply: impl Fn(&Seen) -> (u16, String) + Send + 'static,
    ) -> (String, Arc<Mutex<Vec<Seen>>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::default();
                reader.read_line(&mut line).unwrap();
                let mut parts = line.split_whitespace();
                let method = parts.next().unwrap_or_default().to_string();
                let path = parts.next().unwrap_or_default().to_string();
                let (mut len, mut auth) = (0, String::default());
                loop {
                    let mut h = String::default();
                    reader.read_line(&mut h).unwrap();
                    if h.trim().is_empty() {
                        break;
                    }
                    let (k, v) = h.split_once(':').unwrap();
                    match k.to_ascii_lowercase().as_str() {
                        "content-length" => len = v.trim().parse().unwrap(),
                        "authorization" => auth = v.trim().to_string(),
                        _ => {}
                    }
                }
                let mut body = vec![0; len];
                reader.read_exact(&mut body).unwrap();
                let s = Seen {
                    method,
                    path,
                    auth,
                    body: serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null),
                };
                let (status, text) = reply(&s);
                log.lock().unwrap().push(s);
                let retry = if status == 429 {
                    "Retry-After: 0\r\n"
                } else {
                    ""
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\n{retry}Content-Length: {}\r\nConnection: close\r\n\r\n{text}",
                    text.len()
                );
            }
        });
        (format!("http://{addr}/"), seen)
    }

    /// Shaped like the job's `System.AccessToken`, a JWT.
    pub(crate) const JOB_TOKEN: &str = "eyJ0eXAiOiJKV1QifQ.eyJzdWIiOiJidWlsZCJ9.c2ln";

    fn azure(url: &str) -> Azure {
        Azure::new(url, "My Project", "repo-id", Some("web"), JOB_TOKEN, "main").unwrap()
    }

    const MERGE: &str = "abababababababababababababababababababab";
    const TARGET: &str = "cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd";

    fn completed(id: u64, closed: &str, merge: &str) -> serde_json::Value {
        serde_json::json!({
            "pullRequestId": id,
            "status": "completed",
            "sourceRefName": "refs/heads/changesetter/version-packages",
            "targetRefName": "refs/heads/main",
            "closedDate": closed,
            "lastMergeCommit": {"commitId": merge},
            "lastMergeTargetCommit": {"commitId": TARGET},
        })
    }

    #[test]
    fn azure_recovery_takes_the_newest_completed_version_pr_in_history() {
        let (url, seen) = serve(|s| {
            if s.path.contains("/diffs/commits?") {
                return (
                    200,
                    serde_json::json!({"commonCommit": MERGE, "aheadCount": 3}).to_string(),
                );
            }
            let value = [
                completed(1, "2026-01-01T00:00:00.1234567Z", &"1".repeat(40)),
                completed(2, "2026-02-01T00:00:00.5Z", &MERGE.to_uppercase()),
                completed(3, "2026-01-15T00:00:00Z", &"3".repeat(40)),
            ];
            (
                200,
                serde_json::json!({"value": value, "count": 3}).to_string(),
            )
        });
        assert_eq!(
            azure(&url).recover_merged_version_pr("head").unwrap(),
            Some(MergedPr {
                id: 2,
                commit: MERGE.into(),
                target_commit: Some(TARGET.into()),
            })
        );
        let seen = seen.lock().unwrap();
        assert_eq!(seen[0].method, "GET");
        assert_eq!(
            seen[0].path,
            "/My%20Project/_apis/git/repositories/repo-id/pullrequests?searchCriteria.status=completed&searchCriteria.sourceRefName=refs%2Fheads%2Fchangesetter%2Fversion-packages&searchCriteria.targetRefName=refs%2Fheads%2Fmain&$top=100&api-version=7.1"
        );
        assert_eq!(
            seen[1].path,
            format!(
                "/My%20Project/_apis/git/repositories/repo-id/diffs/commits?baseVersion={MERGE}&baseVersionType=commit&targetVersion=head&targetVersionType=commit&$top=1&api-version=7.1"
            )
        );
    }

    #[test]
    fn azure_recovery_skips_a_merge_outside_history() {
        let (url, _) = serve(|s| {
            if s.path.contains("/diffs/commits?") {
                return (
                    200,
                    serde_json::json!({"commonCommit": TARGET, "aheadCount": 1}).to_string(),
                );
            }
            let value = [completed(2, "2026-02-01T00:00:00Z", MERGE)];
            (200, serde_json::json!({ "value": value }).to_string())
        });
        assert_eq!(azure(&url).recover_merged_version_pr("head").unwrap(), None);
    }

    #[test]
    fn azure_recovery_treats_unrelated_history_as_not_contained() {
        let (url, _) = serve(|s| {
            if s.path.contains("/diffs/commits?") {
                return (404, r#"{"message":"TF401175: not found"}"#.into());
            }
            let value = [completed(2, "2026-02-01T00:00:00Z", MERGE)];
            (200, serde_json::json!({ "value": value }).to_string())
        });
        assert_eq!(azure(&url).recover_merged_version_pr("head").unwrap(), None);
    }

    #[test]
    fn azure_recovery_treats_an_unresolvable_merge_as_not_contained() {
        let (url, _) = serve(|s| {
            if s.path.contains("/diffs/commits?") {
                return (
                    400,
                    r#"{"message":"TF401175: The version descriptor could not be resolved"}"#
                        .into(),
                );
            }
            let value = [completed(2, "2026-02-01T00:00:00Z", MERGE)];
            (200, serde_json::json!({ "value": value }).to_string())
        });
        assert_eq!(azure(&url).recover_merged_version_pr("head").unwrap(), None);

        let (url, _) = serve(|s| {
            if s.path.contains("/diffs/commits?") {
                return (500, r#"{"message":"boom"}"#.into());
            }
            let value = [completed(2, "2026-02-01T00:00:00Z", MERGE)];
            (200, serde_json::json!({ "value": value }).to_string())
        });
        let err = azure(&url)
            .recover_merged_version_pr("head")
            .unwrap_err()
            .to_string();
        assert!(err.contains("ancestry check failed: HTTP 500"), "{err}");
    }

    #[test]
    fn azure_recovery_without_a_completed_version_pr_asks_nothing_more() {
        let (url, seen) = serve(|_| (200, r#"{"value":[],"count":0}"#.into()));
        assert_eq!(azure(&url).recover_merged_version_pr("head").unwrap(), None);
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[test]
    fn azure_recovery_failures_are_errors_not_misses() {
        let (url, _) = serve(|_| (203, "<html>Sign in</html>".into()));
        let err = azure(&url)
            .recover_merged_version_pr("head")
            .unwrap_err()
            .to_string();
        assert!(err.contains("HTTP 203"), "{err}");

        let (url, _) = serve(|s| {
            if s.path.contains("/diffs/commits?") {
                return (203, "<html>Sign in</html>".into());
            }
            let value = [completed(2, "2026-02-01T00:00:00Z", MERGE)];
            (200, serde_json::json!({ "value": value }).to_string())
        });
        let err = azure(&url)
            .recover_merged_version_pr("head")
            .unwrap_err()
            .to_string();
        assert!(err.contains("ancestry check failed: HTTP 203"), "{err}");

        let (url, _) = serve(|_| {
            let value = [completed(2, "2026-02-01T00:00:00Z", "--upload-pack=x")];
            (200, serde_json::json!({ "value": value }).to_string())
        });
        let err = azure(&url)
            .recover_merged_version_pr("head")
            .unwrap_err()
            .to_string();
        assert!(err.contains("lastMergeCommit is not a commit id"), "{err}");
    }

    #[test]
    fn azure_labels_the_version_pr_but_a_refused_label_still_opens_it() {
        let (url, seen) = serve(|s| {
            if s.path.contains("/labels?") {
                return (403, r#"{"message":"TF401289: no permission"}"#.into());
            }
            (201, r#"{"pullRequestId":8}"#.into())
        });
        let pr = azure(&url)
            .create_version_pr("Next Release", "body")
            .unwrap();
        assert_eq!(pr.id, 8);
        let seen = seen.lock().unwrap();
        assert_eq!(seen[0].body.get("labels"), None);
        assert_eq!(seen[1].method, "POST");
        assert_eq!(
            seen[1].path,
            "/My%20Project/_apis/git/repositories/repo-id/pullRequests/8/labels?api-version=7.1"
        );
        assert_eq!(
            seen[1].body,
            serde_json::json!({"name": "changesetter:version"})
        );
    }

    #[test]
    fn azure_sends_a_personal_access_token_as_basic_auth() {
        let (url, seen) = serve(|_| (200, r#"{"value":[]}"#.into()));
        Azure::new(&url, "p", "r", None, "pat123", "main")
            .unwrap()
            .open_version_pr()
            .unwrap();
        azure(&url).open_version_pr().unwrap();
        let seen = seen.lock().unwrap();
        // base64(":pat123")
        assert_eq!(seen[0].auth, "Basic OnBhdDEyMw==");
        assert_eq!(seen[1].auth, format!("Bearer {JOB_TOKEN}"));
    }

    #[test]
    fn only_a_token_shaped_like_a_jwt_goes_as_a_bearer_token() {
        assert_eq!(azure_auth(JOB_TOKEN), format!("Bearer {JOB_TOKEN}"));
        // base64(":a.b.c")
        assert_eq!(azure_auth("a.b.c"), "Basic OmEuYi5j");
        assert!(azure_auth("eyJabc").starts_with("Basic "));
    }

    #[test]
    fn base64_pads_every_length() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foob"), "Zm9vYg==");
        assert_eq!(base64(&[0xfb, 0xff]), "+/8=");
    }

    #[test]
    fn retry_waits_are_bounded() {
        use std::time::Duration;
        assert_eq!(retry_after(Some(" 7 ")), Duration::from_secs(7));
        assert_eq!(retry_after(Some("3600")), MAX_RETRY_WAIT);
        assert_eq!(retry_after(None), DEFAULT_RETRY_WAIT);
        assert_eq!(
            retry_after(Some("Wed, 21 Oct 2026 07:28:00 GMT")),
            DEFAULT_RETRY_WAIT
        );
    }

    #[test]
    fn a_throttled_request_is_retried_after_the_wait_it_names() {
        let hits = Arc::new(Mutex::new(0));
        let count = hits.clone();
        let (url, seen) = serve(move |_| {
            let mut n = count.lock().unwrap();
            *n += 1;
            if *n == 1 {
                (429, r#"{"message":"TF400733: blocked"}"#.into())
            } else {
                (200, r#"{"value":[{"pullRequestId":4}]}"#.into())
            }
        });
        assert_eq!(
            azure(&url).open_version_pr().unwrap().map(|p| p.id),
            Some(4)
        );
        assert_eq!(seen.lock().unwrap().len(), 2);

        let (url, seen) = serve(|_| (429, r#"{"message":"TF400733: blocked"}"#.into()));
        let err = azure(&url).open_version_pr().unwrap_err().to_string();
        assert!(err.contains("HTTP 429"), "{err}");
        assert_eq!(seen.lock().unwrap().len(), MAX_ATTEMPTS);
    }

    #[test]
    fn azure_finds_the_completed_version_pr_for_the_merge_commit() {
        let (url, seen) = serve(|_| {
            (
                200,
                serde_json::json!({"results": [{"abc123": [
                    {"pullRequestId": 5, "status": "active", "sourceRefName": "refs/heads/changesetter/version-packages", "lastMergeCommit": {"commitId": "abc123"}},
                    {"pullRequestId": 6, "status": "completed", "sourceRefName": "refs/heads/feature", "lastMergeCommit": {"commitId": "abc123"}},
                    {"pullRequestId": 7, "status": "completed", "sourceRefName": "refs/heads/changesetter/version-packages", "lastMergeCommit": {"commitId": "ABC123"}, "lastMergeTargetCommit": {"commitId": "DDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDD"}},
                ]}]})
                .to_string(),
            )
        });
        let pr = azure(&url).merged_version_pr("abc123").unwrap();
        assert_eq!(
            pr,
            Some(MergedPr {
                id: 7,
                commit: "abc123".into(),
                target_commit: Some("dddddddddddddddddddddddddddddddddddddddd".into())
            })
        );
        let s = seen.lock().unwrap()[0].clone();
        assert_eq!(s.method, "POST");
        assert_eq!(
            s.path,
            "/My%20Project/_apis/git/repositories/repo-id/pullrequestquery?api-version=7.1"
        );
        assert_eq!(s.auth, format!("Bearer {JOB_TOKEN}"));
        assert_eq!(
            s.body,
            serde_json::json!({"queries": [{"type": "lastMergeCommit", "items": ["abc123"]}]})
        );
    }

    #[test]
    fn azure_finds_the_pull_request_each_commit_was_merged_as() {
        let (url, seen) = serve(|_| {
            (
                200,
                serde_json::json!({"results": [{
                    "AAA111": [
                        {"pullRequestId": 4, "status": "active", "lastMergeCommit": {"commitId": "aaa111"}},
                        {"pullRequestId": 4227, "status": "completed", "lastMergeCommit": {"commitId": "AAA111"}},
                    ],
                    "bbb222": [
                        {"pullRequestId": 9, "status": "completed", "lastMergeCommit": {"commitId": "ccc333"}},
                    ],
                }]})
                .to_string(),
            )
        });
        let commits: Vec<String> = ["aaa111", "bbb222"].map(String::from).to_vec();
        let prs = azure(&url).prs_merged_as(&commits).unwrap();
        assert_eq!(prs, HashMap::from([("aaa111".to_string(), 4227)]));
        let s = seen.lock().unwrap()[0].clone();
        assert_eq!(
            s.body,
            serde_json::json!({"queries": [{"type": "lastMergeCommit", "items": ["aaa111", "bbb222"]}]})
        );
    }

    #[test]
    fn azure_reads_the_work_items_each_pull_request_links_or_names() {
        let (url, seen) = serve(|s| {
            let body = if s.path.contains("/pullrequests/3?") {
                serde_json::json!({
                    "pullRequestId": 3,
                    "description": "Fixes #5 and AB#6, not !7 or `#8`.",
                    "workItemRefs": [{"id": "9", "url": "https://x/9"}, {"id": 6}],
                })
            } else {
                serde_json::json!({"pullRequestId": 4})
            };
            (200, body.to_string())
        });
        let found = azure(&url).work_items_of(&[3, 4]).unwrap().unwrap();
        assert_eq!(
            found,
            HashMap::from([(3, BTreeSet::from([6, 9])), (4, BTreeSet::new())])
        );
        let s = seen.lock().unwrap()[0].clone();
        assert_eq!(s.method, "GET");
        assert_eq!(
            s.path,
            "/My%20Project/_apis/git/repositories/repo-id/pullrequests/3?includeWorkItemRefs=true&api-version=7.1"
        );
    }

    #[test]
    fn azure_skips_a_pull_request_it_does_not_have() {
        let (url, _) = serve(|s| {
            if s.path.contains("/pullrequests/31?") {
                (404, r#"{"message":"TF401180: not found"}"#.into())
            } else {
                (200, r#"{"workItemRefs":[{"id":"9"}]}"#.into())
            }
        });
        let found = azure(&url).work_items_of(&[3, 31]).unwrap().unwrap();
        assert_eq!(found, HashMap::from([(3, BTreeSet::from([9]))]));

        let (url, _) = serve(|_| (401, "".into()));
        assert!(azure(&url).work_items_of(&[3]).is_err());
    }

    #[test]
    fn github_has_no_work_items_to_look_up() {
        let gh = GitHub::new("http://127.0.0.1:9/", "o/r", "tok", "main").unwrap();
        assert!(gh.work_items_of(&[1]).unwrap().is_none());
    }

    #[test]
    fn azure_asks_for_many_commits_in_batches() {
        let (url, seen) = serve(|_| (200, r#"{"results":[{}]}"#.into()));
        let commits: Vec<String> = (0..=QUERY_BATCH).map(|i| format!("{i:040x}")).collect();
        azure(&url).prs_merged_as(&commits).unwrap();
        let sizes: Vec<usize> = seen
            .lock()
            .unwrap()
            .iter()
            .map(|s| s.body["queries"][0]["items"].as_array().unwrap().len())
            .collect();
        assert_eq!(sizes, [QUERY_BATCH, 1]);
    }

    #[test]
    fn azure_errors_are_failures_not_misses() {
        let (url, _) = serve(|_| (203, "<html>Sign in</html>".into()));
        let err = azure(&url)
            .merged_version_pr("abc")
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("Pull request query failed: HTTP 203 <html>"),
            "{err}"
        );

        let (url, _) = serve(|_| (401, r#"{"message":"TF400813"}"#.into()));
        let err = azure(&url).open_version_pr().unwrap_err().to_string();
        assert!(err.contains("HTTP 401"), "{err}");

        let (url, _) = serve(|_| (200, r#"{"count":0}"#.into()));
        let err = azure(&url)
            .merged_version_pr("abc")
            .unwrap_err()
            .to_string();
        assert!(err.contains("no results array"), "{err}");
    }

    #[test]
    fn azure_creates_and_updates_the_version_pr() {
        let (url, seen) = serve(|s| match s.method.as_str() {
            "GET" => (200, r#"{"value":[]}"#.into()),
            "POST" => (201, r#"{"pullRequestId":8}"#.into()),
            _ => (200, r#"{"pullRequestId":8}"#.into()),
        });
        let a = azure(&url);
        assert_eq!(a.open_version_pr().unwrap(), None);
        let pr = a.create_version_pr("Next Release", "body").unwrap();
        assert_eq!(
            pr.url.as_deref(),
            Some(format!("{url}My%20Project/_git/web/pullrequest/8").as_str())
        );
        a.update_version_pr(&pr, "new body").unwrap();
        let seen = seen.lock().unwrap();
        assert_eq!(
            seen[0].path,
            "/My%20Project/_apis/git/repositories/repo-id/pullrequests?searchCriteria.status=active&searchCriteria.sourceRefName=refs%2Fheads%2Fchangesetter%2Fversion-packages&searchCriteria.targetRefName=refs%2Fheads%2Fmain&$top=1&api-version=7.1"
        );
        assert_eq!(seen[1].body["targetRefName"], "refs/heads/main");
        assert!(
            seen[2]
                .path
                .ends_with("/pullRequests/8/labels?api-version=7.1")
        );
        assert_eq!(seen[3].method, "PATCH");
        assert_eq!(
            seen[3].path,
            "/My%20Project/_apis/git/repositories/repo-id/pullrequests/8?api-version=7.1"
        );
        assert_eq!(seen[3].body, serde_json::json!({"description": "new body"}));
    }

    #[test]
    fn github_matches_merge_sha_branch_and_label() {
        let (url, seen) = serve(|_| {
            (
                200,
                serde_json::json!([
                    {"number": 3, "merge_commit_sha": "abc", "merged_at": "x", "head": {"ref": "feature"}, "labels": [{"name": "changesetter:version"}]},
                    {"number": 4, "merge_commit_sha": "abc", "merged_at": null, "head": {"ref": "changesetter/version-packages"}, "labels": [{"name": "changesetter:version"}]},
                    {"number": 5, "merge_commit_sha": "abc", "merged_at": "x", "head": {"ref": "changesetter/version-packages"}, "labels": [{"name": "changesetter:version"}]},
                ])
                .to_string(),
            )
        });
        let gh = GitHub::new(url.trim_end_matches('/'), "acme/repo", "tok", "main").unwrap();
        assert_eq!(
            gh.merged_version_pr("abc").unwrap(),
            Some(MergedPr {
                id: 5,
                commit: "abc".into(),
                target_commit: None
            })
        );
        assert_eq!(
            seen.lock().unwrap()[0].path,
            "/repos/acme/repo/commits/abc/pulls"
        );
    }

    #[test]
    fn github_creates_the_pr_and_labels_it() {
        let (url, seen) = serve(|s| match (s.method.as_str(), s.path.as_str()) {
            ("GET", _) => (200, "[]".into()),
            ("POST", "/repos/acme/repo/pulls") => {
                (201, r#"{"number":12,"html_url":"https://gh/pr/12"}"#.into())
            }
            ("POST", "/repos/acme/repo/labels") => (422, r#"{"message":"already_exists"}"#.into()),
            _ => (200, "[]".into()),
        });
        let gh = GitHub::new(&url, "acme/repo", "tok", "main").unwrap();
        assert_eq!(gh.open_version_pr().unwrap(), None);
        let pr = gh.create_version_pr("Version Packages", "b").unwrap();
        assert_eq!(
            pr,
            OpenPr {
                id: 12,
                url: Some("https://gh/pr/12".into())
            }
        );
        let seen = seen.lock().unwrap();
        assert_eq!(
            seen[0].path,
            "/repos/acme/repo/pulls?state=open&head=acme%3Achangesetter%2Fversion-packages&per_page=1"
        );
        assert_eq!(seen[1].body["head"], "changesetter/version-packages");
        assert_eq!(seen[1].body["base"], "main");
        assert_eq!(seen[2].path, "/repos/acme/repo/labels");
        assert_eq!(seen[2].body["name"], "changesetter:version");
        assert_eq!(seen[3].path, "/repos/acme/repo/issues/12/labels");
        assert_eq!(
            seen[3].body,
            serde_json::json!({"labels": ["changesetter:version"]})
        );
    }

    #[test]
    fn github_recovery_takes_the_newest_merged_version_pr_in_history() {
        let (url, seen) = serve(|s| {
            if s.path.contains("/compare/") {
                let status = if s
                    .path
                    .contains("/compare/abababababababababababababababababababab...")
                {
                    "ahead"
                } else {
                    "diverged"
                };
                return (200, serde_json::json!({"status": status}).to_string());
            }
            (
                200,
                serde_json::json!([
                    {"number": 1, "merged_at": "2026-01-01T00:00:00Z", "merge_commit_sha": "m1", "labels": [{"name": "changesetter:version"}]},
                    {"number": 2, "merged_at": "2026-02-01T00:00:00Z", "merge_commit_sha": "ABABABABABABABABABABABABABABABABABABABAB", "labels": [{"name": "changesetter:version"}]},
                    {"number": 3, "merged_at": null, "merge_commit_sha": "m3", "labels": [{"name": "changesetter:version"}]},
                    {"number": 4, "merged_at": "2026-03-01T00:00:00Z", "merge_commit_sha": "m4", "labels": []},
                ])
                .to_string(),
            )
        });
        let gh = GitHub::new(&url, "acme/repo", "tok", "main").unwrap();
        assert_eq!(
            gh.recover_merged_version_pr("head").unwrap(),
            Some(MergedPr {
                id: 2,
                commit: "abababababababababababababababababababab".into(),
                target_commit: None
            })
        );
        assert_eq!(
            seen.lock().unwrap()[1].path,
            "/repos/acme/repo/compare/abababababababababababababababababababab...head?per_page=1"
        );
    }

    #[test]
    fn github_recovery_skips_a_merge_outside_history() {
        let (url, _) = serve(|s| {
            if s.path.contains("/compare/") {
                return (200, r#"{"status":"behind"}"#.into());
            }
            (200, r#"[{"number":2,"merged_at":"2026-02-01T00:00:00Z","merge_commit_sha":"abababababababababababababababababababab","labels":[{"name":"changesetter:version"}]}]"#.into())
        });
        let gh = GitHub::new(&url, "acme/repo", "tok", "main").unwrap();
        assert_eq!(gh.recover_merged_version_pr("head").unwrap(), None);
    }

    fn release(tag: &str) -> ReleaseInfo {
        ReleaseInfo {
            tag: tag.into(),
            commit: "c".repeat(40),
            title: "pkg v2.0.0-rc.0".into(),
            notes: "- Notes".into(),
            prerelease: true,
            draft: false,
        }
    }

    #[test]
    fn github_publishes_a_release_only_when_missing() {
        let (url, seen) = serve(|s| match (s.method.as_str(), s.path.as_str()) {
            ("GET", "/repos/acme/repo/releases/tags/v1.0.0") => (200, "{}".into()),
            ("GET", "/repos/acme/repo/releases?per_page=100&page=1") => {
                (200, r#"[{"tag_name":"v0.9.0","draft":true}]"#.into())
            }
            ("GET", _) => (404, r#"{"message":"Not Found"}"#.into()),
            _ => (201, r#"{"html_url":"https://gh/rel/2"}"#.into()),
        });
        let gh = GitHub::new(&url, "acme/repo", "tok", "main").unwrap();
        assert_eq!(gh.publish_release(&release("v1.0.0")).unwrap(), None);
        assert_eq!(
            gh.publish_release(&release("@s/a@v2.0.0-rc.0"))
                .unwrap()
                .as_deref(),
            Some("https://gh/rel/2")
        );
        let seen = seen.lock().unwrap();
        assert_eq!(
            seen[1].path,
            "/repos/acme/repo/releases/tags/%40s%2Fa%40v2.0.0-rc.0"
        );
        assert_eq!(
            seen[2].path,
            "/repos/acme/repo/releases?per_page=100&page=1"
        );
        assert_eq!(
            seen[3].body,
            serde_json::json!({"tag_name": "@s/a@v2.0.0-rc.0", "target_commitish": "c".repeat(40), "name": "pkg v2.0.0-rc.0", "body": "- Notes", "draft": false, "prerelease": true})
        );
    }

    #[test]
    fn github_release_lookup_errors_fail() {
        let (url, _) = serve(|_| (500, "boom".into()));
        let gh = GitHub::new(&url, "acme/repo", "tok", "main").unwrap();
        let err = gh.publish_release(&release("v1")).unwrap_err().to_string();
        assert!(err.contains("HTTP 500"), "{err}");
    }

    #[test]
    fn github_finds_an_existing_draft_in_the_release_list() {
        let (url, seen) = serve(|s| match s.path.as_str() {
            "/repos/acme/repo/releases?per_page=100&page=1" => {
                (200, r#"[{"tag_name":"v0.9.0","draft":true}]"#.into())
            }
            _ => (404, "{}".into()),
        });
        let gh = GitHub::new(&url, "acme/repo", "tok", "main").unwrap();
        assert_eq!(gh.publish_release(&release("v0.9.0")).unwrap(), None);
        assert!(seen.lock().unwrap().iter().all(|s| s.method == "GET"));
    }

    #[test]
    fn commit_ids_from_the_api_are_validated() {
        assert!(sha("--upload-pack=x", "merge_commit_sha").is_err());
        assert!(sha("abc", "merge_commit_sha").is_err());
        assert_eq!(sha(&"A".repeat(40), "x").unwrap(), "a".repeat(40));
        assert!(sha(&"a".repeat(64), "x").is_ok());

        let (url, _) = serve(|_| {
            (
                200,
                serde_json::json!({"results": [{"abc": [
                    {"pullRequestId": 7, "status": "completed", "sourceRefName": "refs/heads/changesetter/version-packages", "lastMergeCommit": {"commitId": "abc"}, "lastMergeTargetCommit": {"commitId": "-x"}},
                ]}]})
                .to_string(),
            )
        });
        let err = azure(&url)
            .merged_version_pr("abc")
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("lastMergeTargetCommit is not a commit id"),
            "{err}"
        );
    }

    #[test]
    fn github_recovery_treats_unrelated_history_as_not_contained() {
        let (url, _) = serve(|s| {
            if s.path.contains("/compare/") {
                return (404, r#"{"message":"No common ancestor"}"#.into());
            }
            (200, serde_json::json!([{"number": 2, "merged_at": "2026-02-01T00:00:00Z", "merge_commit_sha": "c".repeat(40), "labels": [{"name": "changesetter:version"}]}]).to_string())
        });
        let gh = GitHub::new(&url, "acme/repo", "tok", "main").unwrap();
        assert_eq!(gh.recover_merged_version_pr("head").unwrap(), None);
    }

    #[test]
    fn github_updates_the_open_pr_and_keeps_its_label() {
        let (url, seen) = serve(|s| match s.method.as_str() {
            "PATCH" => (200, r#"{"number":12}"#.into()),
            _ => (200, "[]".into()),
        });
        let gh = GitHub::new(&url, "acme/repo", "tok", "main").unwrap();
        gh.update_version_pr(&OpenPr { id: 12, url: None }, "new body")
            .unwrap();
        let seen = seen.lock().unwrap();
        assert_eq!(seen[0].method, "PATCH");
        assert_eq!(seen[0].path, "/repos/acme/repo/pulls/12");
        assert_eq!(seen[0].body, serde_json::json!({"body": "new body"}));
        assert_eq!(seen[1].path, "/repos/acme/repo/issues/12/labels");
        assert_eq!(
            seen[1].body,
            serde_json::json!({"labels": ["changesetter:version"]})
        );
    }
}
