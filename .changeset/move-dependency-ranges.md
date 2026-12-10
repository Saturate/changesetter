---
changesetter: patch
type: fix
---

A release moves the version ranges dependents declare for the packages it bumps, keeping the operator and any `workspace:` prefix and moving both ends of a bounded range, so a major bump no longer leaves a release commit that fails `cargo build` or `pnpm install`. A bump that leaves a range always releases the dependent, `workspace:*` and its `^`/`~` forms count as the range they publish as, and `update_internal_dependencies = "minor"` now skips patches that stay in range instead of working like `"patch"`
