#!/usr/bin/env node
// Measures the resident memory of the Rust backend and its plugin processes with the interface
// closed, so the release gates (on Windows x86_64, with the live OKX feed connected: the backend
// <= 32 MiB working set, each running plugin process <= 20 MiB) are numbers rather than beliefs. No dependencies: it runs on any machine that can run the release.
//
//   node scripts/measure-memory.mjs --binary <path> [--plugin <okx package>] [--port 8987] [--idle 12] [--out report.json] [--gate]
//   node scripts/measure-memory.mjs --pid <launcher pid> --port <launcher backend port> [--idle 12] [--out ...]
//
// With --pid the backend was started by the launcher (not by this script, so --binary is refused):
// the script reads the token and feed from --port, which must be the port in the launcher's
// settings (8787 unless changed), reports the launcher's mochi-server child as the backend and
// adds the whole launcher process tree as `launcherTree`.
//
// With --plugin the OKX plugin package is signed with a fresh key, uploaded and approved through
// the API as a third-party plugin, so the live feed runs in its own process as it does for the
// owner. The report then has `backend`, `plugins` (each process under the backend, by name) and
// `total`. The budgets are split: the backend is gated at GATE_MIB and each plugin process at
// PLUGIN_GATE_MIB. The total is reported, not gated: each process's working set counts the shared
// libraries it maps (TLS, HTTP, the runtime) again, so a sum double-counts what a second process
// shares. `bytes` and `mib` stay the backend's, as before plugins. Without --plugin only the
// backend is measured.
//
// The feed must still be connected when memory is sampled: if the event stream ends early the
// feed is reported as `unknown`, which fails the gate.
//
// The report's `target` is Node's `<platform>-<arch>` (win32-x64, linux-arm64, darwin-arm64...).
//
// Exit codes: 0 a number was read, 1 the backend did not start or nothing could be read,
// 2 (only with --gate) a win32-x64 gate failed.
import { execFileSync, spawn } from 'node:child_process';
import { mkdtempSync, readFileSync, readdirSync, readlinkSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { isMain } from './is-main.mjs';
import { generateKey } from './minisign.mjs';
import { installThirdParty } from './plugin-install.mjs';
import { resignPackage } from './plugin-package.mjs';

// 20 MiB until 2026-11-22, when the built-in pairs went from three to ten: each replay tape holds
// 18 days of one-minute bars in memory, and the release measured 30.2 MiB with the live feed on.
export const GATE_MIB = 32;
// Each plugin process on its own (owner's decision, 2026-11-29). The OKX plugin measured about
// 17.8 MiB working set (7 MiB private) with the live feed connected.
export const PLUGIN_GATE_MIB = 20;
// The budget was set and measured on Windows x86_64 only; Windows ARM64 is reported.
export const GATED_TARGET = 'win32-x64';
const READY_PREFIX = 'MochiPrep backend on http://127.0.0.1:';
const MIB = 1024 * 1024;

// ---- Parsers (pure, tested) -------------------------------------------------------------

/** `footprint <pid>` on macOS: the `phys_footprint` line, or the `Footprint:` summary line. */
export function parseFootprint(text) {
  const pattern = (label) => new RegExp(String.raw`${label}:\s*([\d.]+)\s*(KB|MB|GB|bytes?)`, 'i');
  const match = pattern('phys_footprint').exec(text) ?? pattern('Footprint').exec(text);
  if (!match) throw new Error('no footprint line in output');
  const unit = match[2].toUpperCase();
  const scale = { KB: 1024, MB: MIB, GB: 1024 * MIB }[unit] ?? 1;
  return Math.round(Number(match[1]) * scale);
}

/** `/proc/<pid>/status` on Linux: `VmRSS:  12345 kB`. */
export function parseProcStatus(text) {
  const match = /^VmRSS:\s*(\d+)\s*kB/im.exec(text);
  if (!match) throw new Error('no VmRSS line in /proc status');
  return Number(match[1]) * 1024;
}

/** PowerShell `(Get-Process -Id N).WorkingSet64`: a bare integer. */
export function parseWorkingSet(text) {
  const trimmed = text.trim();
  if (!/^\d+$/.test(trimmed)) throw new Error(`not a working set integer: ${trimmed.slice(0, 80)}`);
  return Number(trimmed);
}

/** Reasons the win32-x64 gate fails; empty for every other target, where the number is only reported. */
export function gateFailures(report) {
  if (report.target !== GATED_TARGET) return [];
  const failures = [];
  // The backend's own number: with plugins the total is reported, never gated.
  const backend = report.backend?.mib ?? report.mib;
  if (backend > GATE_MIB) failures.push(`backend working set ${backend} MiB is over the ${GATE_MIB} MiB limit`);
  if (Array.isArray(report.plugins)) {
    if (report.plugins.length === 0) failures.push('no plugin process was running');
    for (const plugin of report.plugins) {
      if (plugin.mib > PLUGIN_GATE_MIB) {
        failures.push(`plugin process "${plugin.name}" working set ${plugin.mib} MiB is over the ${PLUGIN_GATE_MIB} MiB limit`);
      }
    }
  }
  if (report.liveFeed !== 'connected') failures.push(`live OKX feed was ${report.liveFeed}, not connected`);
  return failures;
}

// The exchange plugins, by the id in `mochi-exchange-<id>`, the program each one runs as.
export const PLUGIN_IDS = ['okx', 'bybit', 'binance'];

/**
 * The ids in PLUGIN_IDS with no process among `plugins`. A plugin only runs while an account of
 * its exchange is connected, so Bybit and Binance are usually "not running" here; that is reported,
 * not a gate failure, and a running one is measured and gated like any other plugin process.
 */
export function pluginsNotRunning(plugins) {
  return PLUGIN_IDS.filter((id) => !plugins.some((plugin) => (plugin.id ?? pluginId(plugin.name, '')) === id));
}

/**
 * The exchange id of a plugin process. An installed plugin runs as `<data>/plugins/<id>/<version>/plugin`,
 * so its path names it; a dev run is a program called `mochi-exchange-<id>`. Undefined for anything else.
 */
export function pluginId(name, exePath) {
  const installed = /[\\/]plugins[\\/]([a-z0-9_-]+)[\\/]/i.exec(exePath ?? '');
  if (installed) return installed[1].toLowerCase();
  const dev = /mochi-exchange-([a-z0-9_]+)/i.exec(name ?? '');
  return dev ? dev[1].toLowerCase() : undefined;
}

/** The backend, each plugin process (`{ name, bytes }`), the plugins not running and the sum, each also in MiB. */
export function memoryParts(backendBytes, plugins) {
  const total = plugins.reduce((sum, plugin) => sum + plugin.bytes, backendBytes);
  return {
    notRunning: pluginsNotRunning(plugins),
    backend: { bytes: backendBytes, mib: round(backendBytes / MIB) },
    plugins: plugins.map(({ id, name, bytes }) => ({ ...(id ? { id } : {}), name, bytes, mib: round(bytes / MIB) })),
    total: { bytes: total, mib: round(total / MIB) },
  };
}

/** The OKX feed state in one SSE message ("data: {...}"), or undefined for anything else, malformed JSON included. */
export function liveFeedOf(message) {
  if (!message.startsWith('data: ')) return undefined;
  try {
    const event = JSON.parse(message.slice(6));
    if (event.type !== 'feed' || event.status?.source !== 'LIVE') return undefined;
    return String(event.status.state).toLowerCase();
  } catch {
    return undefined;
  }
}

/** The launcher's mochi-server descendant. Never the launcher itself: that would report its memory as the backend's. */
export function pickBackendPid(members, launcherPid, isBackend) {
  const found = members.find((member) => member !== launcherPid && isBackend(member));
  if (found === undefined) throw new Error("no mochi-server process under pid " + launcherPid);
  return found;
}

// ---- Sampling ---------------------------------------------------------------------------

const round = (value) => Math.round(value * 100) / 100;
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

function metricName() {
  if (process.platform === 'win32') return 'workingSet';
  return process.platform === 'darwin' ? 'footprint' : 'rss';
}

// System tools are run by absolute path, not looked up on PATH, so a directory earlier on PATH
// cannot put another program in their place.
const SYSTEM_ROOT = process.env.SystemRoot || String.raw`C:\Windows`;
const POWERSHELL = join(SYSTEM_ROOT, 'System32', 'WindowsPowerShell', 'v1.0', 'powershell.exe');
const PS = '/bin/ps';
const FOOTPRINT = '/usr/bin/footprint';

function powershell(command) {
  return execFileSync(POWERSHELL, ['-NoProfile', '-Command', command], { encoding: 'utf8' });
}

function sampleBytes(pid) {
  switch (process.platform) {
    case 'win32':
      return parseWorkingSet(powershell(`(Get-Process -Id ${pid}).WorkingSet64`));
    case 'darwin':
      return parseFootprint(execFileSync(FOOTPRINT, [String(pid)], { encoding: 'utf8' }));
    default:
      return parseProcStatus(readFileSync(`/proc/${pid}/status`, 'utf8'));
  }
}

/** [parent, pid] pairs from `Get-CimInstance Win32_Process`. */
function windowsParentPairs() {
  const rows = JSON.parse(
    powershell('Get-CimInstance Win32_Process | Select-Object ProcessId,ParentProcessId | ConvertTo-Json -Compress'),
  );
  return [rows].flat().map((row) => [row.ParentProcessId, row.ProcessId]);
}

function macParentPairs() {
  const table = execFileSync(PS, ['-axo', 'pid=,ppid='], { encoding: 'utf8' });
  const pairs = [];
  for (const line of table.split('\n')) {
    const [pid, ppid] = line.trim().split(/\s+/).map(Number);
    if (pid) pairs.push([ppid, pid]);
  }
  return pairs;
}

function linuxParentPairs() {
  const pairs = [];
  for (const entry of readdirSync('/proc')) {
    if (!/^\d+$/.test(entry)) continue;
    try {
      // The command name is parenthesised and may hold spaces, so split after the last ")".
      const stat = readFileSync(`/proc/${entry}/stat`, 'utf8');
      pairs.push([Number(stat.slice(stat.lastIndexOf(')') + 2).split(' ')[1]), Number(entry)]);
    } catch {
      // The process exited between listing and reading.
    }
  }
  return pairs;
}

/** Direct children of every pid, as `Map<parent, pid[]>`. */
function childMap() {
  const platformPairs = { win32: windowsParentPairs, darwin: macParentPairs };
  const pairs = (platformPairs[process.platform] ?? linuxParentPairs)();
  const map = new Map();
  for (const [parent, pid] of pairs) map.set(parent, [...(map.get(parent) ?? []), pid]);
  return map;
}

function treePids(root) {
  const children = childMap();
  const out = [];
  const queue = [root];
  while (queue.length) {
    const pid = queue.shift();
    out.push(pid);
    queue.push(...(children.get(pid) ?? []));
  }
  return out;
}

function launcherTree(pids) {
  let bytes = 0;
  let processes = 0;
  for (const member of pids) {
    try {
      bytes += sampleBytes(member);
      processes += 1;
    } catch {
      // A short-lived helper that exited mid-measurement does not count.
    }
  }
  return { bytes, mib: round(bytes / MIB), processes };
}

function processName(pid) {
  const name =
    process.platform === 'win32'
      ? powershell(`(Get-Process -Id ${pid}).ProcessName`)
      : execFileSync(PS, ['-o', 'comm=', '-p', String(pid)], { encoding: 'utf8' });
  return name.trim();
}

/** The executable's full path, or '' when it cannot be read. */
function processPath(pid) {
  try {
    if (process.platform === 'win32') return powershell(`(Get-Process -Id ${pid}).Path`).trim();
    if (process.platform === 'darwin') return execFileSync(PS, ['-o', 'args=', '-p', String(pid)], { encoding: 'utf8' }).trim();
    return readlinkSync(`/proc/${pid}/exe`);
  } catch {
    return '';
  }
}

function isMochiServer(pid) {
  try {
    return /mochi-server/i.test(processName(pid));
  } catch {
    return false;
  }
}

/** Every process under `backendPid`, as `{ name, bytes }`; one that exits mid-measurement is left out. */
function samplePlugins(backendPid) {
  const plugins = [];
  for (const member of treePids(backendPid).filter((pid) => pid !== backendPid)) {
    try {
      const name = processName(member);
      plugins.push({ id: pluginId(name, processPath(member)), name, bytes: sampleBytes(member) });
    } catch {
      // Gone before it could be read.
    }
  }
  return plugins;
}

// ---- Driving the backend ----------------------------------------------------------------

const DEFAULT_PORT = 8987;

export function parseArgs(argv) {
  const options = { idle: 12, gate: false };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === '--gate') options.gate = true;
    else if (['--binary', '--port', '--idle', '--out', '--pid', '--plugin'].includes(arg)) {
      i += 1;
      options[arg.slice(2)] = argv[i];
    } else throw new Error(`unknown argument ${arg}`);
  }
  options.idle = Number(options.idle);
  if (!options.binary && !options.pid) throw new Error('--binary <path> or --pid <launcher pid> is required');
  // With --pid the launcher's backend is measured, so starting another one here would measure
  // the wrong process tree and read the feed from the wrong port.
  if (options.binary && options.pid) throw new Error('--binary and --pid cannot be combined');
  // The plugin is installed into the backend this script starts; a launcher's has its own data.
  if (options.plugin && !options.binary) throw new Error('--plugin needs --binary');
  // The launcher's backend listens on the port in the launcher's settings (8787 unless changed);
  // guessing it would read another server's feed, so it must be given.
  if (options.pid && options.port === undefined) throw new Error('--pid needs --port <the launcher backend port>');
  options.port = Number(options.port ?? DEFAULT_PORT);
  for (const name of ['port', 'idle', ...(options.pid ? ['pid'] : [])]) {
    if (!Number.isInteger(Number(options[name])) || Number(options[name]) < 0) {
      throw new Error(`--${name} must be a whole number`);
    }
  }
  return options;
}

function startBackend(binary, port, dataDir) {
  // Inherited MOCHIPREP_* (a developer's offline or origin settings) would change what is measured.
  const env = Object.fromEntries(Object.entries(process.env).filter(([key]) => !key.startsWith('MOCHIPREP_')));
  env.MOCHIPREP_PORT = String(port);
  env.MOCHIPREP_DATA_DIR = dataDir;
  const child = spawn(binary, [], { env, stdio: ['pipe', 'pipe', 'inherit'] });
  const ready = new Promise((resolve, reject) => {
    let buffer = '';
    child.stdout.on('data', (chunk) => {
      buffer += chunk;
      if (buffer.includes(READY_PREFIX)) resolve();
    });
    child.once('exit', (code) => reject(new Error(`backend exited with code ${code} before it was ready`)));
    setTimeout(() => reject(new Error('backend not ready after 30 s')), 30_000).unref();
  });
  return { child, ready };
}

/** Folds event-stream messages into the newest live-feed state; messages that say nothing keep it. */
export function latestFeedState(messages, previous = 'unknown') {
  let last = previous;
  for (const message of messages) last = liveFeedOf(message) ?? last;
  return last;
}

/**
 * Follows the event stream until `stop()`. `state()` is the newest OKX (LIVE) feed state seen, so a
 * drop during the idle wait reaches the report; `settled` resolves once the feed is connected, the
 * stream ends or 30 s pass. The 30 s bounds that wait and the session request only: the stream
 * itself is closed by `stop()`, however long the idle wait is.
 */
export function watchLiveFeed(port) {
  const abort = new AbortController();
  let last = 'unknown';
  let markSettled;
  const settled = new Promise((resolve) => {
    markSettled = resolve;
  });
  const timer = setTimeout(() => markSettled(), 30_000);
  const run = async () => {
    try {
      // No Origin header: Node's fetch sends none, which is what /api/session accepts.
      // A hung server cannot stall past the deadline: it covers the body read too.
      const deadline = AbortSignal.any([abort.signal, AbortSignal.timeout(30_000)]);
      const session = await fetch(`http://127.0.0.1:${port}/api/session`, { signal: deadline });
      const { token } = await session.json();
      const response = await fetch(`http://127.0.0.1:${port}/api/events?token=${encodeURIComponent(token)}`, {
        signal: abort.signal,
      });
      const decoder = new TextDecoder();
      let buffer = '';
      for await (const chunk of response.body) {
        buffer += decoder.decode(chunk, { stream: true });
        const messages = [];
        let end;
        while ((end = buffer.indexOf('\n\n')) >= 0) {
          messages.push(buffer.slice(0, end));
          buffer = buffer.slice(end + 2);
        }
        // The first status is usually "connecting"; the report keeps the last one seen.
        last = latestFeedState(messages, last);
        if (last === 'connected') markSettled();
      }
    } catch {
      // A reset stream is a missing data point for the feed only; the backend is still measurable.
    } finally {
      // Ending before stop() means nothing is watching the feed any more, so the last state seen
      // proves nothing about the moment of sampling: report it as unknown, which fails the gate.
      if (!abort.signal.aborted) last = 'unknown';
      clearTimeout(timer);
      markSettled();
    }
  };
  // run() catches everything itself and always settles, so nothing is left to handle here.
  void run();
  return {
    settled,
    state: () => last,
    stop: () => {
      clearTimeout(timer);
      abort.abort();
    },
  };
}

function gitCommit() {
  try {
    // git is a developer tool found on PATH by design; it only labels the report.
    return execFileSync('git', ['rev-parse', '--short', 'HEAD'], { encoding: 'utf8' }).trim(); // NOSONAR
  } catch {
    return 'unknown';
  }
}

async function main() {
  const options = parseArgs(process.argv.slice(2));
  let child;
  let dataDir;
  try {
    let pid = Number(options.pid);
    if (options.binary) {
      dataDir = mkdtempSync(join(tmpdir(), 'mochi-memory-'));
      const started = startBackend(options.binary, options.port, dataDir);
      child = started.child;
      await started.ready;
      pid = child.pid;
      if (options.plugin) {
        const installed = await installThirdParty(options.port, resignPackage(readFileSync(options.plugin, 'utf8'), generateKey()));
        console.log(`installed the ${installed.name ?? installed.id} plugin ${installed.version} for measurement`);
      }
    }
    // Idle is measured with the interface closed: this script never opens a browser.
    // The stream stays open through the idle wait, so the report carries the state at the end.
    const feed = watchLiveFeed(options.port);
    await feed.settled;
    await sleep(options.idle * 1000);

    let backendPid = pid;
    let tree;
    if (options.pid) {
      const members = treePids(pid);
      tree = launcherTree(members);
      backendPid = pickBackendPid(members, pid, isMochiServer);
    }
    const backendBytes = sampleBytes(backendPid);
    // Every process under the backend is one of its plugins: it starts nothing else.
    const parts = options.plugin ? memoryParts(backendBytes, samplePlugins(backendPid)) : undefined;
    const bytes = backendBytes;
    // Read after sampling, while the stream is still open: the state then covers the sample.
    const liveFeed = feed.state();
    feed.stop();
    const report = {
      target: `${process.platform}-${process.arch}`,
      metric: metricName(),
      bytes,
      mib: round(bytes / MIB),
      liveFeed,
      idleSeconds: options.idle,
      measuredAt: new Date().toISOString(),
      commit: gitCommit(),
      ...parts,
      ...(tree ? { launcherTree: tree } : {}),
    };
    if (options.out) writeFileSync(options.out, `${JSON.stringify(report, null, 2)}\n`);
    const split = parts
      ? `${parts.plugins.map((plugin) => (plugin.id ? `, ${plugin.id} plugin ${plugin.mib} MiB` : `, plugin process "${plugin.name}" ${plugin.mib} MiB`)).join('')}${parts.notRunning.map((id) => `, ${id} plugin not running`).join('')}, total ${parts.total.mib} MiB (not gated)`
      : '';
    console.log(`${report.target} ${report.metric}: backend ${report.mib} MiB${split}, live feed ${report.liveFeed}, idle ${report.idleSeconds}s`);
    const failures = gateFailures(report);
    for (const failure of failures) console.error(`GATE FAIL: ${failure}`);
    return options.gate && failures.length ? 2 : 0;
  } finally {
    child?.kill();
    if (dataDir) {
      // Windows can hold SQLite files for a moment after the process dies.
      await sleep(300);
      rmSync(dataDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
    }
  }
}

if (isMain(import.meta.url)) {
  try {
    process.exit(await main());
  } catch (error) {
    console.error(`measure-memory: ${error.message}`);
    process.exit(1);
  }
}
