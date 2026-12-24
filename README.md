# t3code-rs

A zero-telemetry, privacy-hardened Rust rewrite of [T3 Code](https://github.com/pingdotgg/t3code) with a native macOS desktop app (`WKWebView`), embedded zero-build ES Modules Web/Mobile PWA, native `/swarm` multi-agent board, and real-time context window & quota tracking.

## Highlights

- **Zero Telemetry & Zero Credential File Access**
  - Never reads `~/.codex/auth.json`, `~/.claude.json`, `~/.t3/userdata/clerk`, or `~/.config/opencode/config.json`.
  - Zero PostHog / OTLP / Clerk / external relay calls; zero external CDN requests (strict CSP, local system fonts only).
  - Child CLIs are always launched with `DO_NOT_TRACK=1`, `DISABLE_TELEMETRY=1`, and `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1`.
  - Self-auditable at any time with `t3d audit-privacy`.
- **T3 Code-Inspired Right Sidebar & Context Window Inspector (`⌘I`)**
  - **Context Window Ring & Multi-Segment Bar**: Real-time token usage (`live` → SQLite `stored` → transcript `session` → `run` → `estimated`) with cache-read / cache-write / fresh-input / output breakdown and 75% / 90% warnings.
  - **SQLite Context Persistence**: Context snapshots survive daemon restarts (`thread_context` table).
  - **Context Breakdown**: Per-item-kind token/byte composition (messages, reasoning, tool I/O, commands, file changes, subagents).
  - **Unified Right Rail**: Switch smoothly between **Context**, **Git Diff** (with **All / Latest Turn** scope filter and zero-dependency syntax highlighting), and **Swarm** tabs — with a draggable resize handle persisted in `localStorage`.
- **Multi-Provider Engine & Native `/swarm` Orchestration**
  - Supports **Claude Code**, **Codex**, the official **Antigravity CLI** (`agy`, validated with 1.5.20), and **OpenCode** (free cloud and local models), plus a deterministic **Mock** provider for testing. `agy` manages its own authentication. Gemini for Mac remains available through the separate screen automation route.
  - Built-in JSON-RPC 2.0 MCP server (`POST /mcp` + `t3d mcp` stdio bridge) for cross-provider `delegate_task` (`shared` / `git worktree` isolation), `thread_fork` (with automatic redacted handoff summaries), and `/swarm` shared message board coordination.
  - Per-run internal MCP tokens bound to caller project scope and enforcing child permission ceilings (`child <= parent`).
- **Composer Command Palette (`/`, `@file`) & Live Streaming Shell Execution (`!`)**
  - Type `/` in the composer for an interactive, typo-tolerant slash command palette with keyboard navigation (`↑`/`↓`, `Tab`, `Enter`, `Esc`), argument completion, and automatic discovery of local `.claude/commands/*.md` and `.agents/skills/*/SKILL.md` skills.
  - Type `@` for workspace file path completion, or `!<command>` (or `/sh <command>`) to stream shell output live over WebSocket (`POST /api/threads/{id}/exec/stream`) with instant cancel (`POST /api/exec/{exec_id}/cancel`), zero-telemetry env isolation, bounded output, process-group timeout cleanup, and persistent timeline recording.
- **Safe Harness Guardrails, Auto-Fix Verification, Worktree Merge & Multi-Thread Monitor**
  - Automatic pre-turn Git tree checkpoints with one-click per-turn **Rollback**, **Stage / Discard / Commit** actions inside the Diff panel, worktree child thread **Diff-vs-Parent & Merge** (`task_diff` / `task_merge` MCP tools + HTTP + UI), and post-turn `verify_command` **auto-fix loops** (detecting changes via Git tree diff, cancelling cleanly, stopping on no-progress).
  - Interactive Claude `stream-json` tool approval relay (`control_request` / `control_response`), quota-exhausted automatic provider fallback (`fallback_models`), `compaction_econ` context compaction advisor, multi-thread active monitor (`/monitor` & `GET /api/monitor`), repeated tool-loop & configurable idle-turn watchdogs (`T3_IDLE_TIMEOUT_SECS`, default `900s`), live runtime settings (`GET/PATCH /api/settings`), redacted thread Markdown export (`GET /api/threads/{id}/export`), native macOS notifications & Dock bounce, and CLI thread & workspace operations (`t3d threads / send / interrupt / limits / diff / merge / monitor / export`).
- **Usage & Quota Limits Dashboard (`⌘U`)**
  - Interactive daily/hourly cost & token charts, cache hit rates, model rankings, DB compression stats, and provider quota limits (Claude and Codex with reset-credit redemption).
- **Ultra-Low Memory & Storage Footprint**
  - Single native Rust binary (`t3d`) + lightweight native macOS app (`T3 Code RS.app`, ~19 MB, no Electron / no Node runtime).
  - SQLite WAL + transparent **zstd** compression (`>4 KiB` payloads) + **blake3** content-addressed deduplication + Japanese-capable **FTS5 trigram** full-text search + `t3d gc`.
  - Vanilla ES Modules frontend (`web/app.js` + `web/js/*.js`) with zero build step and zero runtime dependencies.

## Quick Start

### 1. Build & Run Locally (`127.0.0.1:3774`, zero outbound network)

```bash
cargo build --release
./target/release/t3d serve
```

Open `http://127.0.0.1:3774/` in your browser.

### 2. Build Native macOS App (`T3 Code RS.app`)

```bash
./scripts/build-macos-app.sh
```

This builds `t3d` and `t3code-rs-app`, generates the app icon, ad-hoc signs the bundle, and installs it atomically to `dist/T3 Code RS.app`.

```bash
# Optional: copy into /Applications
cp -R "dist/T3 Code RS.app" /Applications/

# Install/update ~/.local/bin/t3d: build, sign, swap in, restart the LaunchAgent once idle.
# Do not plain-`cp` an ad-hoc build: macOS privacy (TCC) treats each such rebuild as a new
# app and drops its Documents/Desktop/Full Disk Access grants.
./scripts/install-t3d.sh

# Optional: run t3d in the background via launchd
t3d launchd-plist --port 3774 > ~/Library/LaunchAgents/com.local.t3code-rs.plist
launchctl bootstrap "gui/$(id -u)" ~/Library/LaunchAgents/com.local.t3code-rs.plist
```

### Claude Code with pstack (optional)

With `pstack@cursor-plugins` enabled in Claude Code's user scope, select Claude in
the composer and type `/pstack:` to find `/pstack:poteto-mode [task]` and
`/pstack:poteto-help [question]`. For example, send
`/pstack:poteto-help Which skill should I use to plan a small refactor?`.
T3 forwards the slash invocation to Claude Code, including on a first turn
with project instructions or a handoff. Run `claude plugin list` to check
whether pstack is enabled for the account running T3.

Keep pstack's model choices in the existing user rules file
`~/.claude/rules/pstack-models.md`. For work that changes T3 Code, use the
`verify-t3code` skill to check the change.

## Remote Access (Optional)

### Cloudflare Access + Tunnel

```bash
# Print ready-to-use cloudflared ingress YAML & Zero Trust Access checklist
t3d cf-tunnel --hostname t3.example.com --port 3774

# Verify RS256 Cloudflare Access JWTs (header + CF_Authorization cookie for WebSockets)
t3d serve \
  --host 127.0.0.1 \
  --port 3774 \
  --auth cloudflare-access \
  --cf-team-domain yourteam.cloudflareaccess.com \
  --cf-audience <your-application-aud-tag> \
  --cf-allowed-email you@example.com
```

### Tailscale Serve

```bash
tailscale serve --bg http://127.0.0.1:3774
t3d serve \
  --host 127.0.0.1 \
  --port 3774 \
  --auth tailscale \
  --tailscale-login you@example.com
```

Tailscale mode enforces loopback peer IP, `*.ts.net` (or loopback) `Host` header validation (blocking DNS rebinding), and an explicit non-empty `--tailscale-login` allowlist.

## Keyboard Shortcuts

| Shortcut (macOS / Linux & Windows) | Action |
| :--- | :--- |
| `⌘K` / `Ctrl+K` | Full-text search across threads & tool outputs |
| `⌘N` / `Ctrl+N` | New thread |
| `⌘B` / `Ctrl+B` | Toggle left sidebar |
| `⌘I` / `Ctrl+I` | Toggle right Context & Thread Details panel |
| `⌘D` / `Ctrl+D` | Toggle right Git Diff panel |
| `⌘U` / `Ctrl+U` | Open Usage & Quota Limits dashboard |
| `⌥S` / `Alt+S` | Toggle Swarm board (when active on thread) |
| `/` | Focus composer |

## CLI Reference

```bash
t3d serve [--config ~/.t3-rs/config.toml]   # Start HTTP/WS/MCP server
t3d audit-privacy                           # Verify zero-telemetry & outbound policy invariants
t3d stats                                   # Show provider/model orchestration & DB compression stats
t3d gc [--apply]                            # Inspect or compact orphan blobs, attachments, and SQLite DB
t3d import-projects                         # Read-only project import from official T3 Code DB
t3d import-history                          # Full read-only thread history import from official T3 Code DB
t3d mcp                                     # Stdio MCP bridge to running t3d server (supports T3_SERVER_URL / T3_THREAD_ID env)
t3d threads / send / interrupt / limits     # Inspect threads, send messages, interrupt runs, and view provider quota limits
t3d diff / merge / monitor / export         # Inspect workspace diffs, merge child worktrees, monitor active runs, and export redacted Markdown (`-o` writes 0600)
t3d launchd-plist --port 3774               # Generate macOS LaunchAgent plist
```

## Architecture

### Rust Workspace (`crates/`)

| Crate | Responsibility |
| :--- | :--- |
| `crates/core` (`t3-core`) | Domain types, config validation, privacy invariants, provider/store traits, WS/stream protocols |
| `crates/store` (`t3-store`) | SQLite WAL, zstd + blake3 deduplication, Japanese FTS5 trigram search, persisted thread context, GC, history import |
| `crates/git` (`t3-git`) | Hardened Git worktree lifecycle & whitespace-ignoring diffs |
| `crates/maki` (`t3-maki`) | Local syntax-aware code indexing, slicing, grep, and diff utilities |
| `crates/providers` (`t3-providers`) | Claude / Codex / Antigravity / OpenCode / Mock CLI drivers, NDJSON parsers, process-group supervision, rate-limit retry |
| `crates/mcp` (`t3-mcp`) | JSON-RPC 2.0 MCP server (`2025-03-26`) for orchestration & Swarm tools |
| `crates/server` (`t3-server`) | Axum HTTP/WS server, Cloudflare/Tailscale/Bearer auth, Usage/Limits probes, embedded `web/` assets |
| `crates/desktop` (`t3-desktop`) | Native macOS `WKWebView` shell (`T3 Code RS.app`) |
| `crates/cli` (`t3d`) | Single-binary CLI entrypoint |

### Frontend (`web/` — Zero-Build ES Modules)

- `web/index.html`, `web/css/`, `web/manifest.json`
- `web/app.js` — Main application state, API/WebSocket client, sidebar, timeline, composer, Usage/Limits, Swarm
- `web/js/util.js` — DOM helpers, SVG icons, formatters, desktop IPC, domain constants
- `web/js/highlight.js` — Zero-dependency XSS-safe syntax highlighter (Rust, JS/TS, Python, Go, Shell, JSON, TOML, YAML, SQL, CSS, HTML, C-like)
- `web/js/markdown.js` — Safe Markdown renderer with highlighted code blocks and thread/path chips
- `web/js/patch.js` — Unified diff renderer with syntax highlighting and latest-turn file scoping
- `web/js/rail.js` — Draggable right-rail resizer with `localStorage` persistence and keyboard support
- `web/js/context-ui.js` — Context window donut ring and inspector helpers
- `web/js/commands.js` — Composer `/` command palette, local skill discovery, and `@file` completion
- `web/js/usage-data.js` — Pure Usage & Quota Limits normalizers, formatters, and chart math

## Development & Verification

```bash
# Rust lint & full workspace test suite
cargo clippy --all-targets -- -D warnings
cargo test

# Frontend syntax check
for f in web/app.js web/js/*.js; do node --check "$f"; done
```

See also [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md), [docs/PROTOCOLS.md](docs/PROTOCOLS.md), and [docs/NETWORK_CALLS.md](docs/NETWORK_CALLS.md).

## License

MIT — see [LICENSE](LICENSE).

### Gemini for Mac のバックグラウンド実行

`scripts/install-t3d.sh` は macOS 用の `t3-gemini-ax` もビルドして署名します。
`t3-gemini-ax probe` でモデル名、「次のモデル」の有無、Gemini が最前面かを確認できます。
アクセシビリティ権限がない場合は SwiftCUA で操作します。思考レベルの指定と履歴の操作にも SwiftCUA を使います。

`t3d acp gemini-app --task --config ~/.t3-rs/config.toml` はファイルとシェルを自動承認するため、信頼できる依頼にだけ使ってください。
作業先に非公開の `.t3-gemini-exchange-*` を作り、`brief.md` で依頼を渡します。
`result.md` は依頼固有の完了印が付いた場合のみ最大 2 MiB まで読み取り、回収後に交換ファイルを削除します。
中断や画面からの回答取得で残ったファイルは、Gemini 側の終了を確認してから扱ってください。
`MAYBE_SENT` は送信済みの可能性を示します。再送前に履歴を確認してください。

`t3d gemini --prepare-pool 2 --model hydrogen --effort app` で空き会話を2件準備できます。
1回に1〜8件を指定でき、準備にもモデルの利用枠を消費します。
新規の ACP 依頼だけが準備済み会話を一度ずつ取得します。空きがない場合は新規作成します。
T3 の既存スレッドでは、ACP が再起動しても `T3CODE_THREAD_ID` から元の会話を復元します。
この環境変数がないクライアントは `session/load` で会話を再開できます。
Gemini の回答不能や Mac との接続切断を示す定型の応答は、ファイルと画面のどちらから取得しても失敗として返します。

`T3_GEMINI_IDLE_RESTART=1` を設定すると、起動後20時間を過ぎた Gemini の通常終了と再起動をタスク開始前に試みます。
既定では無効です。ほかの T3 Task、前面表示、下書き、確認画面、処理中の会話を検出した場合は見送ります。
画面外の作業をすべて検出できる保証はないため、専用環境でのみ有効にしてください。

Swift の操作は [GeminiDock](https://github.com/hejingzhouai/geminidock/tree/c3a6ab5) を参考に移植しました。
[MIT ライセンス](scripts/GeminiDock-LICENSE) を同梱しています。
