---
changesetter: patch
---

`release` checks the tags it will create before it bumps, commits or deletes anything, also with `--dry-run` and `--no-commit`. A tag that already exists or is blocked by one (`ui` blocks `ui/v1.0.1`), two releases that format to the same tag name, or a name git rejects (such as a Godot project name with a space) used to fail after the version commit, with some tags created and the changesets already consumed, so a rerun reported nothing to release. If tagging still fails after the commit, the error lists the missing tags and points at `changesetter tag --since HEAD^`, and a later `release` warns when the last commit bumped versions that have no local tag.

The GitHub Action and the Azure DevOps task push the release commit with its tags named in one atomic push. `--follow-tags` skipped a tag the remote already had, so a checkout without tags could push the release commit with one package's tag missing. Both now also push a commit that releases nothing, from a `none`-only or empty changeset, and refuse to release on a run that isn't for a branch. The Azure task fails when `release` fails, instead of reporting nothing to release.

The release commit now includes the bumped `project.godot`, which it used to leave uncommitted. Lightweight tags (`tag_annotated = false`) are created with `--no-sign`, so `tag.gpgSign` in the git config no longer makes them fail.
