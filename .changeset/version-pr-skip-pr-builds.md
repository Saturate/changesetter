---
changesetter: patch
type: fix
---

`version-pr` and the release action's version-PR mode do nothing on a pull request build, or a build of a branch other than the one the version PR targets, instead of tagging and pushing the pull request's unmerged changesets into the version PR
