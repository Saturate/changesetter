---
changesetter: patch
type: fix
---

On Azure DevOps, a build service that may not create the `changesetter:version` tag no longer fails to open the version PR: the tag is added after the PR is created, and a refusal only warns.
