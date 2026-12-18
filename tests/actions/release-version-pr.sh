#!/usr/bin/env bash
# Runs the version-PR and direct-push steps of actions/release/action.yml
# against real git repos (a bare origin and a clone per scenario) and a mock
# GitHub API (mock-github.py), since the flow can't be exercised by PR CI
# without merging a real version PR.
# Usage: tests/actions/release-version-pr.sh <changesetter binary>
#
# The check expressions are single-quoted on purpose: `check` evals them later.
# shellcheck disable=SC2016
set -uo pipefail

REPO=$(cd "$(dirname "$0")/../.." && pwd)
CLI=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
ROOT=$(mktemp -d "${TMPDIR:-/tmp}/cs-harness.XXXXXX")
STEPS="$ROOT/steps"
mkdir -p "$STEPS"
ruby -ryaml -e '
  steps = YAML.load_file(ARGV[0])["runs"]["steps"]
  %w[version-pr direct-release push-direct].each do |id|
    File.write(File.join(ARGV[1], "#{id}.sh"), steps.find { |s| s["id"] == id }.fetch("run"))
  end' "$REPO/actions/release/action.yml" "$STEPS"
BIN="$ROOT/bin"
mkdir -p "$BIN"
cp "$CLI" "$BIN/changesetter"
export PATH="$BIN:$PATH"
export GIT_CONFIG_COUNT=4
export GIT_CONFIG_KEY_0=user.name GIT_CONFIG_VALUE_0=t
export GIT_CONFIG_KEY_1=user.email GIT_CONFIG_VALUE_1=t@t
export GIT_CONFIG_KEY_2=commit.gpgsign GIT_CONFIG_VALUE_2=false
export GIT_CONFIG_KEY_3=tag.gpgsign GIT_CONFIG_VALUE_3=false
# The runner's own values would point the CLI at this repository's commit, or
# make it skip a pull request run.
unset GITHUB_SHA GITHUB_REPOSITORY GITHUB_API_URL GITHUB_TOKEN GH_TOKEN GITHUB_EVENT_NAME GITHUB_REF

PASS=0; FAIL=0
check() { if eval "$2"; then echo "  ok   $1"; PASS=$((PASS+1)); else echo "  FAIL $1"; FAIL=$((FAIL+1)); fi; }

MOCK=""
stop_mock() { if [ -n "$MOCK" ]; then kill "$MOCK" 2>/dev/null; wait "$MOCK" 2>/dev/null; MOCK=""; fi; }
trap stop_mock EXIT

# start_mock: a mock GitHub API over the current scenario's fixtures ($FX) and origin ($O)
start_mock() {
  stop_mock
  rm -f "$FX/port"
  python3 "$REPO/tests/actions/mock-github.py" "$FX" "$O" &
  MOCK=$!
  for _ in $(seq 50); do [ -f "$FX/port" ] && break; sleep 0.1; done
  API="http://127.0.0.1:$(cat "$FX/port")"
}

# fixtures <name>: a fresh bare origin, clone ($W) and fixture dir ($FX)
fixtures() {
  O="$ROOT/$1-origin.git"; W="$ROOT/$1-work"; FX="$ROOT/$1-fx"
  git init -q --bare -b main "$O"; git clone -q "$O" "$W" 2>/dev/null; mkdir -p "$FX"
  cd "$W" || exit 1
}

# new_repo <name>: single Cargo package at 1.0.0, tagged v1.0.0
new_repo() {
  fixtures "$1"
  printf '[package]\nname = "pkg"\nversion = "1.0.0"\n' > Cargo.toml
  printf '# Changelog\n\n## 1.0.0 - 2026-01-01\n\n- First\n' > CHANGELOG.md
  git add -A; git commit -qm init; git tag -a v1.0.0 -m v1.0.0; git push -q origin main v1.0.0
}

# version_pr_merge <new version> [extra file]: merges a version PR bump with --no-ff, prints merge sha
version_pr_merge() {
  git checkout -qb changesetter/version-packages
  sed -i.bak "s/^version = .*/version = \"$1\"/" Cargo.toml && rm Cargo.toml.bak
  printf '# Changelog\n\n## %s - 2026-02-01\n\n- Notes for %s\n\n## 1.0.0 - 2026-01-01\n\n- First\n' "$1" "$1" > CHANGELOG.md
  git commit -qam "chore: version packages"
  git checkout -q main
  if [ -n "${2:-}" ]; then mkdir -p .changeset; printf -- '---\npkg: patch\n---\n\nLate change.\n' > ".changeset/$2.md"; git add -A; git commit -qm "late changeset"; fi
  git merge -q --no-ff changesetter/version-packages -m "Merge version PR"
  git push -q origin main
  git rev-parse HEAD
}

label_merge() {
  echo "[{\"number\": 5, \"merge_commit_sha\": \"$1\", \"merged_at\": \"2026-02-01T00:00:00Z\", \"head\": {\"ref\": \"changesetter/version-packages\"}, \"labels\": [{\"name\": \"changesetter:version\"}]}]" > "$FX/commit-$1.json"
}

# run_steps <n>: the action's version-PR step on HEAD, outputs in $FX/out-<n>
run_steps() {
  OUT="$FX/out-$1"; : > "$OUT"
  start_mock
  GITHUB_OUTPUT="$OUT" GITHUB_TOKEN=x GITHUB_API_URL="$API" GITHUB_REPOSITORY=o/r \
    GITHUB_SHA="$(git rev-parse HEAD)" GITHUB_REF_NAME="${REF_NAME:-main}" PR_TITLE="Version Packages" \
    GITHUB_RELEASE=true DRAFT=false \
    bash -eo pipefail "$STEPS/version-pr.sh" > "$FX/log-$1" 2>&1 || echo "version-pr failed" >> "$FX/log-$1"
  stop_mock
}
out() { sed -n "s/^$2=//p" "$FX/out-$1" | tail -1; }
remote_tag_at() { git -C "$W" ls-remote "$O" "refs/tags/$1^{}" | cut -f1; }
tag_notes() { git -C "$W" fetch -q --tags origin; git -C "$W" tag -l --format="%(contents)" "$1"; }
created() { if [ -f "$FX/created.log" ]; then wc -l < "$FX/created.log" | tr -d ' '; else echo 0; fi; }

echo "A: HEAD is the version PR merge"
new_repo a; M=$(version_pr_merge 1.1.0); label_merge "$M"
run_steps 1; check "tag v1.1.0 on origin at the merge" '[ "$(remote_tag_at v1.1.0)" = "$M" ]'
check "released=true" '[ "$(out 1 released)" = true ]'
check "releases lists v1.1.0 with its notes" '[ "$(out 1 releases | jq -r ".[0].tag + \" \" + .[0].changelog")" = "v1.1.0 - Notes for 1.1.0" ]'
check "GitHub Release created with title" '[ "$(jq -r .name "$FX/created.log")" = "pkg v1.1.0" ]'
check "tag message is the 1.1.0 section" '[ "$(tag_notes v1.1.0)" = "- Notes for 1.1.0" ]'
check "no version PR without pending changesets" '[ ! -f "$FX/pr-body.md" ] && [ -z "$(out 1 pr-url)" ]'

echo "B: re-run of the same merge"
run_steps 2; check "released=true again, for publish steps a failed run never reached" '[ "$(out 2 released)" = true ] && [ "$(out 2 releases | jq -r ".[0].tag")" = v1.1.0 ]'
check "no second GitHub Release" '[ "$(created)" -eq 1 ]'

echo "C: run for the merge was cancelled, next push recovers"
new_repo c; M=$(version_pr_merge 1.1.0)
echo "[{\"number\": 5, \"merged_at\": \"2026-02-01T00:00:00Z\", \"merge_commit_sha\": \"$M\", \"labels\": [{\"name\": \"changesetter:version\"}]}]" > "$FX/pulls.json"
echo x > other.txt; git add -A; git commit -qm "unrelated"; git push -q origin main
run_steps 1; check "tag v1.1.0 created at the old merge" '[ "$(remote_tag_at v1.1.0)" = "$M" ]'
check "released=true" '[ "$(out 1 released)" = true ]'
check "commit output is the old merge, and it's checked out for publish steps" '[ "$(out 1 commit)" = "$M" ] && [ "$(git rev-parse HEAD)" = "$M" ]'
git checkout -q main
echo "D: later push after a complete release"
echo y > other.txt; git commit -qam "unrelated 2"; git push -q origin main
run_steps 2; check "released=false" '[ "$(out 2 released)" = false ]'
check "still one GitHub Release" '[ "$(created)" -eq 1 ]'

echo "E: version PR merge that also brings in a late changeset"
new_repo e; M=$(version_pr_merge 1.1.0 late); label_merge "$M"
run_steps 1; check "tag v1.1.0 created" '[ "$(remote_tag_at v1.1.0)" = "$M" ]'
check "a version PR for the late changeset" 'grep -q "## pkg 1.1.0 → 1.1.1" "$FX/pr-body.md" && [ "$(out 1 pr-url)" = https://github.test/pull/1 ]'
check "version branch pushed" 'git ls-remote --exit-code "$O" refs/heads/changesetter/version-packages > /dev/null'
check "no checkout change on a normal merge" '[ "$(git rev-parse --abbrev-ref HEAD)" = main ] && [ "$(out 1 commit)" = "$M" ]'
run_steps 2; check "second run with the label already there still opens the PR" '! grep -q "version-pr failed" "$FX/log-2" && [ "$(out 2 pr-url)" = https://github.test/pull/1 ]'

echo "E2: an open version PR is updated and relabelled"
echo '[{"number": 3, "html_url": "https://github.test/pull/3"}]' > "$FX/open.json"
: > "$FX/calls.log"
run_steps 3; check "PATCH and label on PR #3, no new PR" 'grep -q "^PATCH /repos/o/r/pulls/3$" "$FX/calls.log" && grep -q "^POST /repos/o/r/issues/3/labels$" "$FX/calls.log" && ! grep -q "^POST /repos/o/r/pulls$" "$FX/calls.log"'
check "pr-url is the open PR" '[ "$(out 3 pr-url)" = https://github.test/pull/3 ]'

echo "P: a post_bump hook printing to stdout doesn't break the outputs"
new_repo p; printf '[hooks]\npost_bump = ["echo hook says hi"]\n' > changesetter.toml; git add -A; git commit -qm hooks; git push -q origin main
M=$(version_pr_merge 1.1.0 late); label_merge "$M"
run_steps 1; check "released and version PR both reported" '[ "$(out 1 released)" = true ] && [ "$(out 1 pr-url)" = https://github.test/pull/1 ]'
check "hook output is in the log" 'grep -q "hook says hi" "$FX/log-1"'

echo "F: pre-release version"
new_repo f; M=$(version_pr_merge 2.0.0-rc.0); label_merge "$M"
run_steps 1; check "tag v2.0.0-rc.0" '[ "$(remote_tag_at v2.0.0-rc.0)" = "$M" ]'
check "created as a prerelease" '[ "$(jq -r .prerelease "$FX/created.log")" = true ]'

echo "F2: draft releases are found again on the next push"
new_repo f2; M=$(version_pr_merge 1.1.0); label_merge "$M"
run_draft() {
  OUT="$FX/out-$1"; : > "$OUT"; start_mock
  GITHUB_OUTPUT="$OUT" GITHUB_TOKEN=x GITHUB_API_URL="$API" GITHUB_REPOSITORY=o/r \
    GITHUB_SHA="$(git rev-parse HEAD)" GITHUB_REF_NAME=main PR_TITLE="Version Packages" \
    GITHUB_RELEASE=true DRAFT=true \
    bash -eo pipefail "$STEPS/version-pr.sh" > "$FX/log-$1" 2>&1 || echo "version-pr failed" >> "$FX/log-$1"
  stop_mock
}
run_draft 1; check "draft release created" '[ "$(jq -r .draft "$FX/created.log")" = true ] && [ "$(out 1 released)" = true ]'
run_draft 2; check "re-run finds the draft: no second release" '[ "$(created)" -eq 1 ]'

echo "Q: pull request run of a version PR merge with a late changeset"
new_repo q; M=$(version_pr_merge 1.1.0 late); label_merge "$M"
GITHUB_EVENT_NAME=pull_request run_steps 1
check "step succeeds with released=false" '! grep -q "version-pr failed" "$FX/log-1" && [ "$(out 1 released)" = false ]'
check "nothing tagged, no version branch" '[ -z "$(remote_tag_at v1.1.0)" ] && [ -z "$(git ls-remote "$O" refs/heads/changesetter/version-packages)" ]'
echo "Q2: the CLI also refuses a pull request ref"
GITHUB_REF=refs/pull/3/merge run_steps 2
check "nothing tagged" '! grep -q "version-pr failed" "$FX/log-2" && [ -z "$(remote_tag_at v1.1.0)" ] && [ "$(out 2 released)" = false ]'

echo "U: workflow_dispatch on a feature branch with a version PR merge"
new_repo u; M=$(version_pr_merge 1.1.0 late); label_merge "$M"
GITHUB_REF=refs/heads/feature REF_NAME=feature run_steps 1
check "step succeeds with released=false" '! grep -q "version-pr failed" "$FX/log-1" && [ "$(out 1 released)" = false ]'
check "nothing tagged, no version branch" '[ -z "$(remote_tag_at v1.1.0)" ] && [ -z "$(git ls-remote "$O" refs/heads/changesetter/version-packages)" ]'
echo "U2: push to the default branch, base read from origin's HEAD"
GITHUB_REF=refs/heads/main run_steps 2
check "released and version PR opened" '[ "$(out 2 released)" = true ] && [ "$(remote_tag_at v1.1.0)" = "$M" ] && [ "$(out 2 pr-url)" = https://github.test/pull/1 ]'
echo "U3: a release branch names its base"
BASE=feature GITHUB_REF=refs/heads/feature REF_NAME=feature run_steps 3
check "the run for the base branch isn't skipped" '! grep -q "does nothing" "$FX/log-3" && ! grep -q "version-pr failed" "$FX/log-3"'
echo "U4: base written as a full ref"
BASE=refs/heads/feature GITHUB_REF=refs/heads/feature REF_NAME=feature run_steps 4
check "the run for the base branch isn't skipped" '! grep -q "does nothing" "$FX/log-4" && ! grep -q "version-pr failed" "$FX/log-4"'
echo "U5: a push to another branch warns"
GITHUB_EVENT_NAME=push GITHUB_REF=refs/heads/feature REF_NAME=feature run_steps 5
check "the skip is a warning naming the base input" 'grep -q "::warning::Version PR mode runs only for pushes to main" "$FX/log-5" && grep -q "Set the base input" "$FX/log-5"'
echo "U5b: a tag push only notes the skip"
GITHUB_EVENT_NAME=push GITHUB_REF=refs/tags/v9.9.9 REF_NAME=v9.9.9 run_steps 7
check "a notice without the base hint" 'grep -q "::notice::Version PR mode runs only" "$FX/log-7" && ! grep -q "Set the base input" "$FX/log-7"'
echo "U6: origin's HEAD can't be read"
git remote set-url origin "$FX/missing.git"
GITHUB_REF=refs/heads/main run_steps 6
git remote set-url origin "$O"
check "the step fails asking for the base input" 'grep -q "set the base input" "$FX/log-6" && grep -q "version-pr failed" "$FX/log-6"'

echo "G: API failure fails the step"
new_repo g; M=$(version_pr_merge 1.1.0); label_merge "$M"
FAIL_API=1 run_steps 1; check "step failed and nothing tagged" 'grep -q "version-pr failed" "$FX/log-1" && [ -z "$(remote_tag_at v1.1.0)" ]'

echo "H: npm monorepo with a custom tag format, only one package bumped"
fixtures h
printf '{"name":"root","private":true,"workspaces":["packages/*"]}' > package.json
mkdir -p packages/a packages/b
printf '{"name":"@s/a","version":"1.0.0"}' > packages/a/package.json
printf '{"name":"@s/b","version":"2.0.0"}' > packages/b/package.json
printf '[tag]\nformat = "{name}-{version}"\n\n[changelog]\nper_package = true\n' > changesetter.toml
printf '# a\n\n## 1.0.0 - d\n\n- a1\n' > packages/a/CHANGELOG.md
git add -A; git commit -qm init; git push -q origin main
git checkout -qb changesetter/version-packages
printf '{"name":"@s/a","version":"1.1.0"}' > packages/a/package.json
printf '# a\n\n## 1.1.0 - d\n\n- a notes\n\n## 1.0.0 - d\n\n- a1\n' > packages/a/CHANGELOG.md
git commit -qam "chore: version packages"; git checkout -q main; git merge -q --no-ff changesetter/version-packages -m merge; git push -q origin main
M=$(git rev-parse HEAD); label_merge "$M"
run_steps 1; check "only @s/a tagged, custom format" '[ "$(remote_tag_at @s/a-1.1.0)" = "$M" ] && [ -z "$(git ls-remote "$O" "refs/tags/@s/b*")" ]'
check "notes from the per-package changelog" '[ "$(tag_notes @s/a-1.1.0)" = "- a notes" ] && [ "$(jq -r .body "$FX/created.log")" = "- a notes" ]'

echo "H2: [tag] skip leaves a bumped package untagged"
fixtures h2
mkdir -p apps/web packages/ui
printf '{"name":"@s/web","version":"1.0.0"}' > apps/web/package.json
printf '{"name":"@s/ui","version":"0.1.0"}' > packages/ui/package.json
printf '[tag]\nskip = ["packages/*"]\n\n[changelog]\nper_package = true\n' > changesetter.toml
git add -A; git commit -qm init; git push -q origin main
git checkout -qb changesetter/version-packages
printf '{"name":"@s/web","version":"1.0.1"}' > apps/web/package.json
printf '{"name":"@s/ui","version":"0.1.1"}' > packages/ui/package.json
git commit -qam "chore: version packages"; git checkout -q main; git merge -q --no-ff changesetter/version-packages -m merge; git push -q origin main
M=$(git rev-parse HEAD); label_merge "$M"
run_steps 1; check "only @s/web tagged" '[ "$(remote_tag_at @s/web@v1.0.1)" = "$M" ] && [ -z "$(git ls-remote "$O" "refs/tags/@s/ui*")" ]'
check "no release for the skipped package" '[ "$(created)" -eq 1 ]'

echo "I: [release] tag_annotated = false gives a lightweight tag"
new_repo i; printf '[release]\ntag_annotated = false\n' > changesetter.toml; git add -A; git commit -qm config; git push -q origin main
M=$(version_pr_merge 1.1.0); label_merge "$M"
run_steps 1; check "v1.1.0 is lightweight at the merge" '[ "$(git -C "$W" ls-remote "$O" refs/tags/v1.1.0 | cut -f1)" = "$M" ] && [ -z "$(remote_tag_at v1.1.0)" ]'

echo "J: version PR preview shows notes folded in from Unreleased"
new_repo j
mkdir -p .changeset
printf -- '---\npkg: none\n---\n\n#### CI tweak\n' > .changeset/ci.md
git add -A; git commit -qm ci; changesetter version --no-commit > /dev/null 2>&1; git add -A; git commit -qm "unreleased notes"
printf -- '---\npkg: patch\n---\n\n#### Fix\n' > .changeset/fix.md
git add -A; git commit -qm fix; git push -q origin main
run_steps 1
check "step ran" '! grep -q "version-pr failed" "$FX/log-1"'
check "preview has the release and the folded note" 'grep -qx "## pkg 1.0.0 → 1.0.1" "$FX/pr-body.md" && grep -qx "#### Fix" "$FX/pr-body.md" && grep -qx "#### CI tweak" "$FX/pr-body.md"'
check "preview leaves out older versions" '! grep -qx -- "- First" "$FX/pr-body.md"'
check "main is untouched and checked out" '[ "$(git rev-parse --abbrev-ref HEAD)" = main ] && [ -z "$(git status --porcelain)" ]'

echo "K: version PR preview on a first release"
new_repo k; git rm -q CHANGELOG.md; git commit -qm "no changelog"
mkdir -p .changeset; printf -- '---\npkg: minor\n---\n\n#### First feature\n' > .changeset/feat.md
git add -A; git commit -qm feat; git push -q origin main
run_steps 1
check "preview has the new changelog's section" 'grep -qx "## pkg 1.0.0 → 1.1.0" "$FX/pr-body.md" && grep -qx "#### First feature" "$FX/pr-body.md"'

echo "L: version PR preview with only none-bump notes"
new_repo l; mkdir -p .changeset; printf -- '---\npkg: none\n---\n\n#### Docs\n' > .changeset/docs.md
git add -A; git commit -qm docs; git push -q origin main
run_steps 1
check "preview lists the unversioned note" 'grep -qx "## Not versioned" "$FX/pr-body.md" && grep -qx -- "- Docs" "$FX/pr-body.md"'

echo "N: version PR for a release with an empty name"
# A Cargo workspace root versioned through [workspace.package] has no name.
fixtures n
printf '[workspace]\nmembers = ["crates/a"]\n\n[workspace.package]\nversion = "0.0.0"\n' > Cargo.toml
mkdir -p crates/a .changeset; printf '[package]\nname = "a"\nversion.workspace = true\n' > crates/a/Cargo.toml
printf -- '---\ndefault: minor\n---\n\n#### Workspace feature\n' > .changeset/feat.md
git add -A; git commit -qm init; git push -q origin main
check "status reports an empty release name" '[ "$(changesetter status --output json | jq -r ".releases[0].name")" = "" ]'
run_steps 1
check "step ran" '! grep -q "version-pr failed" "$FX/log-1"'
check "heading is the bare version change" 'grep -qx "## 0.0.0 → 0.1.0" "$FX/pr-body.md"'
check "preview has the section text" 'grep -qx "#### Workspace feature" "$FX/pr-body.md"'
git fetch -q origin changesetter/version-packages
git merge -q --no-ff FETCH_HEAD -m "Merge version PR"; git push -q origin main
M=$(git rev-parse HEAD); label_merge "$M"
run_steps 2
check "tag v0.1.0 on origin at the merge" '[ "$(remote_tag_at v0.1.0)" = "$M" ]'
check "GitHub Release titled with the bare version" '[ "$(jq -r .name "$FX/created.log")" = "v0.1.0" ]'

echo "O: direct release push after the branch moved"
new_repo o
mkdir -p .changeset; printf -- '---\npkg: patch\n---\n\nFix.\n' > .changeset/fix.md
git add -A; git commit -qm "add changeset"; git push -q origin main
changesetter release > "$FX/log-release" 2>&1
OTHER="$ROOT/o-other"; git clone -q "$O" "$OTHER" 2>/dev/null
git -C "$OTHER" commit -q --allow-empty -m "merged meanwhile"; git -C "$OTHER" push -q origin main
check "release made the tag locally" 'git rev-parse -q --verify refs/tags/v1.0.1 >/dev/null'
GITHUB_REF_NAME=main bash -eo pipefail "$STEPS/push-direct.sh" > "$FX/log-push" 2>&1 || echo "push-direct failed" >> "$FX/log-push"
check "push fails" 'grep -q "push-direct failed" "$FX/log-push"'
check "tag v1.0.1 not on origin" '[ -z "$(remote_tag_at v1.0.1)" ]'

# run_direct <n> <sha>: the action's direct-release step for a push of <sha>, outputs in $FX/out-<n>
run_direct() {
  OUT="$FX/out-$1"; : > "$OUT"
  GITHUB_OUTPUT="$OUT" GITHUB_REF=refs/heads/main GITHUB_REF_NAME=main GITHUB_SHA="$2" \
    bash -eo pipefail "$STEPS/direct-release.sh" > "$FX/log-$1" 2>&1 || echo "direct-release failed" >> "$FX/log-$1"
}
push_direct() {
  RELEASES="$(out "$1" releases)" GITHUB_REF_NAME=main \
    bash -eo pipefail "$STEPS/push-direct.sh" > "$FX/log-push-$1" 2>&1 || echo "push-direct failed" >> "$FX/log-push-$1"
}
add_fix_changeset() {
  mkdir -p .changeset; printf -- '---\npkg: patch\n---\n\nFix.\n' > .changeset/fix.md
  git add -A; git commit -qm "add changeset"; git push -q origin main
}

echo "S: direct release with a local tag a rejected push left behind"
new_repo s; add_fix_changeset; SHA=$(git rev-parse HEAD)
git tag v1.0.1 HEAD~1
run_direct 1 "$SHA"
check "release succeeds" '! grep -q "direct-release failed" "$FX/log-1"'
check "released=true" '[ "$(out 1 released)" = true ]'
push_direct 1
check "tag v1.0.1 on origin at the release commit" '[ "$(remote_tag_at v1.0.1)" = "$(git rev-parse HEAD)" ]'

echo "T: direct release job re-run after its push landed"
new_repo t; add_fix_changeset; SHA=$(git rev-parse HEAD)
run_direct 1 "$SHA"; push_direct 1
export RELEASED; RELEASED=$(git rev-parse HEAD)
check "run 1 pushed the release" '[ "$(remote_tag_at v1.0.1)" = "$RELEASED" ] && ! grep -q failed "$FX/log-push-1"'
# Thousands of tags listed after the release's: a check that stops reading
# ls-remote early kills it with SIGPIPE, which pipefail turns into "no tag".
for i in $(seq 1 3000); do echo "create refs/tags/zz-old@v0.0.$i $SHA"; done | git -C "$O" update-ref --stdin
# A re-run checks out the same commit, as actions/checkout does: shallow, no tags.
RR="$ROOT/t-rerun"; git init -q "$RR"; cd "$RR" || exit 1
git remote add origin "file://$O"
git fetch -q --depth=1 --no-tags origin "+$SHA:refs/remotes/origin/main"; git checkout -q -B main "$SHA"
run_direct 2 "$SHA"
check "re-run succeeds" '! grep -q "direct-release failed" "$FX/log-2"'
check "re-run reports the landed release" '[ "$(out 2 released)" = true ] && [ "$(out 2 releases | jq -c "map([.tag, .changelog])")" = "$(out 1 releases | jq -c "map([.tag, .changelog])")" ]'
check "nothing to push, and the release commit is checked out" '[ "$(out 2 committed)" = false ] && [ "$(git rev-parse HEAD)" = "$RELEASED" ]'
RF="$ROOT/t-rerun-full"; git clone -q "$O" "$RF" 2>/dev/null; cd "$RF" || exit 1; git checkout -q -B main "$SHA"
run_direct 3 "$SHA"
check "re-run with full history and tags reports it too" '[ "$(out 3 released)" = true ] && [ "$(out 3 committed)" = false ]'

echo
echo "passed $PASS, failed $FAIL (logs in $ROOT)"
[ "$FAIL" -eq 0 ]
