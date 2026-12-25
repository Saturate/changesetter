---
changesetter: minor
type: feat
---

Version Go modules and plain `VERSION` files. A Go module is detected when a `VERSION` file sits next to its `go.mod`, and gets the tags Go expects: `v1.2.3` at the repo root, `sub/dir/v1.2.3` below it. `release` and `status` warn when the module path doesn't match the new major version. For anything without a manifest, such as a Docker image, list its `VERSION` file under `[[package]]` with `type = "version-file"`.

A repo that already commits a `VERSION` file next to a `go.mod` now has one more package. If it had exactly one before, that package's tags change from `v{version}` to `{name}@v{version}`, and `default` in a changeset no longer names it. When both are in one directory, `check` can ask for a changeset that names the module. Add the module to `ignore` to keep everything as it was. If the module shares its name with another package, first give it a different one under `[[package]]` and ignore that one, since ignoring the shared name excludes both.
