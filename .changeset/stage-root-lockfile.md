---
changesetter: patch
type: fix
---

`release` commits a workspace lockfile that a `post_bump` hook updated when the released packages are in subfolders. Before, a root `Cargo.lock` or `pnpm-lock.yaml` was left modified and the tagged commit had the old one.
