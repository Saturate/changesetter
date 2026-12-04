---
changesetter: minor
---

The version PR description is written from a template, set under `[version_pr]` in `changesetter.toml`. `preset = "table"` lists every package in a table with its version and pull requests, then the changelog entries; when the description is over the forge's limit (4000 characters on Azure DevOps) only the entries are dropped, so every package stays visible unless the table alone is over the limit. `preset = "sections"` is the layout so far and stays the default. `template` or `template_file` takes a minijinja template of your own, and `changesetter version-pr --provider azure --print-context` prints what it sees, with no token needed.

`priority` takes globs over package names or paths and keeps the details of earlier groups longest when entries are dropped; `concise` lists matching packages without details. A template that fails to render fails `version-pr` before the version branch is pushed or the version PR is touched. When the description is too long, only package sections are dropped now, and the "Dependency updates only" and "Not versioned" lists stay. When those lists alone are over the limit, the description is cut at the end of a line with a note saying it was truncated.

On GitLab and Azure DevOps, changelog entries link their pull request as `[!42](…)` instead of `[#42](…)`, since `#42` is an issue or work item there.
