// Undefined and unused identifiers in web/: the errors that moving code out of app.js keeps introducing.
// Run through scripts/lint-web.sh, which installs the pinned eslint and globals outside the repository.
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';

const { default: globals } = await import(pathToFileURL(join(process.env.LINT_WEB_DEPS, 'node_modules/globals/index.js')).href);

export default [
  {
    files: ['web/**/*.{js,mjs}'],
    languageOptions: { ecmaVersion: 'latest', sourceType: 'module', globals: globals.browser },
    rules: { 'no-undef': 'error', 'no-unused-vars': ['error', { args: 'none' }] },
  },
  {
    files: ['web/**/*.test.mjs'],
    languageOptions: { globals: { ...globals.browser, ...globals.node } },
  },
];
