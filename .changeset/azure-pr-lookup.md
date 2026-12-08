---
changesetter: minor
---

On Azure DevOps, `version-pr` asks the API which completed pull request was merged as a changeset's commit when the commit message names none, as a squash merge with a custom message does. The version PR table and templates, and changelogs with `links`, then show that pull request. A failed lookup only warns, and `--print-context` and a local `version` still read pull requests from commit messages alone.
