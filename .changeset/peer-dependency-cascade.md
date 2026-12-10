---
changesetter: patch
type: fix
---

`peerDependencies` and `optionalDependencies` take part in dependency cascades like `dependencies`, while a `devDependencies` or Cargo `[dev-dependencies]` entry only has its range moved and no longer releases the dependent
