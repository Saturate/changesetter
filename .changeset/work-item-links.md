---
changesetter: minor
---

Entries in a grouped changelog with `links = true` list the work items their pull request belongs to, after the pull request: `([!31](…), [AB#1234](…), [63c42f2](…))`. They come from `AB#1234` in the commit that added the changeset or the merge that names its pull request, and from the `Related work items:` line Azure DevOps writes into merge messages. On Azure DevOps, `version-pr` also asks the API for the work items linked to each pull request and the `AB#1234`s its description names. On Azure DevOps, `#1234` and `AB#1234` in entries now link to the work item; a `#` entry in `[[changelog.issue_links]]` keeps `#1234` pointing elsewhere. Templates get `work_items` on each entry, with `id` and `url`, and `--output json` lists them as `work_items`.
