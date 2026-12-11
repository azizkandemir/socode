# Building SOCode

The app is the Cargo workspace in `crates/socode-gpui` (with
`crates/socode-core`, `crates/socode-cef`, `crates/socode-browser` and
`crates/socode-ai`). You need a stable Rust toolchain, and Xcode with its
macOS components on macOS. Node.js is not needed to build the app.

```sh
scripts/dev.sh     # run with a separate development database; r + Enter rebuilds
scripts/build.sh   # optimized build; on macOS also the SOCode.app bundle
```

On macOS, `scripts/build.sh` produces `crates/socode-gpui/target/release/SOCode.app`
and `scripts/dev.sh` produces `crates/socode-gpui/target/native-dev/SOCode Dev.app`
with the development icon (`crates/socode-gpui/icons/socode-dev.png` applied as
a custom Finder icon after signing, with `socode-dev.icns` as fallback;
regenerate the `.icns` with `scripts/dev-icon.sh`). Because of the custom
Finder icon, `codesign --verify --deep --strict` fails on development bundles
by design while plain `codesign --verify` passes.
Builds are signed with the local certificate `scripts/signing-cert.sh` makes
(run it once), or ad hoc when it is missing. They are not notarized, and the
app does not update itself: rebuild to update.

Release disk images (`dist/SOCode-<version>-arm64.dmg`) come from
`scripts/release-macos.sh`; see [native/release.md](native/release.md).

## Checks

```sh
cargo clippy --locked --manifest-path crates/socode-gpui/Cargo.toml -p socode-core -p socode-gpui --profile native-dev
cargo test --locked --manifest-path crates/socode-gpui/Cargo.toml -p socode-core --profile native-dev
cargo test --locked --manifest-path crates/socode-gpui/Cargo.toml -p socode-gpui --profile native-dev -- --test-threads=1
```

## Embedded TypeScript

Two small bundles are committed under `crates/socode-gpui/assets/` and only
need Node.js when their sources change: the editor's analysis
(`scripts/native-editor/src/`) and the settings arcade
(`scripts/native-settings/src/`).

```sh
cd scripts/native-editor
npm ci
npm run build      # rebuilds both bundles
npm test && npm run typecheck
```
