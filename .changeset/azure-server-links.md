---
changesetter: patch
type: fix
---

Changelog links work for repositories on Azure DevOps Server: any remote with `/_git/` in its path is read as Azure DevOps, so pull requests link to `…/_git/{repo}/pullrequest/12` and work items to `{collection}/_workitems/edit/77` instead of GitHub-style `/pull/12` and `/issues/77`. Server URLs with a port work too.
