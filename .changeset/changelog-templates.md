---
changesetter: minor
---

The text under each new version heading in a changelog can be written from a minijinja template, set with `template` or `template_file` under `[changelog]`. The template gets the release (with its tag and the previous one, for compare links), each entry with its summary, type, scope, pull request, commit and author, and the entries per group in the configured order; `pr_ref`, `linkify` and `upper_first` are there as filters. changesetter keeps writing the version heading and the none-bump section, so tag messages, GitHub releases and the version PR show the same text. A template that fails, or that writes a line which would end the version's section when release notes are read back, fails the run before any file is written. Without a template, changelogs are written as before.
