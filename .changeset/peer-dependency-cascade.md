---
changesetter: patch
type: fix
---

`peerDependencies` and `optionalDependencies` take part in dependency cascades like `dependencies`, and a peer dependency's minor or major bump gives its dependent a major bump, as in changesets
