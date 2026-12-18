---
changesetter: patch
type: fix
---

`version-pr --provider azure` works with a personal access token in `SYSTEM_ACCESSTOKEN`: it's sent as Basic auth, which Azure DevOps requires for one, instead of as a bearer token. The pipeline's own access token is still sent as a bearer token.
