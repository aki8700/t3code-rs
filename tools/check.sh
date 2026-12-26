#!/bin/bash
# Every check CI runs. Usage: tools/check.sh [step...]   (no step: all of them)
set -euo pipefail
cd "$(dirname "$0")/.."

all=(fmt versions web lint-web scripts clippy test)

run() {
  case $1 in
    fmt) cargo fmt --all -- --check ;;
    versions) python3 tools/check_versions.py ;;
    web) node scripts/check-web.mjs && node --test web/js/*.test.mjs ;;
    lint-web) scripts/lint-web.sh ;;
    scripts) python3 -m unittest scripts/test_harness_metrics.py scripts/test_install_t3d.py ;;
    clippy) cargo clippy --workspace --all-targets -- -D warnings ;;
    test) cargo test --workspace ;;
    *) echo "unknown step: $1 (steps: ${all[*]})" >&2; return 2 ;;
  esac
}

for step in "${@:-${all[@]}}"; do
  echo "==> $step"
  # A subshell without `||` or `if` keeps errexit on inside run().
  (run "$step")
done
echo "==> passed: ${*:-${all[*]}}"
