---
changesetter: patch
type: fix
---

A release moves the version ranges dependents declare for the packages it bumps, keeping the operator and any `workspace:` prefix, so a major bump no longer leaves a release commit that fails `cargo build` or `pnpm install`. A bump that leaves a range always updates the dependent, and `update_internal_dependencies = "minor"` now skips patches that stay in range instead of working like `"patch"`
