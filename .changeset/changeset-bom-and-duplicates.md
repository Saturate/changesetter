---
changesetter: patch
type: fix
---

A changeset saved with a UTF-8 byte order mark is read instead of failing with "missing opening ---", and one that lists a package twice is refused instead of using the last line
