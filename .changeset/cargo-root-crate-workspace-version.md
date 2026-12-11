---
changesetter: patch
type: fix
---

A root crate with `version.workspace = true` is released under its own name, with its version written to `[workspace.package]`, and ranges pinning the member crates that share that version move with it. A repo whose only package was a member crate now has two, so its tags become `name@vX.Y.Z`; add the root crate to `ignore` to keep `vX.Y.Z`. A member listed under `[[package]]` that inherits the workspace version is refused with an error instead of being dropped silently
