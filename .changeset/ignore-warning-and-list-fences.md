---
changesetter: patch
---

`check` warns about each `ignore` entry that matches no package, and fails on it with `--strict`. `ignore` takes package names, so a path or a typo used to ignore nothing without saying so, and the package was still versioned and released. When the entry is a package's directory, the warning names that package. The README and the full configuration example had `ignore` below a `[table]` header, where TOML reads it as part of that table; both now put it at the top.

Code fences inside list items are found by their indent from the item's text, so a fence indented with a tab or 4 spaces under `- ` no longer gets issue links inserted or headings rewritten.
