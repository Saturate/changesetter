---
changesetter-release-task: patch
changesetter-azure-pipelines: patch
type: fix
---

In version PR mode, the release task's version PR targets the branch being built instead of always `main`, and a new `base` input names another branch.
