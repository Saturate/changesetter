---
changesetter: patch
type: fix
---

Packages sharing a name are reported with a warning naming every manifest, and fail detection when a pending changeset, a group or a dependency uses the name, instead of the bump silently going to whichever was found first
