#!/usr/bin/env node
// A minisign signer and key generator on node:crypto, for signing exchange plugin packages.
// Signatures are the prehashed `ED` kind minisign writes by default: Ed25519 over the BLAKE2b-512
// hash of the message, plus the global signature over the signature and the trusted comment.
// The Rust core verifies them with `minisign-verify` (crates/mochi-plugin-host/src/package.rs).
//
//   node scripts/minisign.mjs keygen --secret <file> --public <file>
//
// The secret key file is minisign's own format, unencrypted (as `minisign -G -W` writes it).
// Encrypted minisign keys are refused rather than half-supported: their scrypt parameters are
// libsodium's, which node:crypto does not reproduce.
import {
  createHash,
  createPrivateKey,
  createPublicKey,
  generateKeyPairSync,
  randomBytes,
  sign as edSign,
  verify as edVerify,
} from 'node:crypto';
import { writeFileSync } from 'node:fs';
import { parseArgs } from 'node:util';
import { cliPath } from './cli-paths.mjs';
import { isMain } from './is-main.mjs';

const KEY_ALG = Buffer.from('Ed');
const PREHASHED_ALG = Buffer.from('ED');
const CHECKSUM_ALG = Buffer.from('B2');
const NO_KDF = Buffer.from([0, 0]);

// BLAKE2b (RFC 7693). node:crypto has only the 64-byte BLAKE2b, and the secret key file's
// checksum is the 32-byte one, which is a different hash rather than a truncation.
const MASK = (1n << 64n) - 1n;
const IV = [
  0x6a09e667f3bcc908n, 0xbb67ae8584caa73bn, 0x3c6ef372fe94f82bn, 0xa54ff53a5f1d36f1n,
  0x510e527fade682d1n, 0x9b05688c2b3e6c1fn, 0x1f83d9abfb41bd6bn, 0x5be0cd19137e2179n,
];
const SIGMA = [
  [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
  [14, 10, 4, 8, 9, 15, 13, 6, 1, 12, 0, 2, 11, 7, 5, 3],
  [11, 8, 12, 0, 5, 2, 15, 13, 10, 14, 3, 6, 7, 1, 9, 4],
  [7, 9, 3, 1, 13, 12, 11, 14, 2, 6, 5, 10, 4, 0, 15, 8],
  [9, 0, 5, 7, 2, 4, 10, 15, 14, 1, 11, 12, 6, 8, 3, 13],
  [2, 12, 6, 10, 0, 11, 8, 3, 4, 13, 7, 5, 15, 14, 1, 9],
  [12, 5, 1, 15, 14, 13, 4, 10, 0, 7, 6, 3, 9, 2, 8, 11],
  [13, 11, 7, 14, 12, 1, 3, 9, 5, 0, 15, 4, 8, 6, 2, 10],
  [6, 15, 14, 9, 11, 3, 0, 8, 12, 2, 13, 7, 1, 4, 10, 5],
  [10, 2, 8, 4, 7, 6, 1, 5, 15, 11, 9, 14, 3, 12, 13, 0],
];
const rotr = (x, n) => ((x >> n) | (x << (64n - n))) & MASK;

function compress(h, block, t, last) {
  const m = [];
  for (let i = 0; i < 16; i++) m.push(block.readBigUInt64LE(i * 8));
  const v = [...h, ...IV];
  v[12] ^= t & MASK;
  v[13] ^= t >> 64n;
  if (last) v[14] ^= MASK;
  const g = (a, b, c, d, x, y) => {
    v[a] = (v[a] + v[b] + x) & MASK;
    v[d] = rotr(v[d] ^ v[a], 32n);
    v[c] = (v[c] + v[d]) & MASK;
    v[b] = rotr(v[b] ^ v[c], 24n);
    v[a] = (v[a] + v[b] + y) & MASK;
    v[d] = rotr(v[d] ^ v[a], 16n);
    v[c] = (v[c] + v[d]) & MASK;
    v[b] = rotr(v[b] ^ v[c], 63n);
  };
  for (let round = 0; round < 12; round++) {
    const s = SIGMA[round % 10];
    g(0, 4, 8, 12, m[s[0]], m[s[1]]);
    g(1, 5, 9, 13, m[s[2]], m[s[3]]);
    g(2, 6, 10, 14, m[s[4]], m[s[5]]);
    g(3, 7, 11, 15, m[s[6]], m[s[7]]);
    g(0, 5, 10, 15, m[s[8]], m[s[9]]);
    g(1, 6, 11, 12, m[s[10]], m[s[11]]);
    g(2, 7, 8, 13, m[s[12]], m[s[13]]);
    g(3, 4, 9, 14, m[s[14]], m[s[15]]);
  }
  for (let i = 0; i < 8; i++) h[i] ^= v[i] ^ v[i + 8];
}

/** Unkeyed BLAKE2b with an `outLen`-byte digest (1 to 64). */
export function blake2b(data, outLen) {
  const h = [...IV];
  h[0] ^= 0x01010000n ^ BigInt(outLen);
  const blocks = Math.max(1, Math.ceil(data.length / 128));
  for (let i = 0; i < blocks; i++) {
    const block = Buffer.alloc(128);
    data.copy(block, 0, i * 128, Math.min(data.length, (i + 1) * 128));
    const last = i === blocks - 1;
    compress(h, block, BigInt(last ? data.length : (i + 1) * 128), last);
  }
  const out = Buffer.alloc(64);
  h.forEach((word, i) => out.writeBigUInt64LE(word, i * 8));
  return out.subarray(0, outLen);
}

/** The key id as minisign prints it: the 8 bytes read as a little-endian number, upper hex. */
export function keyIdHex(keyId) {
  return Buffer.from(keyId).reverse().toString('hex').toUpperCase();
}

const privateKeyOf = ({ seed, publicKey }) =>
  createPrivateKey({
    key: { kty: 'OKP', crv: 'Ed25519', d: seed.toString('base64url'), x: publicKey.toString('base64url') },
    format: 'jwk',
  });
const publicKeyOf = (publicKey) =>
  createPublicKey({ key: { kty: 'OKP', crv: 'Ed25519', x: publicKey.toString('base64url') }, format: 'jwk' });

/** A new key: `{ keyId, publicKey, seed }`, 8, 32 and 32 bytes. The seed is the secret. */
export function generateKey() {
  const { privateKey } = generateKeyPairSync('ed25519');
  const jwk = privateKey.export({ format: 'jwk' });
  return {
    keyId: randomBytes(8),
    publicKey: Buffer.from(jwk.x, 'base64url'),
    seed: Buffer.from(jwk.d, 'base64url'),
  };
}

/** The public key file's text: an untrusted comment naming the key id, then the key. */
export function publicKeyText(publicKey, keyId) {
  const line = Buffer.concat([KEY_ALG, keyId, publicKey]).toString('base64');
  return `untrusted comment: minisign public key: ${keyIdHex(keyId)}\n${line}\n`;
}

/** The minisign signature text of `message` (a Buffer), prehashed. */
export function sign(message, secret, trustedComment) {
  if (trustedComment.includes('\n')) throw new Error('a trusted comment is one line');
  const key = privateKeyOf(secret);
  const signature = edSign(null, createHash('blake2b512').update(message).digest(), key);
  const global = edSign(null, Buffer.concat([signature, Buffer.from(trustedComment)]), key);
  return [
    `untrusted comment: signature from minisign secret key ${keyIdHex(secret.keyId)}`,
    Buffer.concat([PREHASHED_ALG, secret.keyId, signature]).toString('base64'),
    `trusted comment: ${trustedComment}`,
    global.toString('base64'),
    '',
  ].join('\n');
}

/** Whether `signatureText` is a prehashed signature of `message` by the key in `publicKeyText`. */
export function verify(message, signatureText, keyText) {
  const keyBin = Buffer.from(keyText.split('\n')[1] ?? '', 'base64');
  const [, box64, trusted, global64] = signatureText.split('\n');
  const box = Buffer.from(box64 ?? '', 'base64');
  if (keyBin.length !== 42 || box.length !== 74 || !trusted?.startsWith('trusted comment: ')) return false;
  if (!box.subarray(0, 2).equals(PREHASHED_ALG) || !box.subarray(2, 10).equals(keyBin.subarray(2, 10))) return false;
  const key = publicKeyOf(keyBin.subarray(10));
  const signature = box.subarray(10);
  const hash = createHash('blake2b512').update(message).digest();
  const comment = Buffer.from(trusted.slice('trusted comment: '.length));
  return (
    edVerify(null, hash, key, signature) &&
    edVerify(null, Buffer.concat([signature, comment]), key, Buffer.from(global64 ?? '', 'base64'))
  );
}

const checksum = (keyId, secretKey) => blake2b(Buffer.concat([KEY_ALG, keyId, secretKey]), 32);

/**
 * The secret key file's text, minisign's layout with no encryption: algorithm, KDF (none),
 * checksum algorithm, an unused salt and limits, the key id, seed + public key, and a BLAKE2b-256
 * checksum of the algorithm, key id and secret key.
 */
export function secretKeyText(secret) {
  const secretKey = Buffer.concat([secret.seed, secret.publicKey]);
  const bin = Buffer.concat([
    KEY_ALG,
    NO_KDF,
    CHECKSUM_ALG,
    Buffer.alloc(32 + 8 + 8),
    secret.keyId,
    secretKey,
    checksum(secret.keyId, secretKey),
  ]);
  return `untrusted comment: minisign unencrypted secret key\n${bin.toString('base64')}\n`;
}

/** Reads a secret key file written by `secretKeyText` or `minisign -G -W`. */
export function parseSecretKey(text) {
  const bin = Buffer.from(text.split('\n')[1] ?? '', 'base64');
  if (bin.length !== 158 || !bin.subarray(0, 2).equals(KEY_ALG)) {
    throw new Error('not a minisign Ed25519 secret key');
  }
  if (!bin.subarray(2, 4).equals(NO_KDF)) {
    throw new Error('encrypted minisign secret keys are not supported; make an unencrypted one (minisign -G -W)');
  }
  const keyId = bin.subarray(54, 62);
  const secretKey = bin.subarray(62, 126);
  if (!checksum(keyId, secretKey).equals(bin.subarray(126, 158))) {
    throw new Error('the secret key checksum does not match');
  }
  const secret = { keyId: Buffer.from(keyId), seed: Buffer.from(secretKey.subarray(0, 32)), publicKey: Buffer.from(secretKey.subarray(32)) };
  const derived = createPublicKey(privateKeyOf(secret)).export({ format: 'jwk' }).x;
  if (Buffer.from(derived, 'base64url').compare(secret.publicKey) !== 0) {
    throw new Error('the secret key does not match its public key');
  }
  return secret;
}

if (isMain(import.meta.url)) {
  const { positionals, values } = parseArgs({
    allowPositionals: true,
    options: { secret: { type: 'string' }, public: { type: 'string' } },
  });
  if (positionals[0] !== 'keygen' || !values.secret || !values.public) {
    console.error('usage: node scripts/minisign.mjs keygen --secret <file> --public <file>');
    process.exit(2);
  }
  const secretFile = cliPath('secret', values.secret);
  const publicFile = cliPath('public', values.public);
  const key = generateKey();
  // flag wx: never overwrite an existing key.
  writeFileSync(secretFile, secretKeyText(key), { mode: 0o600, flag: 'wx' });
  writeFileSync(publicFile, publicKeyText(key.publicKey, key.keyId), { flag: 'wx' });
  console.log(`key id ${keyIdHex(key.keyId)}`);
}
