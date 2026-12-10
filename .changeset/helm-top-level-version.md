---
changesetter: patch
type: fix
---

A Helm release bumps the chart's own `version:` instead of the first `version:` in the file, which could be a dependency's, and keeps its quotes, comment and line ending
