---
"changesetter-release-task": patch
"changesetter-check-task": patch
"changesetter-azure-pipelines": patch
type: fix
---

In version PR mode, the Azure release task no longer sets `released` to `true` on every push after a version PR has merged, which ran publish steps again. When a push finishes an earlier release, the task checks out that release's commit first. The packaged extension and its tasks now carry their released versions, which had stayed at 0.1.x.
