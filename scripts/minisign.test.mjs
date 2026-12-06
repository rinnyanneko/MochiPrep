import assert from 'node:assert/strict';
import { createHash, createPublicKey, verify as edVerify } from 'node:crypto';
import { test } from 'node:test';
import {
  blake2b,
  generateKey,
  keyIdHex,
  parseSecretKey,
  publicKeyText,
  secretKeyText,
  sign,
  verify,
} from './minisign.mjs';

const rawPublicKey = (pk) =>
  createPublicKey({ key: { kty: 'OKP', crv: 'Ed25519', x: pk.toString('base64url') }, format: 'jwk' });

test('blake2b matches node for 64 bytes and the reference vector for 32', () => {
  for (const input of ['', 'abc', 'x'.repeat(300)]) {
    assert.equal(blake2b(Buffer.from(input), 64).toString('hex'), createHash('blake2b512').update(input).digest('hex'));
  }
  // BLAKE2b-256 of the empty string, as the reference implementation gives it.
  assert.equal(
    blake2b(Buffer.alloc(0), 32).toString('hex'),
    '0e5751c026e543b2e8ab2eb06099daa1d1e5df47778f7787faab45cdf12fe3a8',
  );
});

test('a signature verifies with node:crypto as prehashed ED', () => {
  const key = generateKey();
  const message = Buffer.from('{"id":"okx"}\n');
  const text = sign(message, key, 'timestamp:1764288000\tfile:manifest.json');
  const lines = text.split('\n');
  assert.equal(lines.length, 5);
  assert.equal(lines[4], '');
  assert.match(lines[0], /^untrusted comment: /);
  assert.equal(lines[2], 'trusted comment: timestamp:1764288000\tfile:manifest.json');

  const box = Buffer.from(lines[1], 'base64');
  assert.equal(box.length, 74);
  assert.equal(box.subarray(0, 2).toString(), 'ED');
  assert.deepEqual(box.subarray(2, 10), key.keyId);
  const pk = rawPublicKey(key.publicKey);
  const hash = createHash('blake2b512').update(message).digest();
  assert.ok(edVerify(null, hash, pk, box.subarray(10)));
  const global = Buffer.concat([box.subarray(10), Buffer.from('timestamp:1764288000\tfile:manifest.json')]);
  assert.ok(edVerify(null, global, pk, Buffer.from(lines[3], 'base64')));

  const pub = publicKeyText(key.publicKey, key.keyId);
  assert.ok(verify(message, text, pub));
  assert.ok(!verify(Buffer.from('{"id":"okz"}\n'), text, pub));
  assert.ok(!verify(message, text, publicKeyText(generateKey().publicKey, key.keyId)));
});

test('the key id is in the public key text', () => {
  const key = generateKey();
  const id = keyIdHex(key.keyId);
  assert.match(id, /^[0-9A-F]{16}$/);
  // minisign prints the id as a little-endian number.
  assert.equal(id, Buffer.from(key.keyId).reverse().toString('hex').toUpperCase());
  const [comment, line, end] = publicKeyText(key.publicKey, key.keyId).split('\n');
  assert.equal(comment, `untrusted comment: minisign public key: ${id}`);
  assert.equal(end, '');
  const bin = Buffer.from(line, 'base64');
  assert.equal(bin.length, 42);
  assert.equal(bin.subarray(0, 2).toString(), 'Ed');
  assert.deepEqual(bin.subarray(2, 10), key.keyId);
  assert.deepEqual(bin.subarray(10), key.publicKey);
});

test('the official updater key parses as a minisign public key', () => {
  const pub = Buffer.from(
    'dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDEwRDU5MUFFOUI2RThBMTcKUldRWGltNmJycEhWRUR5WEY3QVZvejFWaWs2N2MycExtVEtXTWh1cEMzMHFFY3VWaW9yZkZQY1UK',
    'base64',
  ).toString();
  const [comment, line] = pub.split('\n');
  const bin = Buffer.from(line, 'base64');
  assert.equal(comment, `untrusted comment: minisign public key: ${keyIdHex(bin.subarray(2, 10))}`);
});

test('a secret key file round-trips and refuses tampering and encryption', () => {
  const key = generateKey();
  const text = secretKeyText(key);
  const back = parseSecretKey(text);
  assert.deepEqual(back.keyId, key.keyId);
  assert.deepEqual(back.publicKey, key.publicKey);
  assert.deepEqual(back.seed, key.seed);

  const [comment, line] = text.split('\n');
  const bin = Buffer.from(line, 'base64');
  const flipped = Buffer.from(bin);
  flipped[60] ^= 1;
  assert.throws(() => parseSecretKey(`${comment}\n${flipped.toString('base64')}\n`), /checksum/);
  const encrypted = Buffer.from(bin);
  encrypted.write('Sc', 2);
  assert.throws(() => parseSecretKey(`${comment}\n${encrypted.toString('base64')}\n`), /encrypted/);
});
