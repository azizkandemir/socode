<h1 align="center">SOCode</h1>

<p align="center">
  <strong>A GUI for your coding agents.</strong>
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

- Keep conversations organized by project, with split panes side by side.
- Use separate Git worktrees for parallel tasks; commit, update and review changes in the app.
- A Chromium browser pane, a database view, run and debug tools, all reachable by the agents.
- Continue a Claude Code conversation from your phone with `/rc` (Remote Control).
- Monos: agents that work across your projects, keep a memory and run scheduled tasks.

## Install

SOCode runs on macOS 14 Sonoma or later, on Apple Silicon. Linux, Windows and
Intel Macs come later.

1. Download the disk image from [socode.dev](https://socode.dev/download) or
   [GitHub Releases](https://github.com/socodehq/socode/releases), open it and
   drag **SOCode** into **Applications**.
2. Open SOCode. Releases are signed with SOCode's own certificate but are not
   notarized by Apple yet, so macOS stops the first launch: click **Done**.
3. Open **System Settings → Privacy & Security**, scroll to *Security*, click
   **Open Anyway** next to "SOCode was blocked", and confirm.

Or, instead of steps 2 and 3:

```sh
xattr -dr com.apple.quarantine /Applications/SOCode.app
```

You do this once. SOCode updates itself, asking before it installs a new
version, and updates open without the prompt. Each release lists the SHA-256
checksum of its disk image.

### What SOCode sends

To count its users, SOCode sends a random install ID, its version, your macOS
version and the processor type with each update check, and a small heartbeat
every 10 minutes while it runs. No IP addresses are stored, and nothing about
your projects, files, prompts or the pages you open ever leaves your Mac. You
can turn the counter off in Settings. The server code is in
[socodehq/socode.dev](https://github.com/socodehq/socode.dev).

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
