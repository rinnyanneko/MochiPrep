import assert from 'node:assert/strict';
import { test } from 'node:test';
import { changedInputs, pluginInputs } from './plugin-inputs.mjs';
import { CRATES, fixtureMetadata, pluginRepo } from './plugins-fixture.mjs';

const IDS = Object.keys(CRATES);

const seen = new Map();
/** `pluginInputs`, read once for each commit: checking one out is what takes the time. */
function inputsAt(repo, commit) {
  if (!seen.has(commit)) seen.set(commit, pluginInputs(repo.dir, commit, fixtureMetadata));
  return seen.get(commit);
}

/** What changed for each plugin between two commits of `repo`: a list, or why it cannot be known. */
function changes(repo, before, after) {
  const [old, now] = [before, after].map((commit) => inputsAt(repo, commit));
  return Object.fromEntries(IDS.map((id) => {
    const problem = [old, now].map((inputs) => inputs[id]).find((inputs) => inputs instanceof Error);
    return [id, problem ? problem.message : changedInputs(old[id], now[id])];
  }));
}

const every = (value) => Object.fromEntries(IDS.map((id) => [id, value]));

test('what no plugin is built from changes no plugin', (t) => {
  const repo = pluginRepo(t);
  const { graph } = repo;
  // Only the server and the tests use axum and rusqlite.
  graph['mochi-server'].deps[0] = 'axum@0.9.0';
  for (const crate of Object.values(CRATES)) graph[crate].dev[0] = 'axum@0.9.0';
  graph['mochi-store'].deps = ['rusqlite@0.31.0'];
  const after = repo.commit({
    'graph.json': JSON.stringify(graph),
    'README.md': 'changed',
    'crates/mochi-server/src/lib.rs': '// changed',
    'crates/mochi-store/src/lib.rs': '// changed',
    'crates/mochi-exchange-okx/tests/all.rs': '// changed',
    'crates/mochi-exchange-okx/tests/new.rs': '// new',
    'crates/mochi-plugin-sdk/examples/log.rs': '// new',
    'scripts/plugins-catalog.mjs': '// changed',
  });
  assert.deepEqual(changes(repo, repo.first, after), every([]));
});

test("a plugin's own files change that plugin alone", (t) => {
  const repo = pluginRepo(t);
  const after = repo.commit({
    'crates/mochi-exchange-okx/src/lib.rs': '// changed',
    'crates/mochi-exchange-okx/src/new.rs': '// new',
    'crates/mochi-integration-discord/manifest.json': '{}',
  });
  assert.deepEqual(changes(repo, repo.first, after), {
    ...every([]),
    okx: ['crates/mochi-exchange-okx/src/lib.rs', 'crates/mochi-exchange-okx/src/new.rs'],
    discord: ['crates/mochi-integration-discord/manifest.json'],
  });
  const removed = repo.commit({ 'crates/mochi-exchange-okx/src/new.rs': null });
  assert.deepEqual(changes(repo, after, removed), { ...every([]), okx: ['crates/mochi-exchange-okx/src/new.rs'] });
});

test('a shared crate changes every plugin', (t) => {
  const repo = pluginRepo(t);
  const after = repo.commit({ 'crates/mochi-plugin-sdk/src/lib.rs': '// changed' });
  assert.deepEqual(changes(repo, repo.first, after), every(['crates/mochi-plugin-sdk/src/lib.rs']));
});

test('a new version of a dependency in the lockfile changes the plugins', (t) => {
  const repo = pluginRepo(t);
  repo.graph['mochi-plugin-sdk'].deps = ['tokio@1.0.1'];
  const after = repo.commit({ 'graph.json': JSON.stringify(repo.graph) });
  assert.deepEqual(changes(repo, repo.first, after), every(['Cargo.lock: tokio 1.0.0', 'Cargo.lock: tokio 1.0.1']));
});

test("one plugin's Cargo.toml changes them all, since one cargo build shares features between them", (t) => {
  const repo = pluginRepo(t);
  const after = repo.commit({ 'crates/mochi-integration-discord/Cargo.toml': '[package]\n# another feature\n' });
  assert.deepEqual(changes(repo, repo.first, after), every(['crates/mochi-integration-discord/Cargo.toml']));
});

test('the workspace, the toolchain and the steps that build and pack change every plugin', (t) => {
  const repo = pluginRepo(t);
  const edits = {
    'Cargo.toml': (text) => text.replace('codegen-units = 1', 'codegen-units = 2'),
    'rust-toolchain.toml': (text) => `${text}# changed\n`,
    '.cargo/config.toml': () => '[build]\n',
    '.github/workflows/build.yml': (text) => text.replace('RUSTUP_TOOLCHAIN: "', 'RUSTUP_TOOLCHAIN: "9'),
    '.github/workflows/dev-update.yml': (text) => text.replace('sign-updater: true', 'sign-updater: false'),
    'scripts/plugin-package.mjs': (text) => `${text}\n`,
    // plugin-package.mjs imports it, and no step names it.
    'scripts/minisign.mjs': (text) => `${text}\n`,
  };
  // Either kind of quote imports.
  const packer = repo.read('scripts/plugin-package.mjs').replace("'./minisign.mjs'", '"./minisign.mjs"');
  assert.match(packer, /from "\.\/minisign\.mjs"/);
  const before = repo.commit({ 'scripts/plugin-package.mjs': packer });
  const edited = Object.fromEntries(Object.entries(edits).map(([path, edit]) => {
    const text = path.startsWith('.cargo') ? '' : repo.read(path);
    assert.notEqual(edit(text), text, path);
    return [path, edit(text)];
  }));
  assert.deepEqual(changes(repo, before, repo.commit(edited)), every(Object.keys(edits).sort()));
});

test('a script counts however a packaging script imports it', (t) => {
  const repo = pluginRepo(t);
  const packer = repo.read('scripts/plugin-package.mjs');
  const before = repo.commit({
    'scripts/plugin-package.mjs': `${packer}\nimport './one.mjs';\nawait import("./two.mjs");\n`,
    'scripts/one.mjs': '// one',
    'scripts/two.mjs': '// two',
  });
  const after = repo.commit({ 'scripts/one.mjs': '// changed', 'scripts/two.mjs': '// changed' });
  assert.deepEqual(changes(repo, before, after), every(['scripts/one.mjs', 'scripts/two.mjs']));
});

test('the steps after the plugins are signed, and the jobs that publish, change no plugin', (t) => {
  const repo = pluginRepo(t);
  const build = repo.read('.github/workflows/build.yml');
  const update = repo.read('.github/workflows/dev-update.yml');
  const edited = [
    build.replace('name: Bundle launcher', 'name: Bundle the launcher'),
    update.replace('name: Sign the catalogs', 'name: Sign both catalogs'),
  ];
  assert.notEqual(edited[0], build);
  assert.notEqual(edited[1], update);
  const after = repo.commit({ '.github/workflows/build.yml': edited[0], '.github/workflows/dev-update.yml': edited[1] });
  assert.deepEqual(changes(repo, repo.first, after), every([]));
});

test('a file compiled in from elsewhere counts, wherever it is', (t) => {
  const repo = pluginRepo(t);
  const before = repo.commit({
    'docs/words.txt': 'one',
    'crates/mochi-exchange-okx/src/lib.rs': 'const A: &str = include_str!(\n    "../../../docs/words.txt"\n);\n',
    // Its own modules would be files that nothing here names.
    'crates/mochi-exchange-bybit/src/lib.rs': '#[path = "../tests/all.rs"]\nmod all;\n',
  });
  const after = repo.commit({ 'docs/words.txt': 'two' });
  const { bybit, ...others } = changes(repo, before, after);
  assert.match(bybit, /compiles in Rust source from outside its crates/);
  assert.deepEqual(others, { okx: ['docs/words.txt'], binance: [], discord: [], telegram: [] });
});

test('what cannot be known is an error for the plugins that have it, and only those', (t) => {
  const repo = pluginRepo(t);
  const lib = (id) => `crates/${CRATES[id]}/src/lib.rs`;
  repo.graph['mochi-integration-discord'].build = true;
  const after = repo.commit({
    'graph.json': JSON.stringify(repo.graph),
    [lib('okx')]: 'const A: &[u8] = include_bytes!(concat!("a", "b"));\n',
    [lib('bybit')]: 'const A: &str = include_str!("../missing.txt");\n',
    [lib('binance')]: 'const A: Option<&str> = option_env!("SOME_VARIABLE");\n',
    // These the compiler sets, or names the version, which every build changes.
    [lib('telegram')]: 'const A: &str = concat!(env!("CARGO_PKG_VERSION"), option_env!("MOCHIPREP_BUILD_VERSION"));\n',
  });
  const { okx, bybit, binance, discord, telegram } = changes(repo, repo.first, after);
  assert.match(okx, /okx\/src\/lib\.rs compiles in a file/);
  assert.match(bybit, /bybit\/src\/lib\.rs compiles in a file/);
  assert.match(binance, /compiles in the variable SOME_VARIABLE/);
  assert.match(discord, /mochi-integration-discord runs code while it is built/);
  assert.deepEqual(telegram, [lib('telegram')]);
});

test('build steps this cannot find, or a commit that does not exist, are an error for all', (t) => {
  const repo = pluginRepo(t);
  const nothing = repo.commit({ '.github/workflows/build.yml': 'jobs:\n' });
  assert.throws(() => pluginInputs(repo.dir, nothing, fixtureMetadata), /build\.yml has no upload/);
  assert.throws(() => pluginInputs(repo.dir, 'f'.repeat(40), fixtureMetadata));
});
