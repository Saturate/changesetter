---
changesetter: minor
---

On Azure DevOps, `version-pr` finishes the release of a version PR merge whose build was cancelled or failed: when the commit being built isn't a version PR merge, it takes the newest completed version PR into `--base` whose merge commit is in that commit's history, and creates the tags it's missing. Before, those versions stayed untagged.
