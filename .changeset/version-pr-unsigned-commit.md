---
changesetter: patch
type: fix
---

`version-pr` no longer fails on an agent that signs every commit but has no signing key: the throwaway version commit is never signed
