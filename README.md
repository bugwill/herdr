# herdr


<p align="center">
  <img src="assets/logo.png" alt="herdr" width="100" />
</p>

<p align="center">
  <a href="https://herdr.dev">herdr.dev</a> · <a href="#install">install</a> · <a href="https://herdr.dev/docs/quick-start/">quick start</a> · <a href="https://herdr.dev/docs/">docs</a>
</p>

<p align="center">
  English · <a href="README.zh-CN.md">简体中文</a>
</p>

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-666666?labelColor=333333" alt="Apache 2.0 license" /></a>
  <a href="https://github.com/herdrdev/herdr/releases"><img src="https://img.shields.io/github/downloads/herdrdev/herdr/total?labelColor=333333&color=666666" alt="total GitHub release downloads" /></a>
  <a href="https://github.com/herdrdev/herdr/stargazers"><img src="https://img.shields.io/github/stars/herdrdev/herdr?labelColor=333333&color=666666&logo=github" alt="GitHub stars" /></a>
  <a href="https://github.com/herdrdev/herdr/releases/latest"><img src="https://img.shields.io/github/v/release/herdrdev/herdr?label=release&labelColor=333333&color=666666" alt="latest stable release" /></a>
  <a href="https://formulae.brew.sh/formula/herdr"><img src="https://img.shields.io/homebrew/v/herdr?label=homebrew&labelColor=333333&color=666666" alt="Homebrew version" /></a>
  <a href="https://x.com/herdrdev"><img src="https://img.shields.io/badge/follow-%40herdrdev-000000?logo=x&logoColor=white" alt="follow @herdrdev on X" /></a>
</p>

---

https://github.com/user-attachments/assets/043ec09f-4bdd-41d5-aee0-8fda6b83e267

**the runtime your coding agents live on.**

- **detach without stopping work** — herdr keeps terminals running in a background server when you close the client or lose your SSH connection. after a server or machine restart, herdr restores the saved layout and can resume supported agent sessions; the original processes do not survive. [session state →](https://herdr.dev/docs/session-state/)
- **several machines, one window** — keep local work and saved ssh machines together, with a combined agent list and independent reconnects. [remote machines →](https://herdr.dev/docs/connecting-machines/)
- **never hunt for the stuck one** — every pane is marked working, blocked, or idle. when an agent stops and needs an answer, herdr says so.
- **agent-native** — agents drive herdr through the cli and socket api: they can spawn panes, prompt each other, and wait until another agent is genuinely blocked. [agent skill →](https://herdr.dev/docs/agent-skill/)
- **runs what you already run** — claude code, codex, cursor, opencode, grok and the rest. herdr doesn't wrap or replace them; it owns their terminals. building an agent? [add herdr support →](https://herdr.dev/docs/add-herdr-support/)
- **keyboard and mouse, both first-class** — tmux-style prefix keys *and* click, drag, split. pick per moment, not per tool.
- **plugins** — extend panes and workflows. [browse the marketplace →](https://herdr.dev/plugins/)
- **one rust binary, no electron** — runs in whatever terminal you already use.

---

## install

```bash
curl -fsSL https://herdr.dev/install.sh | sh
```

or `brew install herdr` · `mise use -g herdr` · windows: `powershell -ExecutionPolicy Bypass -c "irm https://herdr.dev/install.ps1 | iex"` · [endpoint-protected Windows](https://herdr.dev/docs/windows-beta/) · [binaries](https://github.com/herdrdev/herdr/releases)

then start it where the work lives:

```bash
herdr
```

run your agents, split panes, walk away. `ctrl+b q` detaches, `herdr` reattaches. [quick start →](https://herdr.dev/docs/quick-start/)

### fork-specific changes: Kitty terminal transfers

This fork adds Unix support for Kitty's `kitten transfer` protocol (OSC 5113),
so uploads and downloads can cross Herdr panes without Herdr reading or writing
the transferred files itself. Kitty remains responsible for the permission
prompt and the actual file I/O.

The implementation is split across the PTY, server, and outer client:

- The PTY scanner recognizes complete OSC 5113 frames even when a frame is
  split across reads. It accepts BEL, ST, and C1 terminators, preserves normal
  terminal input, rejects malformed or injected frames, and bounds commands to
  64 KiB.
- The server pins each transfer to its originating pane/runtime and outer
  client, then forwards it through the advertised `terminal.transfer.v1`
  endpoint control channel. It validates session ownership and stale runtimes,
  limits live sessions to 64, and retires idle, cancelled, disconnected, or
  backpressured transfers without blocking the PTY actor.
- The client separates transfer responses from ordinary keyboard, mouse,
  bracketed-paste, and terminal-control input. A transfer remains attached to
  its original pane when focus changes, including Kitty permission-denial and
  focus-return sequences.
- The JSON API exposes a separate `terminal.transfer` reply/cancel method, and
  endpoint handshakes advertise support so older clients fail explicitly
  instead of injecting transfer bytes into a pane. Failure status messages use
  Kitty's unpadded Base64 format.

For a remote session, both the remote server and the local client must contain
this fork's transfer support. The remote server forwards the pane's OSC 5113
traffic, while the local client writes the outer-terminal side of the exchange:

```bash
kitten transfer --direction=download ./file.txt '~/Downloads/'
```

No Herdr setting is required. The feature is currently Unix-only; Windows
builds retain the upstream Windows input and terminal fixes but do not enable
this fork-specific transfer path. The fork includes focused tests for byte
fragmentation, C1/BEL/ST framing, malformed and oversized input, paste and
mouse preservation, focus ordering, stale-session rejection, cancellation,
backpressure, and live server routing.

### RootShell control mode: use SSH

This branch provides the terminal control stream used by
[RootShell](https://github.com/kitknox/rootshell) for native pane and layout
control. On iOS, connect to the Herdr host using SSH (including Trzsz SSH),
then select a Herdr session and enable **Control mode**. Both Linux and macOS
hosts support this; the connection type determines whether RootShell shows
the switch.

RootShell currently hides **Control mode** for Mosh connections. Mosh
synchronizes terminal screen state rather than carrying the original terminal
byte stream, while control mode needs a reliable bidirectional stream for
control messages and terminal output. Use Mosh for Herdr's regular terminal
interface, or SSH for RootShell control mode.

If the switch is missing, check the RootShell connection type first. If
RootShell reports no control stream over SSH, check that the Herdr executable
it finds includes this branch's support: `herdr control --help` should describe
a "control stream" bridge. The version number alone does not distinguish this
fork from an upstream build.

## docs

everything lives at [herdr.dev/docs](https://herdr.dev/docs/): [quick start](https://herdr.dev/docs/quick-start/) · [concepts](https://herdr.dev/docs/concepts/) · [supported agents](https://herdr.dev/docs/agents/) · [keyboard](https://herdr.dev/docs/keyboard/) · [configuration](https://herdr.dev/docs/configuration/) · [session state](https://herdr.dev/docs/session-state/) · [connecting machines](https://herdr.dev/docs/connecting-machines/) · [remote](https://herdr.dev/docs/persistence-remote/) · [integrations](https://herdr.dev/docs/integrations/) · [add herdr support to your agent](https://herdr.dev/docs/add-herdr-support/) · [plugins](https://herdr.dev/docs/plugins/) · [socket api](https://herdr.dev/docs/socket-api/)

## thanks

every past sponsor and backer is listed in [SPONSORS.md](./SPONSORS.md) — thank you 🐑

enterprise / partnership: hey@herdr.dev

## agent instructions

if you are an ai agent helping with this repository, read [`AGENTS.md`](./AGENTS.md) before making changes and read [`CONTRIBUTING.md`](./CONTRIBUTING.md) before opening issues or PRs.

## development

```bash
git clone https://github.com/herdrdev/herdr
cd herdr
cargo build --release

just test        # unit tests
just check       # formatting, tests, and maintenance checks
```

## license

Herdr is licensed under the [Apache License 2.0](LICENSE).
