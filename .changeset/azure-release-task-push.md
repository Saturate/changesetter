---
changesetter-release-task: patch
changesetter-azure-pipelines: patch
type: fix
---

The release task pushes to Azure Repos again: Azure Repos has no atomic push, so the task checks origin for the tags, then pushes the release commit, then its tags
