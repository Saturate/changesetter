---
changesetter: patch
---

The version PR description leaves out each package's "Updated dependencies" list; the changelogs keep it. The description already shows every new version, and the list kept apart packages whose own entries are the same, so one changeset naming a package and its dependent showed its text twice. Those packages now share one section. In a version PR template, `details[].body` is the text without the list, and `releases[].changelog` still has it.
