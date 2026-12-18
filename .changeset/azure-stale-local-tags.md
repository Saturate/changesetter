---
changesetter-release-task: patch
changesetter-azure-pipelines: patch
type: fix
---

The release task's direct mode deletes local tags origin doesn't have before releasing, so a tag left on a self-hosted agent by a run whose push failed no longer blocks every later release
