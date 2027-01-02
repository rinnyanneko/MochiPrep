# Desktop launcher

`mochi-launcher` is a tray app that runs the Rust backend (`mochi-server`) as a child process and opens the web interface in its own window. The testable parts (settings, import, tray model, supervisor, backend client) are in `mochi-launcher-core`; `mochi-launcher` is the Tauri shell around them.

## Running in development

    cargo build -p mochi-server
    cargo run -p mochi-launcher

The launcher starts the `mochi-server` executable in its own folder, so build the server first: both land in `target/debug`. The server embeds `apps/web/dist`, so run `pnpm build` first if you want the interface to show the UI.

Environment variables read by the launcher, for development only:

- `MOCHIPREP_DATA_DIR`: the backend's data folder instead of the OS data dir.
- `MOCHIPREP_OFFLINE=1`: passed on to the backend (no OKX public feed, no news).

Linux builds need the WebKitGTK and tray libraries. On Debian or Ubuntu:

    sudo apt install libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev

`mochi-launcher` is a workspace member, so `cargo test --workspace` needs them too. Without them, run `cargo test --workspace --exclude mochi-launcher`. The Linux-only tray check (`panel.rs`, zbus) has not yet been compiled on Linux; build it there once before a release.

## Where things live

The bundle identifier is `io.github.rinnyanneko.mochiprep`.

| What | Windows | macOS | Linux |
|---|---|---|---|
| `launcher.json` (terms consent, port, autostart, import offered, update checks) | `%APPDATA%\io.github.rinnyanneko.mochiprep` | `~/Library/Application Support/io.github.rinnyanneko.mochiprep` | `~/.config/io.github.rinnyanneko.mochiprep` |
| Backend data (`mochiprep.db`), unless `MOCHIPREP_DATA_DIR` is set | `%APPDATA%\io.github.rinnyanneko.mochiprep` | `~/Library/Application Support/io.github.rinnyanneko.mochiprep` | `~/.local/share/io.github.rinnyanneko.mochiprep` |

The interface window's WebView keeps its own data (the interface's saved preferences) apart from these; on Windows it is `%LOCALAPPDATA%\io.github.rinnyanneko.mochiprep\EBWebView`.

Consent and launcher settings never go into the backend's SQLite. A missing or corrupt `launcher.json` loads as defaults, with the terms not accepted. The interface's saved preferences belong to `http://127.0.0.1:<port>`, so changing the port starts them fresh.

## Behaviour

- The backend does not start until the current terms version is accepted. Declining, or closing the terms window, quits.
- Before the first start, if the data folder has no `mochiprep.db`, the launcher offers once to import a `.mochiprep` folder (for example the former Node backend's). The database is copied as a consistent snapshot; the original is not changed. Import into existing data is refused. A copy that cannot finish within 60 s (a source another program keeps writing to) gives up with an error, and the offer stays open.
- The port defaults to 8787 and is set in Settings (1024 to 65535). The launcher never picks another port: a busy port shows `Error: port <p> is in use` (backend exit code 3), and a port the system refuses, such as one inside a range Hyper-V, WSL or Docker reserved on Windows, shows `Error: port <p> is reserved or blocked by the system; choose another in Settings` (exit code 4).
- Closing the interface window stops only the window; the backend and its agents keep running.
- Disarm all is enabled while the backend runs and a real account is armed, or while its state cannot be read: disarming is always safe.
- Quit, Restart and a port change that restarts ask `Stop MochiPrep's backend?` first if an agent is running, a real (`OKX_LIVE`) account is armed, or the backend's state cannot be read.
- On macOS the launcher has no Dock icon and its menu has no Quit (only Edit, for copy and paste), so Cmd+Q does nothing and Quit is only in the tray, where it asks first.
- On Linux without a tray (GNOME without the AppIndicator extension) a small panel window with the same items replaces the tray icon. Closing the panel is Quit.
- Killing the launcher closes the backend's stdin, and the backend shuts down cleanly.

## Updates

Stable checks its manifest at startup and every 24 hours. Dev checks its own manifest
at startup and every 15 minutes. The production manifests live on the Forgejo mirror.
Builds without a configured Forgejo base still check GitHub for Stable. Debug builds skip checks. The Settings switch
(`checkUpdates` in `launcher.json`, on by default) controls background checks and downloads.

- Windows, the macOS app and Linux AppImage download and verify updates in the background.
  A ready update can be installed from Desktop Settings or the tray or panel. Installation
  uses the same backend stop confirmation as Quit and restarts the previous backend on
  failure. Checks time out after 30 seconds and downloads after 15 minutes. On Windows,
  the installer runs in passive mode.
- Windows has one installer, the NSIS `.exe`. `crates/mochi-launcher/windows/install-scope.nsh`
  stands in for NSIS's MultiUser.nsh in Tauri's template: a new install is only for the current
  user unless they choose everyone, only that choice asks for administrator rights, and an
  existing install keeps its scope. `latest.json` still has the `windows-<arch>-msi` keys, which
  point at the `.exe`: a launcher that an older `.msi` installed asks for them, and the installer
  removes the `.msi` first. Unattended: `/S`, with `/CurrentUser` or `/AllUsers` for a new install.
  The same file moves the installed programs out of the way before an install or uninstall when
  they are not running. The template's own check stops with `Failed to kill MochiPrep` when a
  program that Windows cannot close has `mochi-launcher.exe` open, as McAfee was seen to do.
  A launcher that is running is still closed by that check.
  `scripts/check-windows-installer.mjs` tests all of it on CI's Windows machines. After a Tauri CLI
  upgrade, check that its template still uses the same MultiUser macros.
- Any other Linux install (a `.deb` or a distribution package) belongs to the package manager: the item reads `v<version> available` and opens `https://github.com/rinnyanneko/MochiPrep/releases/latest`.

Stable uses the public key in `tauri.conf.json` (`plugins.updater.pubkey`). Dev uses the public key compiled from `MOCHIPREP_DEV_UPDATER_PUBKEY`. The publisher verifies Dev bundles against that key before advancing its feed.

## Manual checklist

Run each row on Windows, macOS and Linux before a release. Rows marked OKX need an account; never use one that can withdraw.

| # | Check | Expected |
|---|---|---|
| 1 | First launch with no `launcher.json` | The risk warning opens; no `mochi-server` process runs and the data folder stays empty. |
| 2 | Scroll the terms to the end, tick both boxes, Continue | The backend starts (after the import offer on a new data folder). |
| 3 | Quit on the terms, and separately close the terms with X | The launcher exits; no backend was started. |
| 4 | Tray `Risk & disclaimer…` after acceptance | A working read-only terms window opens: no boxes, no Continue. |
| 5 | `Close` on the read-only terms | The window closes; the launcher and backend keep running. |
| 6 | Tray states | `Backend: Starting`, then `Backend: Running`. With another program on port 8787: `Backend: Error: port 8787 is in use`, Restart and Settings still offered, no retry loop. |
| 7 | OKX: arm an OKX Demo account | No armed highlight: Demo is not real money. |
| 8 | OKX: arm a real account | Tray icon and tooltip change; `Real account armed (1)` shows; Disarm all is enabled. |
| 9 | Open interface | The UI loads from `http://127.0.0.1:<port>`; news links open in the system browser. |
| 10 | Close the interface with a paper agent running | The tray stays; the agent keeps running (its runs continue when the interface is reopened). |
| 11 | Second launch while the backend runs | The interface opens or comes to the front; no second backend starts. |
| 12 | Second launch while the backend is stopped or in error | A dialog shows the backend status and points to the tray. |
| 13 | Restart and Quit with a running paper agent | `Stop MochiPrep's backend?` asks; Cancel keeps everything running; Continue stops the agent. |
| 14 | OKX: Disarm all with a real account armed | The account is disarmed; the armed highlight goes away. |
| 15 | Settings: enter `80`, Save | `Port must be a number from 1024 to 65535` shows; nothing is saved. |
| 16 | Settings: change the port, Save, answer Yes | `Restart the backend now to use port <p>?` asks; Restart (with its confirmation if needed) brings the backend up on the new port. |
| 17 | Settings: tick `Start MochiPrep when I log in`, Save, log out and in | MochiPrep starts at login; unticking removes it again. |
| 18 | Import from a `.mochiprep` folder made by the former Node backend on a new data folder | Accounts and history appear in the interface; the source folder's files are unchanged. |
| 19 | With the import offer open, copy any `mochiprep.db` into the data folder, then import a valid folder | `MochiPrep already has data here, so nothing was imported.`; the copied-in file is unchanged. With a `mochiprep.db` already there at launch, no offer is shown. |
| 20 | Import from an empty folder, then Skip | The error shows inline and the offer stays open; Skip starts the backend on empty data. |
| 21 | Linux: GNOME without AppIndicator | The panel replaces the tray icon, shows live status, and closing it asks to quit (when an agent runs). |
| 22 | Kill the launcher process (Task Manager, `kill -9`) | `mochi-server` exits within 10 s and the port is free. |
| 23 | Open Settings → General → Desktop in the desktop interface and in a browser tab | The desktop window can use its scoped settings commands. The browser has no desktop controls. The raw native `get_settings` command is denied from the interface window. |
| 24 | A launcher window fails to build | An error dialog names the window; at first launch a failed terms window quits without starting the backend. |
| 26 | macOS: after launch, with a paper agent running | No Dock icon; Cmd+Q in the interface does not quit; copy and paste work in the interface; the tray's Quit asks first. |
| 27 | Quit right after launch, while the tray shows `Backend: Starting` | `Stop MochiPrep's backend?` shows at once; Continue quits once the start finishes. |
| 28 | Close the import offer while its folder picker is open, then pick a folder | The import is refused (the offer is closed); the backend runs on the empty data folder. |
| 29 | A backend that dies after starting (kill `mochi-server` alone) | Within 3 s the tray shows `Backend: Error: backend stopped unexpectedly`, followed by the end of its stderr if it wrote any. |
| 30 | Terms with the keyboard only: Tab into the text, scroll it with the arrow keys or Page Down to the end | The boxes unlock and can be ticked with Space; Continue starts the backend. |
| 31 | Release build older than the latest release, automatic checks enabled | Desktop Settings shows download progress and then the ready version. The tray shows `Update to v<version>` once verified. Clicking Install after the download restarts once and runs the new version. |
| 32 | Linux `.deb` install with a newer release out | The item reads `v<version> available`; clicking it opens the release page and changes nothing. |
| 33 | Cut the network during a background update | Desktop Settings reports the failure. The backend keeps running throughout and the interface still works. |
| 34 | Choose Install and restart while a paper agent is running | `Stop MochiPrep's backend?` asks; Cancel leaves the ready update available and the agent running. During download, Quit and Restart still work. |
| 35 | Untick `Check for updates automatically`, Save, restart the launcher | No updater request goes to the configured feed (Forgejo for current builds, GitHub for legacy Stable builds) and no update item appears. |
| 35a | With the import window still open, click the update item and confirm the stop; then click Skip in the import window | The old backend does not start during the install; if the install fails, the backend starts again. |
| 36 | Installed build: Settings → General → Desktop, **Test desktop notification**, on each system | A notification from MochiPrep appears, in the interface's language. |
| 37 | Close the interface, then open a position on a connected exchange account | One notification appears a few seconds after the sync. With **Show desktop notifications** off, none appears, and turning it on later shows no old ones. |

## Owner's pre-release checks

These need the owner's machines and cannot run in CI. They are not done yet.

| # | Check | Expected |
|---|---|---|
| 37 | Install and launch each unsigned artifact (Windows `.exe`, once only for you and once for everyone, macOS `.dmg` for each architecture, Linux `.deb` and `.AppImage`) | The OS warning in README "Unsigned builds" appears and the documented steps get past it; the launcher starts and the terms window opens. |
| 38 | Test an older Stable install against the GitHub bridge, then update a Forgejo-enabled install from the mirrored Stable feed | Both clients finish downloading before showing the install action. Choosing it installs and relaunches on the new version. |
| 39 | Test Stable → Dev A → Dev B → Stable on the six targets using the Forgejo feeds | Version and SHA identify each build. A prepared download waits for a click. Switching to Stable discards Dev offers. A Stable already published at the switch is ignored, and the next eligible Stable installs over Dev. |
| 40 | On Windows, update an install made by an older `.msi`, as a standard user and as an administrator | Windows asks for administrator rights once. MochiPrep is installed once, for everyone, and starts with its data. Saying no leaves the old install as it was. |

## Forgejo update hosting

The `Dev update` workflow runs on pushes to `dev` when the repository variable
`MOCHIPREP_DEV_UPDATER_ENABLED` is `true`. GitHub Actions builds and signs the installers.
The publishing jobs have GitHub contents write access to update the feed. Build and verification
jobs use read access. Use separate test hosting and keys when testing the rollout.
Dev versions use the highest published Stable SemVer and stay above the existing Dev manifest
when the release list or the workflow run number moves backwards. The build compiles the version into
`mochi-server` as `MOCHIPREP_BUILD_VERSION`, which `/api/health` reports and the interface shows.

- Set the repository variable `MOCHIPREP_UPDATE_FEED_BASE` to
  `https://code.mirukuneko.cc/api/v1/repos/mirukuneko/MochiPrep/raw/update-feed`. Launchers append
  `/stable/latest.json` or `/dev/latest.json`. This is Forgejo's API raw path: the web path
  (`/mirukuneko/MochiPrep/raw/branch/update-feed/...`) sits behind an Anubis bot check that
  answers launchers with an HTML challenge page, and the `/api/` paths, packages included, do
  not. Generate a separate Tauri updater signing key pair
  for Dev and set its public key in the repository variable `MOCHIPREP_DEV_UPDATER_PUBKEY`.
- Restrict the `dev-updater-build` and `dev-updater-publish` Actions environments to the `dev`
  branch. Put `DEV_TAURI_SIGNING_PRIVATE_KEY` and `DEV_TAURI_SIGNING_PRIVATE_KEY_PASSWORD` in
  the build environment. No publishing credentials are needed at build time.
- In `dev-updater-publish`, set `MOCHIPREP_DEV_UPDATER_FORGEJO_USERNAME` and
  `DEV_UPDATER_FORGEJO_PACKAGE_TOKEN`. In `stable-updater-publish`, set
  `MOCHIPREP_STABLE_UPDATER_FORGEJO_USERNAME` and `STABLE_UPDATER_FORGEJO_PACKAGE_TOKEN`.
  Issue a distinct Forgejo token per environment for `mirukuneko` with the public-resources
  restriction and `write:package` scope. Forgejo grants that scope for the package owner, so
  either token can write both packages. Distinct credentials support independent revocation.
  Restrict the Stable environment to the default branch and `v*` tags. Downloads are anonymous.
- Dev uploads commit-addressed packages to `mochiprep-dev`. The Stable workflow copies the
  current published GitHub Release into `mochiprep-stable`. Both workflows verify bundle
  signatures and download the public bytes before advancing their manifest. Stable records the
  original release publication date for clients returning from Dev.
- Each publisher advances its manifest on the dedicated `update-feed` branch via a fast-forward
  push. The Forgejo MochiPrep pull mirror must include that branch. The Git commits and JSON
  are unsigned. Clients trust the feed writers and Forgejo to report the release timestamp
  accurately for Dev → Stable. A package signature is checked against its announced version
  and the channel's key.
- `code.mirukuneko.cc` is reached through a Cloudflare Tunnel, which refuses request bodies over
  100 MB. The Linux AppImages are larger, so both publishers split any bundle over 90 MiB into
  64 MiB parts (`scripts/update-parts.mjs`) and upload only the parts. The manifest entry lists
  them under `parts`, and its `url` is the first part. The launcher fetches the parts, checks each
  one's size, joins them, and checks the whole bundle's signature and signed version itself
  before installing (`crates/mochi-launcher-core/src/update_parts.rs`). A launcher older than
  0.2.1 cannot read `parts`. Releases before 0.2.1 never read the Forgejo feed, but CI bundles
  built between 2026-12-09 (when `MOCHIPREP_UPDATE_FEED_BASE` was set) and 0.2.1 do: a Linux
  install of one fails to update and must install 0.2.1 or later by hand. The GitHub release
  keeps each bundle whole.
- The Dev feed also carries the plugins. Each build leg signs its plugins with the
  Dev key, at the Dev version. The `plugins` job lists the exchange plugins in `plugins.json` and
  the Discord and Telegram plugins in `integrations.json`, and signs both lists in
  `dev-updater-build`. The publisher checks all of it again, uploads the new plugins to
  `mochiprep-dev`, and puts the two lists and their `.minisig` files under `dev/` on
  `update-feed` in the same commit as `dev/latest.json`.
  A target without a plugin stops the whole update.
- A plugin that did not change keeps its published entry: version, addresses and hashes. The app then
  offers no update for it. See [Unchanged Dev plugins](#unchanged-dev-plugins).
- A Dev backend reads those lists and takes the Dev key as official beside the release key. Both are
  compiled in, only when `MOCHIPREP_BUILD_VERSION` is a Dev version. A Stable backend reads the
  GitHub release's lists and refuses plugins signed with the Dev key. An installed plugin never
  updates by itself: see "Updating a plugin" in `docs/EXCHANGES.md`.

### Unchanged Dev plugins

Every push to `dev` builds all five plugins, and the version compiled into them makes every build's
bytes differ. Updating an exchange plugin disarms the owner's accounts, so `scripts/dev-catalogs.mjs`
lists a new build of a plugin only when something it is built from changed. It compares this commit
with the one that the published entry was built from, which the entry's address names
(`<version>-<commit>-r<attempt>`). A build that never reached the feed is therefore never compared with.

What counts as a change (`scripts/plugin-inputs.mjs`):

- a file of the plugin's crate, or of a workspace crate it depends on, outside `tests/`,
  `examples/` and `benches/`; or a file from elsewhere that their source compiles in. A test module
  inside `src/` counts too, and so does what it includes
- a locked version that any of the five plugins uses on a shipped target, or the `Cargo.toml` of a
  crate of theirs: one cargo command builds them all, so they share features
- the workspace `Cargo.toml`, `rust-toolchain.toml`, `.cargo/` or `.github/actions/`
- `build.yml` up to the upload of the signed plugins, the scripts those steps run, and the `build` job
  of `dev-update.yml`
- the exact compiler. `build.yml` names Rust without its patch release, so the script reads the
  compiler's commit from the published package and from the new one.

An update of a GitHub runner image, such as a new linker, does not count.

The new build is also published when the comparison cannot be made: a list whose signature does not
verify, a commit that cannot be fetched, another protocol version, a missing target, an entry made for
another Stable version, a published package that is gone or does not match its hash, or source this
script cannot follow (a build script, a Rust module outside the crates, or a compile-time variable it
does not know). The workflow run
shows a notice for each plugin with the reason, and a warning when it could not be compared.

A published package that is there but cannot be downloaded says nothing about the plugin, so it is not
published again for that. The `plugins` job tries four times, with waits of 10, 30 and 60 seconds, then
fails and nothing is published.

#### When the package host refuses a request

Cloudflare or the host sometimes answers a runner with HTTP 403, for public downloads too. The
publisher tries a file again the same way, also after a broken connection or a server error, then
fails and leaves the feed as it was. Every attempt of a job comes from the same machine, so trying
again does not help where its address is what is refused. Choose **Re-run failed jobs** then: it takes
other machines, and does not build again.

The log names the Cloudflare ray of each refusal. Search for it in Cloudflare under **Security** >
**Analytics** > **Events**, where **Service** says what refused the request. Without an event there,
the answer most likely came from the host itself.

The publisher uploads only the new packages. It downloads each kept one and compares it with the
package the signed list names. A kept entry must also still be the one in the feed when the feed is
replaced. If either fails, nothing is published: run **all** jobs of the workflow again.

To have every plugin published again, change any file that counts for all of them, such as a comment in
the workspace `Cargo.toml`.

### Production transition

1. Land the workflows on the default branch (`main`). GitHub requires the workflow there for
   manual dispatch. Set the Forgejo base and `MOCHIPREP_STABLE_UPDATER_ENABLED=true` as
   **repository variables**. Leave `MOCHIPREP_DEV_UPDATER_ENABLED` disabled while seeding Stable.
2. In Forgejo, set the MochiPrep mirror interval to 5 minutes or the shortest interval the server
   allows. For the seed and bridge, use **Synchronize Now** in the repository's mirror settings
   after each successful publish and verify that the public manifest matches the GitHub feed.
   If the shortest interval exceeds 15 minutes, use **Synchronize Now** after each successful
   Dev publish to meet the Dev cadence. A launcher can take up to one additional check interval
   to see the synchronized manifest.
3. Manually dispatch **Publish Stable update to Forgejo** from `main` to seed the current Stable
   release. Check that the mirrored Stable manifest contains the original publication timestamp,
   and verify its signed updater files through anonymous Forgejo downloads. Dispatch this workflow
   again if a promoted prerelease or a skipped release event leaves the feed behind.
4. Test both Windows installer formats and both macOS and AppImage architectures with test keys
   and test data. Check that Stable can open databases migrated by the tested Dev builds.
5. Publish the next signed Stable release from GitHub with the Forgejo base embedded. Keep its
   GitHub `latest.json` and signed assets available for old Stable clients. Verify both a GitHub
   bridge upgrade and a Forgejo upgrade before enabling the Dev publisher.
6. Legacy Dev builds have the old feed URL embedded. To migrate them, manually install a current
   Forgejo-enabled build or switch the old build to Stable and wait for a newer eligible GitHub
   Stable release. Include these instructions in the bridge release notes.

### Dev package retention

Keep the five most recent versions of `mochiprep-dev`, plus every version referenced by the
GitHub or Forgejo Dev manifest. Packages younger than seven days are also kept. Review registry
usage before enabling Dev and during rollout.

For a cleanup, pause Dev publication, let in-flight runs finish, then synchronize the mirror.
Read both Dev manifests and both copies of `dev/plugins.json` and `dev/integrations.json`, and record the package version from
each platform and plugin URL. The plugins can be in other folders than the app, and in several: a
plugin that did not change stays in the folder of the build that made it, which can be far older than
the five most recent, and a re-run of the publisher alone can leave plugins in the folder of an earlier
attempt. Deleting a folder that a live list names breaks installing that plugin until the next Dev
build, which finds the package gone and publishes a new one. If a live file cannot be read, postpone cleanup. In the Forgejo package owner's cleanup settings, use the
Generic type and full `package/version` matching. Set **Keep the most recent** to 5,
**Remove versions older than** to 7 days, and **Remove versions matching** to `mochiprep-dev/.+`.
Set **Keep versions matching** to the full package/version strings read from all six files,
escaping dots and joining distinct entries with `|`. Preview the candidates before deleting
them. Only allow the rule to run while publishing is paused and the keep list is current.
Disable it before resuming Dev. This also makes incomplete uploads eligible after the grace period.
