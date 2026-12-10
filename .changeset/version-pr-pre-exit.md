---
changesetter: patch
type: fix
---

`version-pr` opens the version PR after `pre exit` even when no changeset is pending, so the packages left on a pre-release get their stable release. When nothing is left on a pre-release, `version` still ends pre mode by removing `pre.json`, so the same empty exit isn't planned again on every run.
