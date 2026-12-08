# SOCode

SOCode is a native Rust + GPUI app (`crates/socode-gpui/`, shared services in
`crates/socode-core/`, Chromium in `crates/socode-cef/`, browser logic in
`crates/socode-browser/` and `crates/socode-ai/`). It began as a fork of
MonoCode and goes its own way now: there is no web frontend. Releases are
built with `scripts/release-macos.sh` and the app updates itself with Sparkle
(`docs/native/release.md`).

## Names

What people see is "SOCode". The bundle identifier is `dev.socode.desktop`
(helpers `dev.socode.desktop.helper`), the keychain services are
`dev.socode.desktop.plugins`, `dev.socode.desktop.browser-passwords` and
`dev.socode.desktop.db`, and the data directories are "SOCode" and "SOCode
Development". They replaced `dev.usemono.gpui`, `dev.usemono.gpui.*`,
`com.monocode.db`, "com.monocode.desktop" and "Monocode Development" on
2026-12-06; the app moves the old directories and keychain items once at
startup (`crates/socode-core/src/app_dirs.rs`). Release builds keep all
their files in "SOCode" and development builds in "SOCode Development"; the
first release run copies the files older release builds kept in the
development directory.

On 2026-12-08 the agents' MCP servers became `socode_browser`, `socode_code`,
`socode_db`, `socode_plugins`, `socode_visual` and `socode_app` (were
`monocode_*`; transcripts still recognize the old names), Chromium's Safe
Storage keychain item moved to the account "SOCode" (was "Monocode"), and the
bundle's data mode became `SOCodeDataMode` = `installed-data` (was
`MonocodeDataMode` = `monocode-data`). The database became `socode.db` (was
`monocode.db`; the app renames it with its companions at startup and leaves
`monocode.db.threads` as a link, since conversations store absolute paths
into it). In projects, settings go to `.socode/`
and worktree setup to `socode.yaml`; the old `.monocode/` and
`monocode.yaml` are still read and never moved
(`crates/socode-core/src/project_files.rs`).

Environment variables are `SOCODE_*` (were `MONOCODE_*`; `main` turns an
old name into the new one before anything reads it, `app_env.rs`). Read only
`SOCODE_*` names in code; set the old name as well only for what other
programs read (setup scripts, plugins).

The crates, binaries and their folders became `socode-gpui`, `socode-core`,
`socode-cef`, `socode-cef-helper` and `socode-pty-exec` (were `monocode-*`)
on 2026-12-08; the app's commands in older conversations still read as app
calls under the old executable name. Do not rename any of the names above
without a migration.

## Language

English only, everywhere in the repository, with no exceptions: code,
identifiers, comments, user-facing strings, commit messages, docs and test
data. Never write any other language, not even a word or an alias (no
Turkish keywords, units or tags). Non-ASCII characters may appear only as
test fixtures that exercise encoding (`ş` as a two-byte, one-UTF-16-unit
letter, for example), never as words or sentences.

This rule covers what is written into the repository, not the conversation:
always reply in chat in the language the user writes in.

## Build

`scripts/build.sh` builds the app and, on macOS, `SOCode.app`;
`scripts/dev.sh` runs it with a separate development database. Both need only
Rust. The workspace is formatted and CI checks it: run `cargo fmt
--manifest-path crates/socode-gpui/Cargo.toml --all` before committing.

## Database

Every change to the database schema raises `SCHEMA_REVISION`
(`crates/socode-core/src/store/backup.rs`), so the next release backs the
database up before migrating it.

## Embedded TypeScript

The editor runs TypeScript from `scripts/native-editor/src/` as an embedded
bundle for languages without a Tree-sitter grammar in
`crates/socode-gpui/src/editor_syntax.rs`, and the settings arcade comes from
`scripts/native-settings/src/`. After changing either, run `npm run build` in
`scripts/native-editor` and commit the bundles under
`crates/socode-gpui/assets/`, or the app will not see the change.

## UI rules

Every icon-only button has a tooltip naming its action (`theme::icon_button`
and friends add one from their label; custom icon buttons call
`.tooltip(theme::tip(...))`).
