import { copyFileSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { isMain } from './is-main.mjs';
import { verify } from './minisign.mjs';
import { splitLarge } from './update-parts.mjs';
import { manifest, updaterBundles, versionOfTag } from './updater-manifest.mjs';

export function prepareStable(release, packageBase, directory, out, publicKey, splitOptions) {
  const { tag_name: tag, published_at: publishedAt, draft, prerelease } = release;
  if (draft !== false || prerelease !== false || !publishedAt) {
    throw new Error('The Stable feed requires a published formal release');
  }
  const version = versionOfTag(tag);
  const pubDate = new Date(publishedAt);
  if (Number.isNaN(pubDate.getTime())) throw new Error('Invalid Stable publication date');
  const baseUrl = new URL(packageBase);
  if (baseUrl.protocol !== 'https:' || baseUrl.username || baseUrl.password || baseUrl.search || baseUrl.hash) {
    throw new Error('Expected a plain HTTPS package base');
  }
  baseUrl.pathname = `${baseUrl.pathname.replace(/\/$/, '')}/${tag}/`;
  const key = Buffer.from(publicKey, 'base64').toString('utf8');
  const previousManifest = JSON.parse(readFileSync(join(directory, 'latest.json'), 'utf8'));
  if (previousManifest.version !== version) throw new Error('GitHub manifest does not match the release tag');
  const assets = [];
  const signatures = {};
  const parts = {};
  mkdirSync(out, { recursive: true });
  for (const { asset } of updaterBundles(version)) {
    const sigName = `${asset}.sig`;
    const signature = readFileSync(join(directory, sigName), 'utf8');
    if (!verify(readFileSync(join(directory, asset)), Buffer.from(signature, 'base64').toString('utf8'), key)) {
      throw new Error(`${asset} does not verify with the configured Stable updater key`);
    }
    copyFileSync(join(directory, asset), join(out, asset));
    copyFileSync(join(directory, sigName), join(out, sigName));
    const split = splitLarge(out, asset, splitOptions);
    if (split) parts[asset] = split;
    assets.push(asset, sigName);
    signatures[sigName] = signature;
  }
  const result = manifest({
    version, commit: previousManifest.commit, baseUrl, assets, signatures, pubDate,
    requireVersion: true, label: `Stable ${tag}`, notes: previousManifest.notes, parts,
  });
  writeFileSync(join(out, 'latest.json'), JSON.stringify({
    ...result, tag_name: tag, published_at: pubDate.toISOString(),
  }, null, 2) + '\n');
}

if (isMain(import.meta.url)) {
  const [releaseFile, packageBase, directory, out] = process.argv.slice(2);
  const config = JSON.parse(readFileSync('crates/mochi-launcher/tauri.conf.json', 'utf8'));
  prepareStable(JSON.parse(readFileSync(releaseFile, 'utf8')), packageBase, directory, out,
    config.plugins.updater.pubkey);
}
