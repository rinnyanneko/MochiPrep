// Splits an updater bundle too large for one upload to the Forgejo update host, which sits
// behind a proxy that refuses request bodies over 100 MB. The launcher fetches the parts listed
// in the manifest, joins them and checks the whole bundle's signature
// (crates/mochi-launcher-core/src/update_parts.rs).
import { closeSync, openSync, readSync, statSync, unlinkSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

/** Bundles above this are split. Below 100 MB (95.4 MiB), with room for the request's headers. */
export const SPLIT_ABOVE = 90 * 1024 * 1024;
/** The size of every part but the last. */
export const PART_SIZE = 64 * 1024 * 1024;
/** The launcher refuses more parts than this (`MAX_PARTS` there). */
export const MAX_PARTS = 8;

/**
 * Replaces `directory/asset` with `asset.part1`, `asset.part2`, ... when it is larger than
 * `splitAbove`, and returns the parts as `{ name, size }`; returns null for a bundle left whole.
 */
export function splitLarge(directory, asset, { splitAbove = SPLIT_ABOVE, partSize = PART_SIZE } = {}) {
  const path = join(directory, asset);
  const { size } = statSync(path);
  if (size <= splitAbove) return null;
  const count = Math.ceil(size / partSize);
  if (count > MAX_PARTS) throw new Error(`${asset} would need ${count} parts; the launcher takes ${MAX_PARTS}`);
  const parts = [];
  const fd = openSync(path, 'r');
  try {
    for (let index = 0; index < count; index += 1) {
      const length = Math.min(partSize, size - index * partSize);
      const buffer = Buffer.alloc(length);
      let read = 0;
      while (read < length) {
        const n = readSync(fd, buffer, read, length - read, index * partSize + read);
        if (n === 0) throw new Error(`${asset} ended early`);
        read += n;
      }
      const name = `${asset}.part${index + 1}`;
      writeFileSync(join(directory, name), buffer);
      parts.push({ name, size: length });
    }
  } finally {
    closeSync(fd);
  }
  // Only the parts are uploaded: the whole file is what the upload limit refuses.
  unlinkSync(path);
  return parts;
}
