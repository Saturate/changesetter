---
changesetter: patch
type: fix
---

On Azure DevOps, `version-pr` finds the open version PR by its target branch as well as its source branch, so a pipeline with another `--base` no longer updates a version PR into a different branch.
