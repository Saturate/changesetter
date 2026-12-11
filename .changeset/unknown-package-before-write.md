---
changesetter: patch
type: fix
---

`version`, `release` and `status` stop on a changeset or group naming an unknown package before any manifest is written, with the error `check` gives, instead of bumping the other packages first and planning the unknown one from `0.0.0`
