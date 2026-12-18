#!/usr/bin/env bash
# Prints the body of one version's section in a changelog: everything after
# its "## <version>" heading up to the next version's heading, without leading
# blank lines. Usage: release-notes.sh <version> [changelog]
set -euo pipefail

version="$1"
changelog="${2:-CHANGELOG.md}"
[ -f "$changelog" ] || exit 0

# A version heading is "## <versions> - <date>", where a monorepo release
# lists several versions comma-separated. Each is compared as plain text
# rather than a regex: the dots would match any character, and 1.0.1 must not
# match a 1.0.10 heading. Changeset bodies are copied in verbatim and may have
# "## " headings of their own ("## 2FA support"), so only a semver-looking
# heading counts as a version heading. Other headings end a section too, so
# notes never run to the end of the file: "## Unreleased" (none-bump entries
# no release has picked up yet, never a version), versions in other tools'
# spellings ("## [1.0.0]", "## v1.0.0", "## [v1.0.0]") and Keep a
# Changelog's trailing "[1.0.0]: https://..." link references. Only version
# and Unreleased labels count, since changeset bodies may use reference links
# of their own. Same rule as the Rust side.
#
# Lines are read one at a time with no code-fence state, so this is linear
# and reads every changelog the same way. changesetter demotes the headings
# in the bodies it writes, so only a "## " line inside a code block in a
# changeset body can end a section early, and `changesetter add`/`status`
# warn about those.
#
# Other tools write some releases at level 1 or 3, like standard-version's
# patch releases ("### [1.0.1](...) (2024-01-02)"), and those end a section
# too. Changeset body headings are written at level 4 and below, but a body
# heading at these levels could be anything, so the whole line must be a
# release: a version list, bare or in brackets with an optional link, then
# optionally a date in parentheses or after " - ".
awk -v version="$version" '
  BEGIN {
    v = "[vV]?[0-9]+[.][0-9]+[.][0-9]+[-+.0-9A-Za-z]*"
    vlist = v "(, " v ")*"
    other_level = "^(#|###) (\\[" vlist "\\](\\([^)]*\\))?|" vlist ")( \\([0-9][^)]*\\)| - [0-9].*)?$"
  }
  { sub(/[ \t\r]+$/, "") }
  /^## (Unreleased|\[Unreleased\])$/ || /^## (\[[vV]?|[vV])[0-9]+\.[0-9]+\.[0-9]+/ || /^\[(Unreleased|[vV]?[0-9]+\.[0-9]+\.[0-9]+[^]]*)\]: / || $0 ~ other_level {
    if (found) exit
    next
  }
  /^## [0-9]+\.[0-9]+\.[0-9]+/ {
    # The section ends at the next version heading, even a duplicate of ours.
    if (found) exit
    list = substr($0, 4)
    sub(/ - .*$/, "", list)
    n = split(list, versions, ", ")
    for (i = 1; i <= n; i++) if (versions[i] == version) found = 1
    next
  }
  found && (started || NF) { started = 1; print }
' "$changelog"
