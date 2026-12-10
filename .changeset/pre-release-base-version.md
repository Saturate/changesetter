---
changesetter: patch
type: fix
---

A release in pre mode keeps the version a pre-release leads up to, so two patches give `1.0.1-beta.0` and `1.0.1-beta.1` rather than `1.0.2-beta.1`, and leaving pre mode or bumping a pre-release releases it (`2.0.0-rc.1` plus a patch is `2.0.0`)
