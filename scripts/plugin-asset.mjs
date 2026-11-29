#!/usr/bin/env node
// Whether the plugin package already on a release draft is the build a re-run just packed, so the
// re-run can keep it instead of failing on different bytes.
//
//   node scripts/plugin-asset.mjs --draft <package on the draft> --built <package just packed>
//
// Exits 0 when both carry the same manifest text and the same executable: the draft's package is
// kept. Their `signature` and `publisher_key` are not compared, because `tauri signer` puts the
// signing time in the signature's trusted comment, so every signing of the same manifest differs.
// The manifest names the executable's sha256 and the signature covers the manifest, so the kept
// package is still the signed build. Exits 1, saying which part differs, when the build is not the
// same: a different package is never replaced on a draft by a re-run.
import { parseArgs } from 'node:util';
import { oneLine, readCliFile } from './cli-paths.mjs';
import { isMain } from './is-main.mjs';
import { PACKAGE_FORMAT } from './plugin-package.mjs';

function parts(text, which) {
  let pkg;
  try {
    pkg = JSON.parse(text);
  } catch {
    throw new Error(`the ${which} package is not JSON`);
  }
  if (pkg?.format !== PACKAGE_FORMAT || typeof pkg.manifest !== 'string' || typeof pkg.executable !== 'string') {
    throw new Error(`the ${which} package is not a .mochiplugin package`);
  }
  return pkg;
}

/** Null when the two package texts are the same build, else which part differs. */
export function buildDifference(draftText, builtText) {
  const draft = parts(draftText, 'draft');
  const built = parts(builtText, 'built');
  // Fixed texts only: nothing read from either package reaches the log.
  if (draft.manifest !== built.manifest) return 'its manifest differs';
  if (draft.executable !== built.executable) return 'its executable differs';
  return null;
}

if (isMain(import.meta.url)) {
  const { values } = parseArgs({ options: { draft: { type: 'string' }, built: { type: 'string' } } });
  try {
    if (!values.draft || !values.built) throw new Error('--draft and --built are required');
    const difference = buildDifference(readCliFile('draft', values.draft, 'utf8'), readCliFile('built', values.built, 'utf8'));
    if (difference) throw new Error(`the draft already has a different build of this package: ${difference}`);
    console.log('plugin-asset: the draft already has this build; keeping it');
  } catch (error) {
    console.error(`plugin-asset: ${oneLine(error.message)}`);
    process.exit(1);
  }
}
