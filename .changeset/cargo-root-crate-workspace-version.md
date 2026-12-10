---
changesetter: patch
type: fix
---

A root crate with `version.workspace = true` is released under its own name, with its version written to `[workspace.package]`; a member listed under `[[package]]` that inherits the workspace version is refused with an error instead of being dropped silently
