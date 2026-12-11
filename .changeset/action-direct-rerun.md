---
changesetter: patch
type: fix
---

The release action's direct mode deletes local tags origin doesn't have before releasing, and a re-run after its push landed reports the landed release instead of failing, so the GitHub Releases and publish steps run. `tag --output json` lists each tag's changelog section
