# Code self-test

Run, code insight and debug checked in the real window of the development
build. The app drives itself through its own event path (real mouse and key
events), the agents' tools are used through `socode-gpui code-mcp`, and the
window is saved as PNGs (drawn again off screen: no screen recording
permission needed).

Everything happens under `/private/tmp/code-selftest`: a sample Python
project (`sample.py`), the app's data directory (`SOCODE_NATIVE_DATA_DIR`),
the pictures in `shots/` and the reports. It never touches your data or the
installed SOCode, and it ends every process it started (matched by the sample
project's path; other processes are left alone).

    cargo build --manifest-path crates/socode-gpui/Cargo.toml -p socode-gpui \
        --profile native-dev --features selftest
    python3 scripts/code-selftest/run.py                 # everything, ~6 minutes
    python3 scripts/code-selftest/run.py --only run,debug
    python3 scripts/code-selftest/run.py --only tools     # the missing-tools card and page

`--only` takes `insight,run,debug,idle` (in the window), `nodebugpy` (a second
project whose environment has no debugpy), `agent` (steps 11 and 12 with
SIGTERM) and `sigkill`. `scratches` (the Scratches tab, a new scratch and the
folder it runs in) is not in the default run and needs only an environment
with a `bin/python`. The reports are `result.json` and `report.json`.

Needs `~/Dev/socode-ide-fixture/.venv` (basedpyright, ruff, debugpy, pytest;
read only; override with `SOCODE_SELFTEST_VENV`) and `uv`. The code is
behind the cargo feature `selftest`, off by default, so the ordinary and
release builds contain none of it. See docs/native/code.md section 8.

Files: `run.py` (the world and the phases), `agent.py` (the tools and the
shutdowns), `sample.py` (the sample project), and in the app
`shell/code_selftest.rs` with `code_selftest/`.
