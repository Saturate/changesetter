use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::Context;

use crate::errors::ChangesetterError;

pub fn find_repo_root() -> anyhow::Result<PathBuf> {
    let output = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .map_err(|_| ChangesetterError::GitNotFound)?;

    if !output.status.success() {
        anyhow::bail!(ChangesetterError::NotAGitRepo);
    }

    let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
    Ok(PathBuf::from(path))
}

pub fn is_working_tree_clean(repo_root: &Path) -> anyhow::Result<bool> {
    let output = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(repo_root)
        .output()
        .map_err(|_| ChangesetterError::GitNotFound)?;

    Ok(output.stdout.is_empty())
}

pub fn is_ignored(repo_root: &Path, path: &Path) -> anyhow::Result<bool> {
    let output = Command::new("git")
        .args(["check-ignore", "-q", "--"])
        .arg(path)
        .current_dir(repo_root)
        .output()
        .map_err(|_| ChangesetterError::GitNotFound)?;

    Ok(output.status.success())
}

/// The name git tracks `path` under when it differs from `path` only in the
/// case of the file name. With `core.ignorecase`, git keeps the old name after
/// a plain rename and `git add` of the new one stages nothing.
pub fn tracked_under_other_case(repo_root: &Path, path: &str) -> anyhow::Result<Option<String>> {
    let git = |args: &[&str]| {
        Command::new("git")
            .args(args)
            .current_dir(repo_root)
            .output()
            .map_err(|_| ChangesetterError::GitNotFound)
    };
    let ignores_case = git(&["config", "--type=bool", "core.ignorecase"])?;
    if String::from_utf8_lossy(&ignores_case.stdout).trim() != "true" {
        return Ok(None);
    }
    let pathspec = format!(":(top,icase,literal){path}");
    let output = git(&["ls-files", "-z", "--full-name", "--", &pathspec])?;
    if !output.status.success() {
        anyhow::bail!(
            "git ls-files failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let listed = String::from_utf8_lossy(&output.stdout);
    let tracked: Vec<&str> = listed
        .split('\0')
        .filter(|name| name.eq_ignore_ascii_case(path))
        .collect();
    let file_name = |p: &str| p.rsplit('/').next().map(str::to_string);
    if tracked
        .iter()
        .any(|name| file_name(name) == file_name(path))
    {
        return Ok(None);
    }
    Ok(tracked.first().map(|name| (*name).to_string()))
}

/// A file under the changeset dir that differs between a base and the
/// working tree.
#[derive(Debug)]
pub struct ChangedFile {
    pub path: String,
    pub deleted: bool,
}

/// Changeset files added, changed or deleted since `base`: committed on this
/// branch, staged, unstaged or still untracked. Local gates run before the
/// commit, so committed-only would miss the changeset they are meant to find;
/// CI checkouts are clean, so for them this is the same as `base...HEAD`.
pub fn diff_changeset_files(
    repo_root: &Path,
    base: &str,
    changeset_dir: &str,
) -> anyhow::Result<Vec<ChangedFile>> {
    let dir_arg = format!("{changeset_dir}/");

    let merge_base = merge_base(repo_root, base)?;

    // -z, because without it git quotes any path with non-ASCII or `"` in
    // it, and the quoted name no longer ends in `.md`. --no-renames turns a
    // rename into a delete plus an add, so the new name is read like any
    // other added file.
    let tracked = run_git(
        repo_root,
        &[
            "diff",
            "--name-status",
            "-z",
            "--no-renames",
            &merge_base,
            "--",
            &dir_arg,
        ],
    )?
    .ok_or_else(|| anyhow::anyhow!("git diff against {base} failed"))?;

    let untracked = run_git(
        repo_root,
        &[
            "ls-files",
            "-z",
            "--others",
            "--exclude-standard",
            "--",
            &dir_arg,
        ],
    )?
    .ok_or_else(|| anyhow::anyhow!("git ls-files failed"))?;

    let mut files = std::collections::BTreeMap::new();
    let mut fields = tracked.split('\0').filter(|f| !f.is_empty());
    while let (Some(status), Some(path)) = (fields.next(), fields.next()) {
        files.insert(path.to_string(), status == "D");
    }
    for path in untracked.split('\0').filter(|f| !f.is_empty()) {
        files.insert(path.to_string(), false);
    }
    Ok(files
        .into_iter()
        .map(|(path, deleted)| ChangedFile { path, deleted })
        .collect())
}

/// Reads a changeset file the diff reported, relative to the repo root. The
/// content ends up in a PR comment, so a symlink is refused instead of
/// followed out of the repo.
pub fn read_changeset_file(repo_root: &Path, path: &str) -> anyhow::Result<String> {
    let full = repo_root.join(path);
    let meta = std::fs::symlink_metadata(&full).with_context(|| format!("reading {path}"))?;
    if !meta.is_file() {
        anyhow::bail!("{path} is not a regular file");
    }
    let root = repo_root.canonicalize()?;
    if !full.canonicalize()?.starts_with(&root) {
        anyhow::bail!("{path} resolves outside the repository");
    }
    std::fs::read_to_string(&full).with_context(|| format!("{path} is not valid UTF-8"))
}

/// Whether anything changed since the branch left `base`: committed, staged,
/// unstaged or untracked (and not gitignored).
pub fn has_changes_since(repo_root: &Path, base: &str) -> anyhow::Result<bool> {
    Ok(!changed_paths_since(repo_root, base)?.is_empty())
}

/// Every path changed since the branch left `base`, relative to the repo
/// root: committed, staged, unstaged or untracked (and not gitignored). A
/// rename lists both names, since both sides changed.
pub fn changed_paths_since(repo_root: &Path, base: &str) -> anyhow::Result<Vec<String>> {
    let merge_base = merge_base(repo_root, base)?;
    let changed = run_git(
        repo_root,
        &["diff", "--name-only", "-z", "--no-renames", &merge_base],
    )?
    .ok_or_else(|| anyhow::anyhow!("git diff against {base} failed"))?;
    let untracked = run_git(
        repo_root,
        &["ls-files", "-z", "--others", "--exclude-standard"],
    )?
    .ok_or_else(|| anyhow::anyhow!("git ls-files failed"))?;
    let paths: std::collections::BTreeSet<String> = changed
        .split('\0')
        .chain(untracked.split('\0'))
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect();
    Ok(paths.into_iter().collect())
}

/// The commit where HEAD's branch left `base`. `base...HEAD` diffs against
/// it; diffing it against the working tree also takes in uncommitted changes.
fn merge_base(repo_root: &Path, base: &str) -> anyhow::Result<String> {
    let out = run_git(repo_root, &["merge-base", base, "HEAD"])?.ok_or_else(|| {
        ChangesetterError::BaseRefUnavailable {
            base: base.to_string(),
        }
    })?;
    Ok(out.trim().to_string())
}

/// Runs git and returns stdout, or `None` if git exited with an error.
pub(crate) fn run_git(repo_root: &Path, args: &[&str]) -> anyhow::Result<Option<String>> {
    let output = Command::new("git")
        .args(args)
        .current_dir(repo_root)
        .output()
        .map_err(|_| ChangesetterError::GitNotFound)?;
    Ok(output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned()))
}

/// Runs git with `input` on stdin and returns its output, whatever the
/// exit status.
pub(crate) fn output_with_input(
    repo_root: &Path,
    args: &[&str],
    input: &str,
) -> anyhow::Result<std::process::Output> {
    use std::io::Write;
    let mut child = Command::new("git")
        .args(args)
        .current_dir(repo_root)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|_| ChangesetterError::GitNotFound)?;
    // A git that exits before reading all of stdin closes the pipe; its exit
    // status says why, so the write error isn't the one to report.
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(input.as_bytes());
    }
    Ok(child.wait_with_output()?)
}

pub fn modified_tracked_files(
    repo_root: &Path,
    paths: &std::collections::BTreeSet<String>,
) -> anyhow::Result<Vec<String>> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let mut args = vec!["--literal-pathspecs", "ls-files", "-m", "-z", "--"];
    args.extend(paths.iter().map(String::as_str));
    let modified = run_git(repo_root, &args)?.context("git ls-files failed")?;
    Ok(modified
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect())
}

pub fn git_add(repo_root: &Path, paths: &[&str]) -> anyhow::Result<()> {
    let mut cmd = Command::new("git");
    cmd.args(["--literal-pathspecs", "add"])
        .current_dir(repo_root);
    for path in paths {
        cmd.arg(path);
    }
    let output = cmd.output()?;
    if !output.status.success() {
        anyhow::bail!(
            "git add failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(())
}

/// The staged content of `path` as git would check it out, or as it's stored
/// when a filter can't undo that. `None` when nothing is staged under exactly
/// that name.
pub fn staged_text(repo_root: &Path, path: &str) -> anyhow::Result<Option<String>> {
    let object = format!(":0:./{path}");
    match run_git(repo_root, &["cat-file", "--filters", &object])? {
        Some(text) => Ok(Some(text)),
        None => run_git(repo_root, &["cat-file", "blob", &object]),
    }
}

pub fn git_commit(repo_root: &Path, message: &str) -> anyhow::Result<()> {
    let mut args = identity_fallback(repo_root)?;
    args.extend(["commit", "-F", "-"].map(str::to_string));
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = output_with_input(repo_root, &args, message)?;
    if !output.status.success() {
        anyhow::bail!(
            "git commit failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(())
}

pub fn tag_exists(repo_root: &Path, tag: &str) -> anyhow::Result<bool> {
    let output = Command::new("git")
        .args(["rev-parse", "-q", "--verify", &format!("refs/tags/{tag}")])
        .current_dir(repo_root)
        .output()
        .map_err(|_| ChangesetterError::GitNotFound)?;
    // 1 is "no such ref"; anything else (128) is git failing, which must not
    // read as "untagged" to a caller deciding whether to release.
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => anyhow::bail!(
            "git rev-parse failed for tag {tag}: {}",
            String::from_utf8_lossy(&output.stderr)
        ),
    }
}

/// `-c user.name=… -c user.email=…` when git has no usable identity, as on a
/// fresh CI agent, so a commit or annotated tag doesn't fail with "Committer
/// identity unknown". Empty when an identity is configured or set through
/// the environment, which then wins.
pub fn identity_fallback(repo_root: &Path) -> anyhow::Result<Vec<String>> {
    if run_git(repo_root, &["var", "GIT_COMMITTER_IDENT"])?.is_some() {
        return Ok(Vec::new());
    }
    Ok([
        "-c",
        "user.name=changesetter",
        "-c",
        "user.email=changesetter@users.noreply.github.com",
    ]
    .map(str::to_string)
    .to_vec())
}

pub fn git_tag(repo_root: &Path, tag: &str, message: Option<&str>) -> anyhow::Result<()> {
    // With --cleanup=verbatim a message without a final newline runs into
    // the signature git appends for tag.gpgSign, and the tag won't verify.
    let message = message.map(|m| {
        if m.ends_with('\n') {
            m.to_string()
        } else {
            format!("{m}\n")
        }
    });
    // An annotated tag needs a tagger, which a fresh CI agent may not have.
    let mut args = identity_fallback(repo_root)?;
    // The message goes on stdin: a long changelog section passed as an
    // argument overruns the command line limit, 32767 characters on Windows.
    match &message {
        Some(_) => {
            args.extend(["tag", "-a", tag, "-F", "-", "--cleanup=verbatim"].map(str::to_string))
        }
        // tag.gpgSign would turn this into a signed tag that needs a message.
        None => args.extend(["tag", "--no-sign", tag].map(str::to_string)),
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = output_with_input(repo_root, &args, message.as_deref().unwrap_or_default())?;
    if !output.status.success() {
        anyhow::bail!(
            "git tag failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(())
}
