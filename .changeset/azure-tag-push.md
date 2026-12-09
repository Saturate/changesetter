---
changesetter: patch
type: fix
---

`tag --push` and `version-pr` push tags to Azure Repos again: Azure Repos has no atomic push, so the tags now go in a plain push there
