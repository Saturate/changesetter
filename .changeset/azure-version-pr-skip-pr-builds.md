---
changesetter-release-task: patch
changesetter-azure-pipelines: patch
type: fix
---

The release task's version-PR mode does nothing on a pull request validation build or a build of a branch other than main, which `pr: none` doesn't prevent when a branch policy queues the build
