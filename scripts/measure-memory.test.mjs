import assert from 'node:assert/strict';
import { test } from 'node:test';
import { gateFailures, latestFeedState, liveFeedOf, memoryParts, parseArgs, pluginId, pluginsNotRunning, PLUGIN_GATE_MIB, pickBackendPid, parseFootprint, parseProcStatus, parseWorkingSet, watchLiveFeed } from './measure-memory.mjs';

test('parseFootprint reads the phys_footprint line in KB and MB', () => {
  const kb = 'Footprint: 14 MB\n\n  Dirty  Clean\n\nmochi-server [123]: 64-bit    Footprint: 14 MB (16384 bytes per page)\n';
  assert.equal(parseFootprint(kb), 14 * 1024 * 1024);
  assert.equal(parseFootprint('phys_footprint: 8192 KB\n'), 8192 * 1024);
  assert.equal(parseFootprint('phys_footprint: 12.5 MB\n'), 12.5 * 1024 * 1024);
  assert.throws(() => parseFootprint('nothing here'));
});

test('parseProcStatus reads VmRSS in kB', () => {
  const sample = 'Name:\tmochi-server\nVmPeak:\t  99999 kB\nVmRSS:\t  12345 kB\nThreads:\t4\n';
  assert.equal(parseProcStatus(sample), 12345 * 1024);
  assert.throws(() => parseProcStatus('Name:\tx\n'));
});

test('parseWorkingSet reads the PowerShell integer', () => {
  assert.equal(parseWorkingSet('19333120\r\n'), 19333120);
  assert.throws(() => parseWorkingSet('Get-Process : Cannot find a process'));
});

test('gateFailures', () => {
  const win = { target: 'win32-x64', metric: 'workingSet' };
  assert.deepEqual(gateFailures({ ...win, mib: 18.4, liveFeed: 'connected' }), []);
  assert.deepEqual(gateFailures({ ...win, mib: 30.2, liveFeed: 'connected' }), []);
  const over = gateFailures({ ...win, mib: 33, liveFeed: 'connected' });
  assert.equal(over.length, 1);
  assert.match(over[0], /32 MiB/);
  const feed = gateFailures({ ...win, mib: 18.4, liveFeed: 'degraded' });
  assert.equal(feed.length, 1);
  assert.match(feed[0], /degraded/);
  // Every other target only reports, Windows ARM64 included.
  assert.deepEqual(gateFailures({ target: 'win32-arm64', metric: 'workingSet', mib: 30, liveFeed: 'degraded' }), []);
  assert.deepEqual(gateFailures({ target: 'linux-x64', metric: 'rss', mib: 90, liveFeed: 'connected' }), []);
});

test('liveFeedOf ignores malformed and unrelated messages', () => {
  const feed = (source, state) => `data: ${JSON.stringify({ type: 'feed', status: { source, state } })}`;
  assert.equal(liveFeedOf(feed('LIVE', 'CONNECTED')), 'connected');
  assert.equal(liveFeedOf(feed('LIVE', 'DEGRADED')), 'degraded');
  assert.equal(liveFeedOf(feed('REPLAY', 'OFFLINE_REPLAY')), undefined);
  assert.equal(liveFeedOf('data: {not json'), undefined);
  assert.equal(liveFeedOf(': heartbeat'), undefined);
});

test('pickBackendPid refuses to fall back to the launcher', () => {
  assert.equal(pickBackendPid([10, 11, 12], 10, (pid) => pid === 12), 12);
  assert.throws(() => pickBackendPid([10, 11], 10, () => false), /no mochi-server/);
});

test('latestFeedState reports the last state, so a later drop wins', () => {
  const feed = (status) => `data: ${JSON.stringify({ type: 'feed', status: { source: 'LIVE', state: status } })}`;
  assert.equal(latestFeedState([feed('CONNECTING'), feed('CONNECTED')]), 'connected');
  assert.equal(latestFeedState([feed('CONNECTED'), ': heartbeat', feed('DEGRADED')]), 'degraded');
  assert.equal(latestFeedState([': heartbeat'], 'connected'), 'connected');
  assert.equal(latestFeedState([]), 'unknown');
});

// A stand-in for mochi-server's /api/session and /api/events: it reports the LIVE feed as
// connected, then either keeps the stream open or ends it, as a dropped network would.
async function fakeServer({ endStream }) {
  const { createServer } = await import('node:http');
  const server = createServer((req, res) => {
    if (req.url === '/api/session') {
      res.setHeader('content-type', 'application/json');
      res.end(JSON.stringify({ token: 't' }));
      return;
    }
    res.writeHead(200, { 'content-type': 'text/event-stream' });
    res.write(`data: ${JSON.stringify({ type: 'feed', status: { source: 'LIVE', state: 'CONNECTED' } })}\n\n`);
    if (endStream) setTimeout(() => res.end(), 50);
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  return server;
}

test('watchLiveFeed keeps connected while the stream stays open', async () => {
  const server = await fakeServer({ endStream: false });
  const feed = watchLiveFeed(server.address().port);
  await feed.settled;
  await new Promise((resolve) => setTimeout(resolve, 150));
  assert.equal(feed.state(), 'connected');
  feed.stop();
  server.closeAllConnections();
  server.close();
});

test('watchLiveFeed reports unknown once the stream ends before stop()', async () => {
  const server = await fakeServer({ endStream: true });
  const feed = watchLiveFeed(server.address().port);
  await feed.settled;
  await new Promise((resolve) => setTimeout(resolve, 150));
  // The last message said connected, but nothing watched the feed at sampling time.
  assert.equal(feed.state(), 'unknown');
  assert.ok(gateFailures({ target: 'win32-x64', metric: 'workingSet', mib: 19, liveFeed: feed.state() }).length > 0);
  feed.stop();
  server.close();
});

test('parseArgs refuses --binary with --pid and needs the launcher port with --pid', () => {
  assert.throws(() => parseArgs(['--binary', 'x', '--pid', '12', '--port', '8787']), /cannot be combined/);
  assert.throws(() => parseArgs(['--pid', '12']), /--port/);
  assert.equal(parseArgs(['--pid', '12', '--port', '8787']).port, 8787);
  assert.equal(parseArgs(['--binary', 'x']).port, 8987);
  assert.throws(() => parseArgs(['--binary', 'x', '--idle', 'abc']), /whole number/);
});

const MIB = 1024 * 1024;
const win = { target: 'win32-x64', metric: 'workingSet', liveFeed: 'connected' };
const plugin = (mib) => ({ name: 'plugin', bytes: mib * MIB });
/** A --plugin report as main() writes it: `mib` is the backend's. */
const pluginReport = (backendMib, ...pluginMibs) => {
  const parts = memoryParts(backendMib * MIB, pluginMibs.map(plugin));
  return { ...win, mib: parts.backend.mib, ...parts };
};

test('with plugins the report has the backend, each plugin process and the total', () => {
  const sizes = memoryParts(20 * MIB, [plugin(5), { name: 'other', bytes: 3 * MIB }]);
  assert.deepEqual(sizes.backend, { bytes: 20 * MIB, mib: 20 });
  assert.deepEqual(sizes.plugins, [
    { name: 'plugin', bytes: 5 * MIB, mib: 5 },
    { name: 'other', bytes: 3 * MIB, mib: 3 },
  ]);
  assert.deepEqual(sizes.total, { bytes: 28 * MIB, mib: 28 });
  assert.deepEqual(memoryParts(MIB, []).total, { bytes: MIB, mib: 1 });
});

test('the backend over its 32 MiB budget fails the gate', () => {
  const failures = gateFailures(pluginReport(33, 15));
  assert.deepEqual(failures, ['backend working set 33 MiB is over the 32 MiB limit']);
  assert.equal(PLUGIN_GATE_MIB, 20);
});

test('one plugin process over its 20 MiB budget fails the gate', () => {
  assert.deepEqual(gateFailures(pluginReport(15, 12, 21)), ['plugin process "plugin" working set 21 MiB is over the 20 MiB limit']);
});

test('a total over 32 MiB passes while the backend and every plugin are under their budgets', () => {
  const report = pluginReport(16, 18);
  assert.equal(report.total.mib, 34);
  assert.deepEqual(gateFailures(report), []);
});

test('measured with --plugin but nothing ran under the backend fails the gate', () => {
  assert.deepEqual(gateFailures(pluginReport(15)), ['no plugin process was running']);
});

test('parseArgs takes --plugin only with --binary', () => {
  assert.equal(parseArgs(['--binary', 'x', '--plugin', 'okx.mochiplugin']).plugin, 'okx.mochiplugin');
  assert.equal(parseArgs(['--binary', 'x']).plugin, undefined);
  assert.throws(() => parseArgs(['--pid', '12', '--port', '8787', '--plugin', 'p']), /--plugin needs --binary/);
});

test('a plugin that is not running is named, and running Bybit and Binance plugins are measured and gated like OKX', () => {
  const okx = { name: 'mochi-exchange-okx', bytes: 15 * MIB };
  const bybit = { name: 'mochi-exchange-bybit', bytes: 12 * MIB };
  const binance = { name: 'mochi-exchange-binance', bytes: 13 * MIB };
  assert.deepEqual(pluginsNotRunning([okx]), ['bybit', 'binance']);
  assert.deepEqual(pluginsNotRunning([okx, bybit]), ['binance']);
  assert.deepEqual(pluginsNotRunning([okx, bybit, binance]), []);
  assert.deepEqual(pluginsNotRunning([]), ['okx', 'bybit', 'binance']);
  // The Windows process name has no .exe, and nothing else matches by prefix.
  assert.deepEqual(pluginsNotRunning([{ name: 'mochi-exchange-okx2', bytes: 1 }]), ['okx', 'bybit', 'binance']);
  const running = memoryParts(20 * MIB, [okx, bybit, binance]);
  assert.deepEqual(running.notRunning, []);
  assert.deepEqual(running.total, { bytes: 60 * MIB, mib: 60 });
  assert.deepEqual(gateFailures({ ...win, mib: 20, ...running }), []);
  const heavy = memoryParts(20 * MIB, [okx, bybit, { ...binance, bytes: 21 * MIB }]);
  assert.deepEqual(gateFailures({ ...win, mib: 20, ...heavy }), ['plugin process "mochi-exchange-binance" working set 21 MiB is over the 20 MiB limit']);
  // Not running is not a failure.
  assert.deepEqual(gateFailures({ ...win, mib: 20, ...memoryParts(20 * MIB, [okx]) }), []);
});

test('an installed plugin runs as "plugin": its id comes from the plugins/<id>/ path segment', () => {
  assert.equal(pluginId('plugin', String.raw`C:\Users\x\AppData\Roaming\mochi\plugins\okx\0.1.1\plugin.exe`), 'okx');
  assert.equal(pluginId('plugin', '/home/x/.local/share/mochi/plugins/bybit/0.1.0/plugin'), 'bybit');
  assert.equal(pluginId('plugin', '/home/x/.local/share/mochi/plugins/binance/0.1.1/plugin'), 'binance');
  assert.equal(pluginId('mochi-exchange-binance', ''), 'binance');
  assert.equal(pluginId('mochi-exchange-okx', ''), 'okx');
  assert.equal(pluginId('plugin', String.raw`C:\tools\plugin.exe`), undefined);
  const installed = { id: 'okx', name: 'plugin', bytes: MIB };
  assert.deepEqual(pluginsNotRunning([installed]), ['bybit', 'binance']);
  assert.equal(memoryParts(MIB, [installed]).plugins[0].id, 'okx');
});
