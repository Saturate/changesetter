---
changesetter: minor
type: feat
---

`[changelog] include_dependencies = true` writes the changesets behind a dependency cascade into the dependent's changelog, named after the package they came from, instead of a list of bumped versions; a `[[changelog.groups]]` entry with `from` puts them under a heading of their own

The cascade is followed through every package in between, cascade-only packages add nothing of their own, and a changeset naming both packages appears once. Groups that only have `from` leave the package's own entries ungrouped. The version PR description follows the same layout, and packages with identical changelog text now share one section there.
