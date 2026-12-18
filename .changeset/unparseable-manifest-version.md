---
changesetter: patch
type: fix
---

A manifest with a version that isn't semver, such as `0.1`, `1.0.0+build` or `1.0.0rc1`, no longer stops every command: auto-detection skips it with a warning naming the file, or quietly when its package is in `ignore`, and only a `[[package]]` entry fails on it
