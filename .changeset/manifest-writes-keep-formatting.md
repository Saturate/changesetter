---
changesetter: patch
type: fix
---

Version writes keep the rest of the manifest as it was: a comment after the version in `Cargo.toml` and `pyproject.toml`, Windows line endings in both and in `package.json`, and escapes such as `é` in `package.json`
