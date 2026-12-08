---
changesetter: minor
---

Version PR templates get the same entry fields as changelog templates: `text`, `body`, `bump`, `group`, `pr_url`, `commit_url`, `author` and `inherited_from`, next to `summary`, `kind`, `scope`, `pr`, `commit` and `generated`. Two more say what changesetter would leave out: `dependency_list` for the "Updated dependencies" entry, and `skip` for an entry a `skip` group hides. Each details section also gets `entries`: every package's entries in it, each changeset once and without the dependency lists, so a template can write the section from them instead of the finished `body` without losing a pull request that only one of the packages has. Each package's own bump and dependency list stay in `releases[].entries`. The `linkify` filter works in version PR templates too. changesetter still decides which packages share a section and which sections are dropped to fit the limit.
