---
changesetter: patch
type: fix
---

`release` commits and tags on a CI agent with no git identity, and a failed release commit (a signing key that is missing, a failing pre-commit hook) puts the changesets back, so rerunning releases them
