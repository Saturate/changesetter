# Changelog

## 0.15.1, 0.2.1, 0.2.1 - 2026-12-09

### changesetter

`tag --push` and `version-pr` push tags to Azure Repos again: Azure Repos has no atomic push, so the tags now go in a plain push there

### changesetter-azure-pipelines

The release task pushes to Azure Repos again: Azure Repos has no atomic push, so the task checks origin for the tags, then pushes the release commit, then its tags

### changesetter-release-task

The release task pushes to Azure Repos again: Azure Repos has no atomic push, so the task checks origin for the tags, then pushes the release commit, then its tags

## 0.15.0 - 2026-12-09

### changesetter

Entries in a grouped changelog with `links = true` list their work items after the pull request: `([!31](…), [AB#1234](…), [63c42f2](…))`. They come from `AB#1234` in the commit that added the changeset or the merge that names its pull request, and from the `Related work items:` line Azure DevOps writes into merge messages. On Azure DevOps, `version-pr` also asks the API for the work items linked to each pull request and the `AB#1234`s its description names. On Azure DevOps, `#1234` and `AB#1234` in entries now link to the work item; a `#` entry in `[[changelog.issue_links]]` keeps `#1234` pointing elsewhere. Templates get `work_items` on each entry, with `id` and `url`, and `--output json` lists them as `work_items`.

## 0.14.0 - 2026-12-09

### changesetter

Version PR templates get the same entry fields as changelog templates: `text`, `body`, `bump`, `group`, `pr_url`, `commit_url`, `author` and `inherited_from`, next to `summary`, `kind`, `scope`, `pr`, `commit` and `generated`. Two more say what changesetter would leave out: `dependency_list` for the "Updated dependencies" entry, and `skip` for an entry a `skip` group hides. Each details section also gets `entries`: every package's entries in it, each changeset once and without the dependency lists, so a template can write the section from them instead of the finished `body` without losing a pull request that only one of the packages has. Each package's own bump and dependency list stay in `releases[].entries`. The `linkify` filter works in version PR templates too. changesetter still decides which packages share a section and which sections are dropped to fit the limit.

The version PR description leaves out each package's "Updated dependencies" list; the changelogs keep it. The description already shows every new version, and the list kept apart packages whose own entries are the same, so one changeset naming a package and its dependent showed its text twice. Those packages now share one section. In a version PR template, `details[].body` is the text without the list, and `releases[].changelog` still has it.

## 0.13.0 - 2026-12-08

### changesetter

On Azure DevOps, `version-pr` asks the API which completed pull request was merged as a changeset's commit when the commit message names none, as a squash merge with a custom message does. The version PR table and templates, and changelogs with `links`, then show that pull request. A failed lookup only warns, and `--print-context` and a local `version` still read pull requests from commit messages alone.

## 0.12.0 - 2026-12-08

### changesetter

The text under each new version heading in a changelog can be written from a minijinja template, set with `template` or `template_file` under `[changelog]`. The template gets the release (with its tag and the previous one, for compare links), each entry with its summary, type, scope, pull request, commit and author, and the entries per group in the configured order; `pr_ref`, `linkify` and `upper_first` are there as filters. changesetter keeps writing the version heading and the none-bump section, so tag messages, GitHub releases and the version PR show the same text. A template that fails, or that writes a line which would end the version's section when release notes are read back, fails the run before any file is written. Without a template, changelogs are written as before.

`version-pr` now also warns about a shallow clone when a changelog template, or a grouped changelog with `links`, needs pull requests and commits from the history. Version PR templates get the `upper_first` filter too, and a byte order mark at the start of any template file no longer reaches the output.

## 0.11.0 - 2026-12-07

### changesetter

The version PR description is written from a template, set under `[version_pr]` in `changesetter.toml`. `preset = "table"` lists every package in a table with its version and pull requests, then the changelog entries; when the description is over the forge's limit (4000 characters on Azure DevOps) only the entries are dropped, so every package stays visible unless the table alone is over the limit. `preset = "sections"` is the layout so far and stays the default. `template` or `template_file` takes a minijinja template of your own, and `changesetter version-pr --provider azure --print-context` prints what it sees, with no token needed.

`priority` takes globs over package names or paths and keeps the details of earlier groups longest when entries are dropped; `concise` lists matching packages without details. A template that fails to render fails `version-pr` before the version branch is pushed or the version PR is touched. When the description is too long, only package sections are dropped now, and the "Dependency updates only" and "Not versioned" lists stay. When those lists alone are over the limit, the description is cut at the end of a line with a note saying it was truncated.

On GitLab and Azure DevOps, changelog entries link their pull request as `[!42](…)` instead of `[#42](…)`, since `#42` is an issue or work item there.

### Internal

Documents that dependency cascading bumps a dependent's version but leaves the version range it declares unchanged, and what Cargo, npm and Helm do with a stale range.

## 0.10.1 - 2026-12-02

### changesetter

`check` warns about each `ignore` entry that matches no package, and fails on it with `--strict`. `ignore` takes package names, so a path or a typo used to ignore nothing without saying so, and the package was still versioned and released. When the entry is a package's directory, the warning names that package. The README and the full configuration example had `ignore` below a `[table]` header, where TOML reads it as part of that table; both now put it at the top.

Code fences inside list items are found by their indent from the item's text, so a fence indented with a tab or 4 spaces under `- ` no longer gets issue links inserted or headings rewritten.

`release` checks the tags it will create before it bumps, commits or deletes anything, also with `--dry-run` and `--no-commit`. A tag that already exists or is blocked by one (`ui` blocks `ui/v1.0.1`), two releases that format to the same tag name, or a name git rejects (such as a Godot project name with a space) used to fail after the version commit, with some tags created and the changesets already consumed, so a rerun reported nothing to release. If tagging still fails after the commit, the error lists the missing tags and points at `changesetter tag --since HEAD^`, and a later `release` warns when the last commit bumped versions that have no local tag.

The GitHub Action and the Azure DevOps task push the release commit with its tags named in one atomic push. `--follow-tags` skipped a tag the remote already had, so a checkout without tags could push the release commit with one package's tag missing. Both now also push a commit that releases nothing, from a `none`-only or empty changeset, and refuse to release on a run that isn't for a branch. The Azure task fails when `release` fails, instead of reporting nothing to release.

The release commit now includes the bumped `project.godot`, which it used to leave uncommitted. Lightweight tags (`tag_annotated = false`) are created with `--no-sign`, so `tag.gpgSign` in the git config no longer makes them fail.

## 0.10.0 - 2026-11-30

### changesetter

`[changelog] include_dependencies = true` writes the changesets behind a dependency cascade into the dependent's changelog, named after the package they came from, instead of a list of bumped versions; a `[[changelog.groups]]` entry with `from` puts them under a heading of their own

The cascade is followed through every package in between, cascade-only packages add nothing of their own, and a changeset naming both packages appears once. Groups that only have `from` leave the package's own entries ungrouped. The version PR description follows the same layout, and packages with identical changelog text now share one section there.

## 0.9.0, 0.2.0, 0.1.1, 0.2.0 - 2026-11-27

### changesetter

A dependency cascade's changelog entry lists every bumped dependency with its new version, instead of naming only the first one

`check --base` warns about packages with changed files that no changeset on the branch names, and lists them in `uncovered`; `--strict` makes that fail

`check` fails when a changeset names a package that doesn't exist, listing the file and name in `unknown_packages`

A typo in a package name used to pass the PR check and then fail `version` on `main`. Checks that passed with such a changeset now exit 1.

Empty changesets (`---` followed directly by `---`) are valid, as in `@changesets/cli`, and `add --empty` writes one

`check` counts an empty changeset, and `version` and `release` delete it without bumping anything or writing its body to a changelog. A changeset with only `type:` or `scope:` and no package is still an error.

`post_bump` hook output goes to stderr, so `release --output json` stays valid JSON when a hook prints, and hooks no longer see `SYSTEM_ACCESSTOKEN`, `GITHUB_TOKEN` or `GH_TOKEN`

`rust-version` is 1.88, the oldest Rust that builds changesetter; it said 1.85, which `cargo install` on 1.85 to 1.87 failed with

Releases publish a `SHA256SUMS` file and a GitHub build provenance attestation for the binaries, and the install docs show how to verify a pinned download

Annotated tags end their message with a newline, so a signed tag (`tag.gpgSign`) verifies instead of having its signature run into the message

`status --released-by <rev>` lists the packages whose version a commit changed against its first parent, with their tags, and works on a checkout with fetch depth 2

Its JSON and `tag --output json` are documented as a stable interface.

`changesetter tag` creates the missing tags for the current package versions, and `[tag] skip` keeps matching packages versioned but untagged

`tag --since <rev>` only tags packages whose version changed since `<rev>` and fails on a version collision; `--push` checks the remote and pushes the new tags atomically. `[tag] skip` takes globs over package names and paths, and applies to `release`, `tag` and the `tag` field of `status --output json`.

`changesetter version-pr --provider azure|github` runs the version-PR loop: it tags what a merged version PR released, then creates or updates the next version PR

Pipelines that call the binary directly no longer have to script the PR API calls. The PR description is a changelog preview per package, with cascade-only bumps on one line, cut to Azure DevOps' 4000-character limit when needed.

`version-pr --provider github` creates GitHub Releases and finishes a version PR merge whose run was cancelled, and `tag` annotates tags with the version's changelog section

The release action's version-PR mode now runs `changesetter version-pr` instead of its own scripts. `--no-github-release` and `--draft` match the action's inputs.

Its JSON names the merge commit the tags are on and whether this run finished an earlier merge's release (`commit`, `recovered`).

### changesetter-azure-pipelines

The extension package includes the installer both tasks load and their npm dependencies, which `npm run build` didn't put in each task folder

The tasks download the CLI from its `changesetter@v<version>` release instead of a `v<version>` URL that doesn't exist, and verify it against the release's `SHA256SUMS` when one is published

Version-PR releases tag every package the merge bumped, so monorepos without a root version release instead of failing

The task runs `changesetter tag --since <merge target> --push`, which follows `[tag] format` and `[tag] skip` and pushes the tags atomically. It needs changesetter 0.9.0 or newer.

Version PR mode runs `changesetter version-pr`, so the version PR description is a per-package changelog preview, and the new `versionPrId` output names the PR

It needs changesetter 0.9.0 or newer.

Output `releases[].name` is now the package name instead of the repository folder, and tags are annotated with the package's changelog section (lightweight with `[release] tag_annotated = false`). `post_bump` hooks run in a temporary worktree of HEAD, without `SYSTEM_ACCESSTOKEN`.

### changesetter-check-task

The extension package includes the installer both tasks load and their npm dependencies, which `npm run build` didn't put in each task folder

The tasks download the CLI from its `changesetter@v<version>` release instead of a `v<version>` URL that doesn't exist, and verify it against the release's `SHA256SUMS` when one is published

The check task reports a changeset that names an unknown package as such, instead of "No changeset found", and shows the uncovered-package warning in the log and the PR comment

It also passes the `base` input to the CLI as one argument instead of through a shell.

### changesetter-release-task

The extension package includes the installer both tasks load and their npm dependencies, which `npm run build` didn't put in each task folder

The tasks download the CLI from its `changesetter@v<version>` release instead of a `v<version>` URL that doesn't exist, and verify it against the release's `SHA256SUMS` when one is published

Version-PR releases tag every package the merge bumped, so monorepos without a root version release instead of failing

The task runs `changesetter tag --since <merge target> --push`, which follows `[tag] format` and `[tag] skip` and pushes the tags atomically. It needs changesetter 0.9.0 or newer.

Version PR mode runs `changesetter version-pr`, so the version PR description is a per-package changelog preview, and the new `versionPrId` output names the PR

It needs changesetter 0.9.0 or newer.

Output `releases[].name` is now the package name instead of the repository folder, and tags are annotated with the package's changelog section (lightweight with `[release] tag_annotated = false`). `post_bump` hooks run in a temporary worktree of HEAD, without `SYSTEM_ACCESSTOKEN`.

## 0.1.2, 0.1.2 - 2026-11-23

### changesetter-azure-pipelines

Release pushes are atomic, so a rejected branch push no longer leaves its tags behind on origin

### changesetter-release-task

Release pushes are atomic, so a rejected branch push no longer leaves its tags behind on origin

### Internal

Release pushes are atomic, so a rejected branch push no longer leaves its tags behind on origin

## 0.8.0, 0.1.1, 0.1.1 - 2026-11-23

### changesetter

`changesetter check --output json` reports the changesets a branch adds, changes or deletes, with their bumps and text

`check --base` now also fails on a changeset it can't parse, instead of only counting files, refuses a changeset that is a symlink, and no longer skips changesets with non-ASCII characters or quotes in their name. Staged and untracked changesets still count. The check action uses the report to show each changeset's text and bumps in a collapsed section of the PR comment, and needs this release or newer.

Skip Cargo workspace roots without a shared version

A root `Cargo.toml` with `[workspace.package]` but no `version` was detected as a nameless package at `0.0.0`, which `changesetter version` then failed to bump. That root is now skipped and its member crates are still detected. A virtual workspace with a single member crate now counts as a single-package repo, so its tags change from `member@v1.2.3` to `v1.2.3`.

### changesetter-azure-pipelines

Fix the Azure Pipelines release task treating every push after the first
release as a version PR merge and failing on the already existing tag. It now
releases only when the built commit is a completed version PR's merge commit,
skips the tag if it already exists on origin at that commit so a re-run works,
fails on a tag at a different commit (a version collision), and still opens a
version PR for changesets merged while the version PR was open. Changesets in
subdirectories now count, and a lone `.changeset/README.md` no longer opens an
empty version PR. A failed
Azure DevOps API call now fails the task instead of skipping the release. The
version-PR pipeline example in the Azure DevOps docs uses the same merge commit
lookup.

### changesetter-release-task

Fix the Azure Pipelines release task treating every push after the first
release as a version PR merge and failing on the already existing tag. It now
releases only when the built commit is a completed version PR's merge commit,
skips the tag if it already exists on origin at that commit so a re-run works,
fails on a tag at a different commit (a version collision), and still opens a
version PR for changesets merged while the version PR was open. Changesets in
subdirectories now count, and a lone `.changeset/README.md` no longer opens an
empty version PR. A failed
Azure DevOps API call now fails the task instead of skipping the release. The
version-PR pipeline example in the Azure DevOps docs uses the same merge commit
lookup.

## 0.7.0 - 2026-11-12

### changesetter

Pull request, commit and issue links in changelog entries

`[changelog] links = true` ends each grouped changelog entry with the pull request and commit it came from, like `([#31](…/pull/31), [63c42f2](…/commit/…))`, and turns issue references such as `#12` into links. `[[changelog.issue_links]]` adds other trackers (`prefix = "GAME-"`, `url = "https://jira…/GAME-{id}"`). Links point at the `origin` remote, or `repo_url`, and understand GitHub, GitLab and Azure DevOps.

Where each changeset came from is read from local git, with no network calls: the commit that added the file, its author, and the pull request number from a squash-merge subject or the merge commit that brought it in. `release` and `status --output json` now include `commit`, `author` and `pr` for every entry.

On Windows, changesets in subdirectories are now named with `/` (`team/fix`) in `status --output json` and everywhere else, as on other platforms.

## 0.6.0 - 2026-11-12

### changesetter

Grouped changelogs and typed changesets

Changesets can carry a conventional `type:` and `scope:` in their front matter (`changesetter add --type fix --scope ui`), or a prefix on the summary like `fix(ui): ...`. Without either, the type follows the bump. Set `group = true` under `[changelog]`, or list your own `[[changelog.groups]]` with `types`, a `match` glob and `skip` (which never hides a breaking entry), to list each new version's entries under a heading per group. The default stays a flat list. The bump alone still decides the version, and a `breaking` type on a non-major bump warns.

`release --output json` and `status --output json` now list every entry's id, bump, type, scope, group and summary, for releases and none-bump entries alike. The `--dry-run` summary now goes to stderr, so with `--output json` only JSON is on stdout, and a run with nothing to release prints JSON with empty lists instead of nothing.

`changesetter add -m "text"` now writes the message as plain text instead of a `####` heading.

Docs: type and scope, grouped changelogs, the JSON entries, plain `vX.Y.Z` tags for a single configured package, and a recipe for building before committing with `release --no-commit`.

### Internal

Fixed docs links that pointed at `/docs/...` and returned 404, since the site serves pages from the root. Removed the GitHub Pages workflow, which failed on every docs change because the docs are hosted on Vercel.

## 0.5.2 - 2026-11-09

### changesetter

#### `check --base` passes when nothing changed

`changesetter check --base <ref>` failed with "no changeset files found" even when the branch had no changes since `<ref>`, for example a local gate running on `main` against `origin/main`. With no commits, staged, unstaged or untracked files since the base, there's nothing to describe, so the check now passes and says so. Any change still needs a changeset, including one outside `.changeset/`.

## 0.5.1 - 2026-11-09

### changesetter

#### `check --base` counts changesets you haven't committed yet

`changesetter check --base <ref>` used to compare commits only, so a pre-commit hook or local gate couldn't find the changeset it was about to commit. It now counts changesets added since the branch left `<ref>` whether they are committed, staged or untracked. Files matched by `.gitignore` don't count, and neither do changesets deleted from the working tree. CI checkouts are clean, so results there are unchanged.

The repo now ships a `LICENSE` file with the MIT terms that `Cargo.toml` already declared, and the published crate includes it.

## 0.5.0 - 2026-11-09

### changesetter

#### Godot projects

changesetter now versions Godot projects. It finds `project.godot` and reads the name from `config/name` and the version from `config/version`, both under `[application]`. A release replaces only the `config/version` line and leaves the rest of the file byte for byte, line endings included. Godot leaves the key out until a version is set. Auto-detection skips projects without it, so a demo project inside a library repo doesn't turn into a package. To start versioning one, list it under `[[package]]` with `type = "godot"`: it reads as `0.0.0`, and the first release inserts the line right after `config/name`. A version that isn't `x.y.z`, such as `"1.0"`, is an error naming the file. If your repo has a versioned `project.godot` you don't release, add its name to `ignore`.

`name` and `type` under `[[package]]` now do what the docs say. Before, both were ignored. `name` replaces the name read from the manifest, so a game called `"Slopocalypse"` can be released as `slopocalypse: minor`, and the auto-detected entry under the old name goes away. `type` picks the adapter for the path, which matters when a directory has more than one manifest, and an unknown `type` is now an error. If your config sets a `name` that differs from the manifest, changesets must now use the configured name.

##### Wildcards in `ignore`

`ignore` entries can now use `*` and `?`, so `ignore = ["*_core", "*_gd"]` covers every crate with those suffixes, including ones added later. Entries without wildcards still match the whole name exactly. A nameless package, such as a Cargo workspace root, is ignored with `""`.

## 0.4.4 - 2026-11-04

### changesetter

#### None-bump changesets stay out of the release notes

A `none` changeset for a package that also gets a real bump was folded into that release's changelog entry, tag message and GitHub release notes. It now goes under the none-bump heading ("Internal" by default), or nowhere with `none_bump = "omit"`, as the docs describe. The version PR's changelog preview also shows the changelog on a first release, when CHANGELOG.md is a new file.

## 0.4.3 - 2026-10-22

### changesetter

#### Releases with no name read cleanly

A package with no name, such as a Cargo workspace root versioned through `[workspace.package]`, broke several release strings. The release action's version PR "Changelog preview" came out as `### 0.1.0@CHANGELOG.md` with an empty body, because the empty name was dropped when the release fields were split. The preview now reads the right section and heads it with the bare version. The GitHub Release is titled `v0.1.0` instead of ` v0.1.0`, the release commit says `chore: release 0.1.0` instead of `chore: release @0.1.0`, and `changesetter status` no longer leaves a stray space before the version.

## 0.4.2 - 2026-10-22

### changesetter

#### None-bump entries without a release go under Unreleased

A release run with only `none` changesets wrote an `### Internal` section with no version heading above it, so it ended up inside the next version's section and its release notes. With `per_package = true`, `none` entries for packages that weren't being released (including a repo-wide `default: none`) were dropped. These entries now go under an `## Unreleased` heading at the top of the right changelog (every package's changelog for `default: none` in per-package mode, but not a private workspace root), and the next release written to that changelog folds them into its version section, tag message and GitHub release notes. A none-only run commits as `chore: add unreleased changelog notes` and creates no tags. New sections always go at the top, even in a changelog without a title, Keep a Changelog's `## [Unreleased]` spelling and CRLF line endings are kept, and release notes stop at Unreleased headings, `## [1.0.0]` or `## v1.0.0` headings and version link references. Headings in changeset bodies now render one level below the entry heading: a `## Title` on the first line becomes `####`, and later `#`, `##`, `###` or `####` headings (Setext ones too) become `#####`, so a heading in a body can't cut a version's notes short. Version link references in a body (`[1.0.0]: https://...`) get one space of indent so they don't end the entry either. Indented headings keep their indent, and `===`/`---` only counts as an underline below a plain paragraph. Code blocks are left as written, and one a body never closes is closed at the end of that body. A line starting with `## ` or `### ` inside a code block in a changeset body still ends the entry's section, so `changesetter add` and `status` now warn about it. The version PR's changelog preview now shows each release's full section, absorbed notes included. `none_bump = "omit"` still writes nothing.

## 0.4.1 - 2026-10-21

### changesetter

#### None-bump changesets stay out of the release notes

A `none` changeset for a package that also gets a real bump was folded into that release's changelog entry, tag message and GitHub release notes. It now goes under the none-bump heading ("Internal" by default), or nowhere with `none_bump = "omit"`, as the docs describe. The version PR's changelog preview also shows the changelog on a first release, when CHANGELOG.md is a new file.

### Internal

The release action's version-PR mode now tags every package a version PR
bumped, in the configured tag format, finishes a release a cancelled run left
halfway, and finds pending changesets through the CLI. Direct mode now pushes
its release commit and fails when `changesetter release` fails.

Revert two commits that were pushed to main by accident.


## 0.4.0 - 2026-10-16

### changesetter

The install action now only picks CLI releases that have binaries when
resolving `latest`, authenticates its API call to avoid shared rate limits,
and reports a clear error when a version has no binary.

#### `status --output json`

`changesetter status --output json` prints pending changesets, each
package's current version and tag (and whether that tag exists), and the
releases that would be made. CI integrations use it instead of globbing
`.changeset/` or building tag names by hand.


## 0.3.3 - 2026-10-16

### changesetter

Reading the changeset directory no longer follows symlinked subdirectories, so
a link like `.changeset/loop -> ..` can't crash changesetter with a stack
overflow. Symlinked `.md` files are still read. `changeset_dir` in
`changesetter.toml` must now be a relative path inside the repository:
absolute paths and `..` are rejected at load with a clear error, and a
trailing slash (`.changeset/`) is accepted and normalised.

CI now fails a release run when `changesetter release` fails instead of
reporting success, rejects a stale Cargo.lock, and lints workflows and
action scripts.


## 0.3.2 - 2026-10-16

### changesetter

Fix version PR not being created after the first release. The check-merged
step matched historically merged version PRs instead of checking whether HEAD
is the actual merge commit. The lookup now asks GitHub which PR HEAD belongs
to, and a failed lookup (bad token, rate limit) fails the job instead of
silently skipping the release. The version-PR docs now use
`cancel-in-progress: false`, since cancelling the merge commit's run skips
that release.

Release binaries are built for every CLI release again. Tags pushed by the
release workflow never triggered the binary build, so `changesetter@v0.3.1`
shipped without binaries and `actions/install` failed for everyone.


## 0.3.1 - 2026-10-16

### changesetter

Fix the changeset check workflow reporting "Missing" on every PR and failing
when it posts its comment.

Fix the release action's notes and error handling. Release notes kept only
part of a version's section when it was the last one in CHANGELOG.md (every
first release), and the version could match a longer one (`1.0.1` in
`1.0.10`). Every version in a shared monorepo heading now matches, not only
the first, and a changeset heading like `## 2FA support` no longer ends the
notes early. A failing `changesetter version`, such as a `post_bump` hook, no
longer opens a half-bumped version PR; the job now fails instead, which
includes a malformed changeset file that used to give an empty version PR.


## 0.3.0 - 2026-08-10

### changesetter

#### Publish to crates.io on version tags

#### Support custom changeset directory and recursive reading


## 0.2.0 - 2026-08-03

### changesetter

#### Add Python, .NET, and Helm adapters, pre-release mode, fixed/linked package groups, dependency cascading, version-PR action, and documentation site


## 0.1.1 - 2026-07-31

#### Initial release

Polyglot changeset management CLI with support for Cargo and npm
ecosystems. Includes init, add, check, status, version, and release
commands. Ships GitHub Actions for CI integration.

#### Improve release pipeline, fix git tag annotation stripping, fix action script injection

#### Add comprehensive test suites: compat read, integration, and insta snapshots (162 total tests)
