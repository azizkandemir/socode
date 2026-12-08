<h1 align="center">SOCode</h1>

<p align="center">
  <strong>An IDE for agents, with a seat for you.</strong>
</p>

<p align="center">
  <a href="https://socode.dev/download"><strong>Download for Mac</strong></a> ·
  <a href="https://socode.dev">socode.dev</a> ·
  <a href="https://github.com/socodehq/socode/releases">Releases</a> ·
  <a href="https://github.com/socodehq/socode/discussions">Discussions</a>
</p>

SOCode is a native Rust + GPUI desktop app for working with coding agents:
Claude Code, Codex, Cursor, Grok Build, OpenCode, Antigravity, Pi, omp, fx,
Hermes Agent and Devin. If they are installed and signed in, SOCode can run
them. Tabs are sessions; the composer is the input. SOCode does not sell tokens.

SOCode is a fork of [MonoCode](https://github.com/hardbeat920/monocode) and is
developed independently from it.

- Keep conversations organized by project, with split panes side by side.
- Use separate Git worktrees for parallel tasks; commit, update and review changes in the app.
- A Chromium browser pane, a database view, run and debug tools, all reachable by the agents.
- Continue a Claude Code conversation from your phone with `/rc` (Remote Control).
- Monos: agents that work across your projects, keep a memory and run scheduled tasks.

## Install

[Download the latest release](https://socode.dev/download) (Apple Silicon,
macOS 14 or later), open the `.dmg` and drag SOCode into Applications. It is
not notarized yet, so allow the first launch in System Settings → Privacy &
Security → Open Anyway. SOCode updates itself after that.

SOCode counts its users with a random install ID, the app and macOS versions
and the processor type; nothing about your projects, files or prompts. You can
turn it off in Settings ([server code](https://github.com/socodehq/socode.dev)).

## Build

You need a stable Rust toolchain, and Xcode on macOS. Nothing else.

```sh
scripts/dev.sh     # run from this checkout with a separate development database
scripts/build.sh   # build the optimized app (crates/monocode-gpui/target/release/SOCode.app)
```

In the development terminal, type `r` then Enter to rebuild and restart.
Run `scripts/signing-cert.sh` once so macOS keeps what you allowed the app
(keychain, camera, Bluetooth) from one build to the next.

See [building](docs/building.md) and the [app guide](docs/native/README.md).

## Guides

- [Provider setup](docs/providers.md)
- [Agent access with /operator](docs/agent-access.md)

## Contributing

Bug reports and fixes are very welcome: read [CONTRIBUTING.md](CONTRIBUTING.md)
first. Security problems go to a private report, see [SECURITY.md](SECURITY.md).

Thanks to everyone who has contributed:

<a href="https://github.com/socodehq/socode/graphs/contributors">
  <img src="https://contrib.rocks/image?repo=socodehq/socode" alt="SOCode contributors">
</a>

## Origin and license

SOCode is licensed under the [Apache License 2.0](LICENSE). It began as a fork
of [MonoCode](https://github.com/hardbeat920/monocode), whose code is used under
the MIT License ([LICENSE-MONOCODE](LICENSE-MONOCODE)), and has since gone its
own way. Provider names and logos are trademarks of their owners; SOCode is not
affiliated with them. See [NOTICE](NOTICE).
