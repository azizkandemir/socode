# Release notes

One file per version, `whats-new/<version>.md` (for example `0.2.0.md`),
written by the maintainer for each release. The same file
feeds three places:

- **The app.** The build embeds every version's file (all `*.md` here
  except this README; `crates/monocode-core/build.rs`). On the first launch
  after an update it opens its "What's New" tab once: "What's new in X" with
  the date, the highlights and the body on top, then the older versions'
  notes, newest first. Help > What's New opens it again. A fresh install
  opens nothing, and neither does a version without a file.
- **The update card and the appcast.** Release CI writes the highlights into
  the appcast item's `<description>` (docs/native/release.md, "Release
  notes"), so the card shows them without another request.
- **The GitHub release**, above the generated notes.

## Format

```markdown
---
title: SOCode 0.2.0
date: 2026-12-20
highlights:
  - Updates arrive in a card on the right
  - Search opens in half the time
  - The database is backed up before it is upgraded
critical: false
---

## Updates

The longer text: anything Markdown can say, read offline in the app.
```

- `title`: shown as "What's new in <title>", and as the heading of the
  version's section once a newer version is out; the version when left out.
- `date`: the release date, shown under the title.
- `highlights`: at most three short lines (plain text, no Markdown) for the
  update card and the appcast. Release CI rejects a fourth.
- `critical`: `true` makes the update one the user cannot postpone. Leave it
  out otherwise.
- The body: everything after the closing `---`.

Check a file before tagging:

```sh
cargo run --manifest-path crates/monocode-gpui/Cargo.toml -p monocode-core \
  --bin socode-whats-new -- check whats-new/0.2.0.md
```
