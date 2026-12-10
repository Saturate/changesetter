---
changesetter: patch
type: fix
---

A new changelog section goes above the newest version even when that version's heading is `### [1.0.1]`, as standard-version writes patch releases, and `pre.json` ends with a newline
