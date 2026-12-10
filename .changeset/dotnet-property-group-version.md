---
changesetter: patch
type: fix
---

.NET projects read and write `<Version>` only inside a `<PropertyGroup>` and outside XML comments, and take the package name from `<PackageId>` before `<AssemblyName>`
