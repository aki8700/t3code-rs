# AGENTS.md

Start by reading [`docs/repository-map.md`](docs/repository-map.md) for the crate layout and core invariants.

| Rule | Enforced by |
|---|---|
| Run the checks CI runs before handoff, and report any step you did not run | `tools/check.sh [step...]`, the only place that lists them. CI runs the same file |
| No `unwrap`, `expect` or unannotated `unsafe` outside tests | `tools/check.sh clippy` |
| Write a `// SAFETY:` comment for each `unsafe` block | Review |
| Keep the invariants in the repository map | Review |
| Keep edits to the task: no unrelated refactors, compatibility shims, local paths or secrets | Review |
