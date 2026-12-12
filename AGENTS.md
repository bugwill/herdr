# herdr (fork `bugwill/herdr`): local build notes

## Version to build
- `feat/rootshell-control-mode`: build this one. Upstream 0.9.5 + rootshell v0.1.10 terminal control stream + Kitty file transfer. See `我的修改.md`.
- `sync/kitty-transfer-only`: upstream 0.9.3 + Kitty file transfer only.
- `master`: upstream mirror, not built.
- Targets: x86_64 Linux and aarch64 macOS only.

## Tool locations
- Rust 1.96.1, `cargo-zigbuild` 0.23.4, `cargo-nextest`: `~/.cargo/bin` (not on `PATH` in agent shells).
- Zig 0.16.0: `/home/linuxbrew/.linuxbrew/bin/zig`.
- macOS SDK: `~/Coding/CodingSDK/macos/MacOSX11.3.sdk`.
- No `just`, `bun` or Windows tooling.

## Build
```bash
export PATH=$HOME/.cargo/bin:$PATH CARGO_HOME=$HOME/.cargo RUSTUP_HOME=$HOME/.rustup
rsync -a --delete --exclude target --exclude .git ./ /dev/shm/herdr-build/ && cd /dev/shm/herdr-build
export CARGO_TARGET_DIR=/Documents/Coding/herdr-worktrees/target-release
cargo build --release --locked                                    # Linux x86_64
SDKROOT=$HOME/Coding/CodingSDK/macos/MacOSX11.3.sdk MACOSX_DEPLOYMENT_TARGET=11.0 \
  cargo zigbuild --release --locked --target aarch64-apple-darwin  # macOS arm64
```
Outputs: `$CARGO_TARGET_DIR/release/herdr` and `$CARGO_TARGET_DIR/aarch64-apple-darwin/release/herdr`.
Delete `/dev/shm/herdr-build` afterwards.

## Avoiding errors
- Zig panics (`bad decl abbrev code`) when built under `/Documents`: always build from the `/dev/shm` copy. Keep `target` on disk, not in `/dev/shm`.
- `~/.bashrc` slows bash and breaks `/bin/bash` tests: run tests as `HOME=/dev/shm/cleanhome cargo nextest run --locked --no-fail-fast` (keep `CARGO_HOME`/`RUSTUP_HOME` set).
- 8 tests fail on the unmodified base because of this machine (ACL/permission tests, dash `/bin/sh`, a few timing tests); only extra failures are regressions.
- macOS cross-build needs `SDKROOT`; the result cannot be run on Linux.
- Never run `herdr server stop` inside a herdr pane. Switch the server with `herdr server live-handoff --import-exe ~/.local/bin/herdr --expected-version 0.9.5`.
