---
changesetter: patch
type: fix
---

A dependency only cascades from a package of the same ecosystem, so an npm dependency named like a crate in the repo no longer bumps the npm package when the crate is released
