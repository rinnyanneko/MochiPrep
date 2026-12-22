#!/usr/bin/env node
// Builds a release's notes: how to install it, with a link to each system's installer. The owner
// adds what changed.
//
//   node scripts/release-notes.mjs vX.Y.Z > notes.md
import { isMain } from './is-main.mjs';
import { RELEASES_URL, updaterBundles, versionOfTag } from './updater-manifest.mjs';

/**
 * One table row per system and processor. A release holds over 50 files, most of them for the
 * updater and the plugins, so the few a person downloads are linked here. The links work once the
 * release is published.
 */
export function buildNotes(tag) {
  const version = versionOfTag(tag);
  const readme = `https://github.com/rinnyanneko/MochiPrep/blob/${tag}/README.md`;
  const link = (text, asset) => `[${text}](${RELEASES_URL}/download/${tag}/${asset})`;
  const bundle = (kind, arch) => updaterBundles(version).find((b) => b.kind === kind && b.arch === arch).asset;
  // The .dmg and .deb names are the Tauri bundler's too. The updater's list leaves them out.
  const own = (suffix) => `MochiPrep_${version}_${suffix}`;
  const windows = (name, arch) => `${link(`**${name} .exe**`, bundle('nsis', arch))} | ${link('.msi', bundle('msi', arch))}`;
  const linux = (name, deb, arch) =>
    `${link(`**${name} .deb**`, own(deb))} (Debian, Ubuntu) | ${link('AppImage', bundle('appimage', arch))} (other distributions)`;
  return `## Install

| System | Processor | Installer | Also available |
| --- | --- | --- | --- |
| Windows | Intel or AMD (most PCs) | ${windows('x64', 'x86_64')} |
| Windows | ARM | ${windows('ARM64', 'aarch64')} |
| macOS | Apple silicon (M1 or later) | ${link('**Apple silicon .dmg**', own('aarch64.dmg'))} | |
| macOS | Intel | ${link('**Intel .dmg**', own('x64.dmg'))} | |
| Linux | Intel or AMD | ${linux('x64', 'amd64.deb', 'x86_64')} |
| Linux | ARM | ${linux('ARM64', 'arm64.deb', 'aarch64')} |
| Arch Linux | | ${link('**PKGBUILD**', 'PKGBUILD')} | |

You do not need anything else from **Assets** below. The other files are for the updater and the plugins, which MochiPrep downloads by itself.

See [Install](${readme}#install) for the steps. The installers are not OS code-signed for now (the updater artifacts are signed); see [Unsigned builds](${readme}#unsigned-builds) for what your OS will say and how to open them.
`;
}

if (isMain(import.meta.url)) {
  const tag = process.argv[2];
  if (!tag) {
    console.error('usage: node scripts/release-notes.mjs vX.Y.Z');
    process.exit(1);
  }
  process.stdout.write(buildNotes(tag));
}
