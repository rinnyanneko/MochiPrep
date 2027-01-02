# The desktop launcher

MochiPrep runs as a tray app. It starts the backend in the background and opens the interface in its own window.

## Where things live

Your data is kept in these folders. The bundle identifier is `io.github.rinnyanneko.mochiprep`.

| What | Windows | macOS | Linux |
|---|---|---|---|
| Launcher settings (`launcher.json`) | `%APPDATA%\io.github.rinnyanneko.mochiprep` | `~/Library/Application Support/io.github.rinnyanneko.mochiprep` | `~/.config/io.github.rinnyanneko.mochiprep` |
| Database (`mochiprep.db`) | `%APPDATA%\io.github.rinnyanneko.mochiprep` | `~/Library/Application Support/io.github.rinnyanneko.mochiprep` | `~/.local/share/io.github.rinnyanneko.mochiprep` |

The interface's own saved preferences (such as its theme) are kept separately. On Windows, they are in `%LOCALAPPDATA%\io.github.rinnyanneko.mochiprep\EBWebView`.

Operation logs live in `logs/` beside the database. Each backend start replaces `latest.log` and creates a UTC-dated session log. Both record operation results. In **Settings → General → Operation logs**, choose how many dated logs to keep. The default is 10. Set 0 to keep only `latest.log`, or −1 to keep every dated log. The log records authenticated changes, agent cycle outcomes, and paper execution events. Request bodies, credentials, and provider responses stay out of the files.

Changing the port starts those saved preferences fresh, because they belong to the old address.

## How it behaves

- The backend does not start until you accept the current risk warning. If you decline, or close the warning, MochiPrep quits.
- On first start with an empty data folder, MochiPrep offers once to import an existing data folder, such as one from an earlier version. The original folder is not changed.
- The backend uses port 8787 by default. You can change it in **Settings** (1024 to 65535). If the port is busy, the tray shows `Error: port <p> is in use`. If Windows has reserved it, the tray shows `Error: port <p> is reserved or blocked by the system; choose another in Settings`. Hyper-V, WSL and Docker reserve port ranges, and the ranges can change when you restart, so a port that worked before can stop working. `netsh interface ipv4 show excludedportrange protocol=tcp` lists them. MochiPrep does not pick another port by itself.
- Closing the interface window does not stop the backend. Agents keep running in the tray.
- Left-click the tray icon to open the interface, or to bring it to the front. Right-click it for the menu. On Linux, any click opens the menu, which has **Open interface**.
- **Quit** and **Restart** ask `Stop MochiPrep's backend?` first if an agent is running, a real account is armed, or the backend's state cannot be read.
- **Disarm all** is always safe and is available while a real account is armed.
- On macOS there is no Dock icon. Quit is available in the tray menu and in the desktop interface.
- On Linux without a tray (for example GNOME without the AppIndicator extension), a small panel window with the same items replaces the tray icon.
- Quitting the launcher stops the backend cleanly.
- **Settings → General → Desktop** in the desktop interface provides the update channel, startup at login, desktop notifications, the backend port, Restart, and Disarm all. The launcher's tray and native Settings window are also available. The launcher grants desktop commands to its own interface window while it shows the running backend's address. Regular browser tabs have no desktop controls.

## Updates

**Stable** is the default channel. It checks at startup and every 24 hours. When available, **Dev** checks at startup and every 15 minutes for the latest successfully published build of the `dev` branch. Forgejo-enabled builds download both channels from the MochiPrep Forgejo mirror. Desktop Settings shows the installed and available versions, with their short commit SHA when included in the build. Use **Check and download updates automatically** to disable background updates, or **Check for updates** to refresh the enabled channel.

- **Windows, the macOS app and the Linux AppImage** download and verify the update while the backend runs. Choose **Install and restart** in the desktop interface or the update item in the tray when it is ready. The launcher asks before stopping the backend if agents are running, a real account is armed, or it cannot read the state. If the launcher detects an installation error, it restarts the previous backend. On Windows, reopen MochiPrep if you cancel the installer after it has opened.
- **On Windows, an update keeps who MochiPrep is installed for.** A copy for everyone on the computer asks for administrator rights each time, and a copy only for you does not. To change who it is for, uninstall it and run the installer again. Uninstalling keeps your data unless you choose to delete it.
- **If you installed the `.msi`** that releases up to 0.3.0 also had, the next update replaces it with the `.exe` install, for everyone. Your data stays.
- **A `.deb` or a distribution package** updates through your package manager. The item reads `v<version> available` and opens the release page.

Switching from an installed Dev build to Stable keeps the current app running and clears any pending Dev download. The launcher waits for a later Stable release that can upgrade the installed version. When the new package is ready, install it from the same update controls.

If you installed a Dev build from before the Forgejo move, install a current Forgejo-enabled build manually to resume Dev updates. You can also switch the old build to Stable and wait for a newer Stable release from GitHub that includes the Forgejo feed.

Updates are signed, and an update without the right signature is refused.
