---
changesetter: patch
type: fix
---

`version-pr` retries a request the Azure DevOps or GitHub API throttles with HTTP 429, twice at most, after the wait its `Retry-After` header names (capped at 60 seconds), instead of failing the build on the first one.
