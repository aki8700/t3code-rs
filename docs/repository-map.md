# Repository Map

9-crate Rust workspace (edition 2024) + vanilla ES-module web UI (zero build step, zero telemetry).

## Crates & Entry Points

| Crate | Path | Responsibility |
|---|---|---|
| `t3-core` | `crates/core/src/` | Domain types (`types.rs`), `Store`/`ProviderDriver` traits (`traits.rs`), protocol (`protocol.rs`), config (`config.rs`) |
| `t3-store` | `crates/store/src/` | SQLite persistence (`store.rs`), run queue (`queue.rs`), FTS search, `StartupRecovery` (`recovery.rs`), swarm storage (`swarm.rs`) |
| `t3-git` | `crates/git/src/` | Git repo/worktree/diff operations (`lib.rs`, `coalesce.rs`, `diff_trees`) |
| `t3-providers` | `crates/providers/src/` | Local CLI drivers (`cli_drivers.rs`, `adapter.rs`), `FailureClassifier`, watchdogs (`watchdog.rs`), process isolation (`process/`) |
| `t3-maki` | `crates/maki/src/` | Bounded local code discovery & tree-sitter indexing for MCP (`lib.rs`, `file.rs`) |
| `t3-mcp` | `crates/mcp/src/` | MCP JSON-RPC server & tool catalog (`lib.rs`, `tool_catalog.rs`, `tests/rpc.rs`) |
| `t3-server` | `crates/server/src/` | Axum HTTP/WS server (`lib.rs`, `routes/`), `RunCoordinator` (`coordinator/`), swarm (`swarm/`), `usage/`, `limits/`, `verify.rs`, `resume.rs` |
| `t3-cli` | `crates/cli/src/` | `t3d` binary (`main.rs`, `args.rs`, `config.rs`, `doctor`, `demo`) |
| `t3-desktop` | `crates/desktop/src/` | macOS native WebView wrapper (`main.rs`, `macos.rs`, `daemon.rs`, `links.rs`) |

## Web UI & Scripts

- `web/`: Vanilla ES modules (`web/index.html`, `web/app.js`, `web/js/*.js`, `web/css/*.css`).

## Core Invariants

1. **Lock Ordering (`BoardGuard`)**: Swarm board state locks (`crates/server/src/swarm/board.rs`) are scoped tightly and never held across `.await` or nested with incompatible locks; poisoned std mutexes recover via `unwrap_or_else(|e| e.into_inner())`.
2. **Startup Recovery (`StartupRecovery`)**: `crates/store/src/recovery.rs` and `crates/server/src/resume.rs` reconcile interrupted runs and reap verified orphaned provider process groups on daemon boot.
3. **API Error Envelope (`ApiError`)**: HTTP handlers in `crates/server/src/routes/` return structured `{ "error": { "code", "message" } }` JSON envelopes.
4. **Process Isolation & Zero Telemetry**: Provider CLIs run in isolated Unix process groups with `DO_NOT_TRACK=1`; `/healthz` asserts `telemetry_enabled: false`.
