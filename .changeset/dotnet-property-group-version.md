---
changesetter: patch
type: fix
---

.NET projects read and write `<Version>` only inside a `<PropertyGroup>` and outside XML comments, and a project without `<AssemblyName>` takes its name from `<PackageId>` before the file name
