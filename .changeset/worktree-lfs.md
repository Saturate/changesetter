---
changesetter: patch
type: fix
---

The throwaway checkouts `tag`, `status` and `version-pr` make no longer download Git LFS files, so a CI checkout without LFS credentials or quota works
