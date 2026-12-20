# Exchange plugins for Dev builds, and updating a plugin

Status: approved by the owner on 2026-12-19.

## Why

On 2026-12-19 the owner could not add NVDAUSDT on OKX. The app was 0.2.2-dev.30, which supports stock pairs, but an exchange's contract list is read by its plugin, and the installed OKX plugin was 0.2.0, which lists crypto only. Three gaps led there:

1. Dev builds publish the launcher and backend, never plugins. The newest published plugin (0.2.1) has no stock pairs either.
2. An installed plugin can only be moved to another version by uploading a file. Settings says nothing when a newer one exists.
3. The refusal reads "NVDAUSDT is not a live USDT crypto perpetual on OKX", which is wrong: the old plugin left it out.

The same gaps hold back Bybit's and Binance's stock pairs and replay history.

## Goals

- A Dev build offers the plugins built from its own channel.
- Settings > Exchanges shows when an official plugin has an update, and installs it on a click. Stable gets this too.
- A pair the plugin does not list is refused with words that point at an outdated plugin, when it is one.

## Not goals

- Updating a plugin without a click. An update disarms and disconnects the exchange's accounts, so the owner picks the moment.
- Integration (chat) plugins, and third-party plugins' updates. (On 2026-12-20 the owner asked for the Dev channel to publish the Discord plugin too. It has a list of its own, `dev/integrations.json`, made and signed as `plugins.json` is. Changing between the two official keys keeps its settings, since both are MochiPrep's.)
- Running an unsigned plugin, or loosening any check before a start.

## Approaches

- **A. Sign Dev plugins with the Dev key and publish a Dev catalog (recommended).** It reuses the catalog, the installer and the Forgejo feed. Cost: Dev builds trust a second key, and going back to Stable needs a reinstall of the plugin.
- **B. Ship the plugins inside the app.** They could never fall out of step. But every installer grows by about 13 to 20 MB, it undoes the choice to ship plugins apart, and an app update would change the program that trades, or leave the old one in place, without the owner choosing.
- **C. Sign Dev plugins with the Stable key.** The least code, but the key that vouches for releases would then sign every push to `dev`. Refused.

## Design (A)

### Trust

- A Dev build accepts two official keys: the Stable one and the Dev one. A Stable build accepts the Stable one only.
- The Dev key is compiled in from `MOCHIPREP_DEV_UPDATER_PUBKEY`, and only when `MOCHIPREP_BUILD_VERSION` names a Dev version. A local or Stable build has no Dev key.
- The plugin's signature and hash are still checked before every start, against the key in the owner's record of it. That key must also be one this build accepts as official.
- This widens trust very little: the Dev key already signs the Dev app itself, which holds the exchange keys in memory. No private key moves: signing stays in the `dev-updater-build` environment.

### Publishing

- A Dev build gives its plugins the Dev version (`0.2.2-dev.31`), in the signed manifest and in the plugin's own `hello`.
- Each build leg signs its three packages with the Dev key. One job in `dev-updater-build` then writes and signs `plugins.json`.
- The publish job, which has no signing key, checks every signature and uploads the packages beside the app's bundles on Forgejo. It puts `plugins.json` and its signature on `update-feed` under `dev/`, in the same commit as `latest.json`, so the app and its plugins advance together.
- A Dev build reads that catalog. Stable keeps reading the GitHub release's.

### Updating

- The plugin list names a newer official version when the catalog has one for this computer and this protocol. Versions compare as SemVer, so `0.2.2` is newer than `0.2.2-dev.31`. An older version is never offered.
- Settings shows **Update to {version}**. A dialog first says that the exchange's accounts will be disarmed and disconnected, that accounts with saved keys reconnect if MochiPrep is unlocked, that real accounts stay disarmed, and that orders already on the exchange stay.
- The update runs through today's install path, with one addition: if the new files cannot be put in place or recorded, the earlier ones come back.

### From Dev back to Stable

A Stable build refuses a Dev-signed plugin, so the exchange's accounts stay disconnected until a Stable plugin is installed. The row says so and offers **Install version {version}**, the Stable catalog's, even when it is older. Until that click MochiPrep cannot close positions there, so the launcher's channel setting warns before the switch from Dev to Stable.

### Words

- When the exchange's plugin has an update: "The OKX plugin 0.2.0 does not list NVDAUSDT. Version 0.2.2-dev.31 is available in Settings > Exchanges and may add it."
- Otherwise: "NVDAUSDT is not a USDT perpetual MochiPrep can trade on OKX."
- The pair card shows the same update notice, so an old plugin is visible before a pair is typed.

## Checks

- Rust: a Stable build refuses a Dev-signed package, catalog and installed plugin; a Dev build accepts both keys; no other key is official; version order; an update that fails puts the old plugin back; the refusal texts.
- Scripts: a Dev catalog with a missing target, a wrong key or a wrong hash fails; publishing without plugins fails.
- Web and e2e: the update button, its dialog, the notice, and all three translations.
- Not testable before the merge: the real Dev publish. The first run after the merge is the test. If it fails, the feed stays as it was.

## Pull requests

1. Core and web: the update button, the second key, the words. Useful on its own.
2. Build and publish: Dev versions, signing, the Dev catalog, the docs.

Part 1 must not point Dev builds at a catalog that does not exist yet, so the Dev catalog address lands in part 2.

## What the owner has to do

- Merge both. After the next Dev update, press **Update** once for each plugin, then re-arm real accounts.
- No new keys, secrets or variables.
