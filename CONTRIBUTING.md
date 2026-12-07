# Contributing

Thanks for helping with SOCode. Bug reports, fixes and tests are the most
welcome kind of contribution. The project is young and the maintainers are
few, so small, focused pull requests land much faster than large ones.

## Before you start

- **Questions and ideas** go to [Discussions](https://github.com/socodehq/socode/discussions).
- **Bugs** go to [Issues](https://github.com/socodehq/socode/issues/new/choose),
  one problem per issue.
- **Security problems** never go to a public issue: see [SECURITY.md](SECURITY.md).
- **Anything that moves the product's direction** (a new surface, new
  provider behavior, a refactor that changes the shape of the app) starts as
  an issue or a discussion, so you hear "someone is already on that" before
  you write the code rather than after.

### New providers

New agent harnesses are paused until the current ones share the same
patterns: session lifecycle, catalog probes, usage, approvals, and how slash
commands and skills are wired. A pull request that adds a provider will be
closed for now, even if the work is good. Fixes, tests and protocol bugs for
the existing providers are very welcome. This section goes away when the pause
lifts.

## Get it running

You need a stable Rust toolchain and Xcode on macOS, and at least one provider
CLI installed and signed in. See [provider setup](docs/providers.md) and
[building](docs/building.md).

```sh
scripts/dev.sh     # runs from this checkout with a separate development database
```

Run `scripts/signing-cert.sh` once so macOS keeps what you allowed the app
(keychain, camera, Bluetooth) from one build to the next.

## Where things live

- `crates/monocode-gpui/`: the app (windows, views, everything drawn)
- `crates/monocode-core/`: services without UI (providers, storage, Git)
- `crates/monocode-cef/`: Chromium; `crates/socode-browser/` and
  `crates/socode-ai/`: the browser's logic
- `scripts/native-editor/` and `scripts/native-settings/`: TypeScript the app
  embeds; after changing it run `npm run build` in `scripts/native-editor` and
  commit the bundles under `crates/monocode-gpui/assets/`

The [native guide](docs/native/README.md) explains the rest. Some internal
names (crates, binaries, `MONOCODE_*` variables) keep the name of the project
SOCode was forked from on purpose; please do not rename them.

## House rules

- **English only** in everything that goes into the repository: code,
  identifiers, comments, user-facing strings, docs, commit messages and test
  data.
- **Format only the files you touch** with `rustfmt --edition 2024`
  (`--edition 2021` in `crates/monocode-core`). Do not run `cargo fmt --all`:
  it rewrites files that were never formatted and buries your change.
- **Icon-only buttons have a tooltip** naming their action.
- **Run the checks** in [building](docs/building.md#checks) before you push.

## Pull requests

- Keep a pull request to one thing and say what changed and why; the
  [template](.github/pull_request_template.md) covers the rest. If it changes
  the UI, add a before and after screenshot.
- Changes reach `master` only through pull requests that pass CI and have one
  maintainer's approval. Pull requests are squash-merged, so the title becomes
  the commit message: write it as one plain sentence about the change
  ("Browser: keep shown pages awake").
- A maintainer labels each pull request for the release notes, which GitHub
  generates from these labels: `feature`, `fix`, `performance`, `docs`,
  `dependencies`, `internal`. Use `skip-changelog` to leave a change out.
- A maintainer may ask you to split or shrink a pull request, close it, or
  solve the problem differently. That is a call about scope and timing, not
  about you or the quality of your work.

## Contributor License Agreement

Before your first pull request can be merged, you accept the
[Contributor License Agreement](CLA.md): the CLA bot asks you to comment once
on the pull request. You keep the copyright to your work; the agreement lets
the project distribute it under the Apache License 2.0 and confirms that the
code is yours to give. It covers your later contributions too.

## Credit

Everyone whose pull request is merged is listed in the release notes of that
release and on the README.
