#!/bin/sh
# Lint web/ with eslint without adding a package.json: the pinned packages live outside the repository.
set -eu
cd "$(dirname "$0")/.."
deps=${LINT_WEB_DEPS:-${TMPDIR:-/tmp}/t3code-lint-web}
if [ ! -x "$deps/node_modules/.bin/eslint" ]; then
  npm install --prefix "$deps" --no-save --no-package-lock --silent eslint@9.39.5 globals@17.14.0
fi
LINT_WEB_DEPS=$deps exec "$deps/node_modules/.bin/eslint" -c scripts/eslint.config.mjs web/app.js web/js/*.js
