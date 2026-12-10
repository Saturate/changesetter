---
changesetter: patch
type: fix
---

`version-pr` opens the version PR after `pre exit` even when no changeset is pending, so the packages left on a pre-release get their stable release.
