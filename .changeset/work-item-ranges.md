---
changesetter: patch
type: fix
---

A range of work items like `AB#18-AB#19` links and counts both, not just the first. `AB#0`, and a number too large for a 64-bit integer, are no longer linked, so the links and the work items `version-pr` reads from text agree.
