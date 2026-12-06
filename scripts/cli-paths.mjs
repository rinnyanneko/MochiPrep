// Paths given on the command line of the packaging scripts. These scripts read signing keys and
// write packages, so a path argument must resolve inside a place a build or a developer works in:
// the repository, the current directory, the system temp directory, or CI's $RUNNER_TEMP. A path
// anywhere else (`../../etc/...`, another user's home) is refused instead of read or written.
import { readFileSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');

/** The directories a CLI path may resolve into. */
export function allowedRoots(env = process.env, cwd = process.cwd()) {
  const roots = [REPO_ROOT, cwd, tmpdir()];
  if (env.RUNNER_TEMP) roots.push(env.RUNNER_TEMP);
  return roots.map((root) => path.resolve(root));
}

function inside(root, candidate) {
  // Both are already `path.resolve`d, so a plain prefix check on the separator is exact.
  const prefix = root.endsWith(path.sep) ? root : root + path.sep;
  return candidate === root || candidate.startsWith(prefix);
}

/**
 * `value` resolved to an absolute path, or an error naming the option when it falls outside every
 * allowed root.
 */
export function cliPath(option, value, roots = allowedRoots()) {
  const resolved = path.resolve(value);
  if (rootOf(resolved, roots) === undefined) throw outside(option);
  return resolved;
}

/** The allowed root `file` (already resolved) lies in, or undefined. */
function rootOf(file, roots) {
  return roots.find((root) => inside(root, file));
}

function outside(option) {
  return new Error(`--${option} must be inside the repository, the current directory, the system temp directory or $RUNNER_TEMP`);
}

/**
 * The file named by CLI option `option`, read only after its resolved path is checked against the
 * allowed roots. The check sits next to the read, so no caller can read an unchecked path.
 */
export function readCliFile(option, value, encoding, roots = allowedRoots()) {
  const file = path.resolve(value);
  const root = rootOf(file, roots);
  if (root === undefined || !file.startsWith(root)) throw outside(option);
  return readFileSync(file, encoding);
}

/** `data` written to the file named by CLI option `option`, after the same check as `readCliFile`. */
export function writeCliFile(option, value, data, options, roots = allowedRoots()) {
  const file = path.resolve(value);
  const root = rootOf(file, roots);
  if (root === undefined || !file.startsWith(root)) throw outside(option);
  writeFileSync(file, data, options);
}

/** One line, so text from elsewhere (a server answer, an error) cannot forge extra log lines. */
export function oneLine(text) {
  return String(text).replace(/[\r\n\u2028\u2029]+/g, ' ');
}
