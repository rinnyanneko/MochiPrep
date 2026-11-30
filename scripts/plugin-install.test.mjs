import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import { test } from 'node:test';
import { installThirdParty } from './plugin-install.mjs';

// A stand-in for mochi-server's session, upload and approve routes. `approved` says whether the
// key was approved before, in which case an upload installs at once.
async function fakeServer({ approved }) {
  const seen = [];
  const server = createServer(async (req, res) => {
    const chunks = [];
    for await (const chunk of req) chunks.push(chunk);
    const body = Buffer.concat(chunks).toString('utf8');
    seen.push({ method: req.method, url: req.url, auth: req.headers.authorization, type: req.headers['content-type'], body });
    res.setHeader('content-type', 'application/json');
    if (req.url === '/api/session') return res.end(JSON.stringify({ token: 'tok' }));
    if (req.headers.authorization !== 'Bearer tok') {
      res.statusCode = 401;
      return res.end(JSON.stringify({ error: 'Unauthorized' }));
    }
    if (req.url === '/api/exchange-plugins/upload') {
      const installed = { id: 'okx', version: '0.1.1', keyId: 'ABCDEF0123456789' };
      return res.end(JSON.stringify(approved ? { installed } : { pending: { token: 'held', keyId: 'ABCDEF0123456789' } }));
    }
    if (req.url === '/api/exchange-plugins/approve') {
      const input = JSON.parse(body);
      if (input.confirmation !== 'TRUST ABCDEF0123456789') {
        res.statusCode = 400;
        return res.end(JSON.stringify({ error: 'Type exactly: TRUST ABCDEF0123456789' }));
      }
      return res.end(JSON.stringify({ installed: { id: 'okx', version: '0.1.1', keyId: 'ABCDEF0123456789' } }));
    }
    res.statusCode = 404;
    res.end(JSON.stringify({ error: 'Not found' }));
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  return { server, seen, port: server.address().port };
}

test('an upload held for approval is approved with TRUST <KEYID>', async () => {
  const { server, seen, port } = await fakeServer({ approved: false });
  const installed = await installThirdParty(port, '{"format":1}');
  assert.equal(installed.id, 'okx');
  const upload = seen.find((r) => r.url === '/api/exchange-plugins/upload');
  assert.equal(upload.type, 'application/octet-stream');
  assert.equal(upload.body, '{"format":1}');
  const approve = seen.find((r) => r.url === '/api/exchange-plugins/approve');
  assert.equal(approve.type, 'application/json');
  assert.deepEqual(JSON.parse(approve.body), { token: 'held', confirmation: 'TRUST ABCDEF0123456789' });
  server.close();
});

test('an upload under a key approved before installs without another approval', async () => {
  const { server, seen, port } = await fakeServer({ approved: true });
  assert.equal((await installThirdParty(port, '{}')).version, '0.1.1');
  assert.equal(seen.some((r) => r.url === '/api/exchange-plugins/approve'), false);
  server.close();
});

test('a refused request names the route and the server error', async () => {
  const { server, port } = await fakeServer({ approved: false });
  server.removeAllListeners('request');
  server.on('request', (req, res) => {
    res.statusCode = req.url === '/api/session' ? 200 : 400;
    res.setHeader('content-type', 'application/json');
    res.end(JSON.stringify(req.url === '/api/session' ? { token: 'tok' } : { error: 'not a package' }));
  });
  await assert.rejects(installThirdParty(port, 'x'), /upload.*400.*not a package/);
  server.close();
});
