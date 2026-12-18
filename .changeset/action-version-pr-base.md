---
changesetter: patch
type: fix
---

The release action's version-PR mode takes a `base` input, the repository's default branch unless set, and does nothing on runs for any other branch, such as a `workflow_dispatch` on a feature branch or a merge queue run. A workflow that releases from another branch, such as a release branch, must now set `base` to it.
