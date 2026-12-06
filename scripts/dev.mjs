// `pnpm dev`: runs the Rust server and the web UI's vite dev server together.
//
// Ports: MOCHIPREP_PORT picks the backend port (the server's default when unset) and
// MOCHIPREP_WEB_PORT the vite port (default 5173). vite's proxy reads MOCHIPREP_PORT too, so
// /api on the vite port reaches the backend.
//
// OKX, Bybit and Binance trading, and the live OKX feed, come from the exchange plugins, each a program of
// its own. Before the server starts, each plugin is built and packed, signed with a dev key kept in target/dev-plugin-key (made on
// first use; target/ is never committed). Once the server answers, the packages are uploaded and
// their key approved through the API, as a third-party plugin, the same calls the owner makes in
// Settings. With MOCHIPREP_OFFLINE=1 there is no live feed, so none of this runs.
import { spawn, spawnSync } from 'node:child_process';
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { generateKey, parseSecretKey, secretKeyText } from './minisign.mjs';
import { installThirdParty, sessionToken } from './plugin-install.mjs';
import { buildPackage } from './plugin-package.mjs';
import { oneLine } from './cli-paths.mjs';

const root = join(dirname(fileURLToPath(import.meta.url)), '..');
const webDir = join(root, 'apps', 'web');
const DEFAULT_WEB_PORT = '5173';
const webPort = process.env.MOCHIPREP_WEB_PORT || DEFAULT_WEB_PORT;
const backendPort = process.env.MOCHIPREP_PORT || '8787';

const env = { ...process.env, MOCHIPREP_PORT: backendPort };
// The server accepts the default vite origins on its own; any other vite port must be added,
// or the browser's requests through the proxy are refused for their Origin.
if (webPort !== DEFAULT_WEB_PORT) {
  const extra = [`http://127.0.0.1:${webPort}`, `http://localhost:${webPort}`];
  env.MOCHIPREP_ALLOWED_ORIGINS = [process.env.MOCHIPREP_ALLOWED_ORIGINS, ...extra].filter(Boolean).join(',');
}

// vite's own bin run with this Node, so no .cmd shim (and so no shell) is needed on Windows.
const webRequire = createRequire(join(webDir, 'package.json'));
const viteManifest = webRequire.resolve('vite/package.json');
const viteBin = join(dirname(viteManifest), webRequire(viteManifest).bin.vite);

const offline = process.env.MOCHIPREP_OFFLINE?.trim() === '1';

/** The dev signing key, made on first use. It is a developer's own and never official. */
function devKey() {
  const file = join(root, 'target', 'dev-plugin-key');
  if (existsSync(file)) return parseSecretKey(readFileSync(file, 'utf8'));
  const key = generateKey();
  mkdirSync(dirname(file), { recursive: true });
  writeFileSync(file, secretKeyText(key), { mode: 0o600 });
  return key;
}

// The plugins pnpm dev installs, by the id in crates/mochi-exchange-<id>.
const PLUGINS = [
  { id: 'okx', name: 'OKX', offWhenFailed: 'the live feed stays off' },
  { id: 'bybit', name: 'Bybit', offWhenFailed: 'Bybit accounts cannot connect' },
  { id: 'binance', name: 'Binance', offWhenFailed: 'Binance accounts cannot connect' },
];

/**
 * The plugin `id` built and packed for this computer, or undefined after saying why not. In
 * release: a debug build is far larger, and base64 in the package makes it larger still.
 */
function devPluginPackage({ id, name, offWhenFailed }) {
  const crate = `mochi-exchange-${id}`;
  // cargo and rustc are the developer's own toolchain, found on PATH by design.
  const host = /^host: (\S+)$/m.exec(spawnSync('rustc', ['-vV'], { encoding: 'utf8' }).stdout ?? '')?.[1]; // NOSONAR
  const build = spawnSync(
    'cargo', // NOSONAR
    ['build', '--release', '-p', crate, '--message-format=json-render-diagnostics'],
    { cwd: root, env, encoding: 'utf8', maxBuffer: 64 * 1024 * 1024, stdio: ['ignore', 'pipe', 'inherit'] },
  );
  // The artifact message names the executable wherever CARGO_TARGET_DIR puts it.
  const exe = (build.stdout ?? '')
    .split('\n')
    .map((line) => {
      try {
        return JSON.parse(line);
      } catch {
        return undefined;
      }
    })
    .find((message) => message?.reason === 'compiler-artifact' && message.target?.name === crate && message.executable)
    ?.executable;
  if (build.status !== 0 || !exe || !host) {
    console.error(`pnpm dev: could not build the ${name} plugin; ${offWhenFailed}`);
    return undefined;
  }
  return buildPackage({
    exe: readFileSync(exe),
    staticManifest: readFileSync(join(root, 'crates', crate, 'manifest.json'), 'utf8'),
    target: host,
    secret: devKey(),
  });
}

/** Waits until the backend answers, then installs each package; a failure only leaves that plugin out. */
async function installDevPlugins(server, packages) {
  const deadline = Date.now() + 15 * 60_000;
  while (server.exitCode === null && server.signalCode === null) {
    try {
      await sessionToken(backendPort);
      break;
    } catch {
      // Still compiling or starting.
    }
    if (Date.now() > deadline) return;
    await new Promise((resolve) => setTimeout(resolve, 1000));
  }
  if (server.exitCode !== null || server.signalCode !== null) return;
  for (const { plugin, text } of packages) {
    try {
      const installed = await installThirdParty(backendPort, text);
      console.log(`pnpm dev: installed the ${plugin.name} plugin ${installed.version} under the dev key ${installed.keyId}`);
    } catch (error) {
      console.error(`pnpm dev: could not install the ${plugin.name} plugin (${oneLine(error.message)}); ${plugin.offWhenFailed}`);
    }
  }
}

const pluginPackages = offline
  ? []
  : PLUGINS.map((plugin) => ({ plugin, text: devPluginPackage(plugin) })).filter((entry) => entry.text);
if (offline) console.log('pnpm dev: MOCHIPREP_OFFLINE=1, so no plugin is installed');

const children = [
  // cargo is the developer's own toolchain, found on PATH by design.
  spawn('cargo', ['run', '-p', 'mochi-server'], { cwd: root, env, stdio: 'inherit' }), // NOSONAR
  spawn(process.execPath, [viteBin, '--port', webPort], { cwd: webDir, env, stdio: 'inherit' }),
];

let stopping = false;

function stopAll() {
  for (const child of children) {
    if (child.exitCode !== null || child.signalCode !== null || child.pid === undefined) continue;
    if (process.platform === 'win32') {
      // `cargo run` on Windows starts mochi-server as its own child and does not pass a kill on,
      // so the whole tree is ended or the server would outlive this script.
      // By absolute path, so a directory earlier on PATH cannot stand in for taskkill.
      const taskkill = join(process.env.SystemRoot || String.raw`C:\Windows`, 'System32', 'taskkill.exe');
      spawnSync(taskkill, ['/pid', String(child.pid), '/T', '/F'], { stdio: 'ignore' });
    } else {
      // On Unix `cargo run` replaces itself with the server, so the signal reaches it directly.
      child.kill('SIGINT');
    }
  }
}

for (const child of children) {
  child.on('exit', (code, signal) => {
    if (stopping) return;
    stopping = true;
    stopAll();
    process.exitCode = code ?? (signal ? 1 : 0);
  });
  child.on('error', (error) => {
    console.error(error.message);
    if (stopping) return;
    stopping = true;
    stopAll();
    process.exitCode = 1;
  });
}

if (pluginPackages.length > 0) void installDevPlugins(children[0], pluginPackages);

for (const signal of ['SIGINT', 'SIGTERM']) {
  process.on(signal, () => {
    stopping = true;
    stopAll();
  });
}
