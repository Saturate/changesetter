---
changesetter: patch
type: fix
---

`release` no longer tags an old version, and `version` no longer commits one, when git didn't stage the new version. That happened when a package's configured `path` has other upper and lower case than the directory in git, or when its manifest is a symlink to another file in the repo. The check covered Go modules and `VERSION` files, and now covers every package type. A manifest that git ignores, or that a symlink places outside the repo, is refused before anything is written.
