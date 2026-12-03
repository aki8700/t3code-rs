# AGENTS.md

Start by reading [`docs/repository-map.md`](docs/repository-map.md) for the 9-crate workspace layout, core invariants, and per-crate test commands.

## Working Rules

- **Verify before handoff**: Run `cargo fmt --all -- --check`, targeted `cargo clippy -p <crate> --all-targets -- -D warnings`, and the crate's shortest test command from `docs/repository-map.md` (plus `node scripts/check-web.mjs` and `node --test web/js/*.test.mjs` for `web/` changes). Report any unexecuted checks explicitly.
- **No non-test panics**: Avoid `.unwrap()` / `.expect()` in production code; propagate `Result` or use safe fallbacks. Annotate required `unsafe` blocks with `#[expect(unsafe_code, reason = "...")]` and a `// SAFETY:` comment.
- **Preserve invariants**: Keep zero-telemetry defaults, `ApiError` JSON envelopes, `StartupRecovery`, and lock-free `.await` boundaries intact.
- **Scoped changes**: Keep edits focused on the task scope without unrelated refactors, compatibility shims, or committed local paths/secrets.
