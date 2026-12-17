# Desktop notifications

**Why:** alerts reach Discord, Telegram or someone looking at the page. With the window closed and
no channel set up, the owner hears nothing. Approved on 2026-12-17.

**Approach:** the launcher shows them. The backend keeps the last 64 alerts in memory, each with a
number, and the launcher's 3-second poll asks for those after the last number it saw.

- Not chosen: the browser's Notification API (needs the page open) and the backend showing them
  itself (on Windows and macOS a notification belongs to the installed app, which is the launcher).
- The events and words are the ones in Settings > Notifications. The title is the card's title; the
  body is its fields on one line, then the reason, cut short.
- A switch in Desktop settings, on by default. It lives in `launcher.json`, because it belongs to
  this computer. While it is off, alerts are still read past, so turning it on shows no old ones.
- A test button, because the system can block an app's notifications. It reports an error only if
  the system refuses the call; a system that hides notifications quietly cannot be detected.
- `notify-rust` is called directly, not through Tauri's plugin: the plugin drops errors and
  replaces `window.Notification` in every page.
- Alerts are not stored: those from before a backend restart are gone. A new backend numbers them from
  1 again, so the launcher forgets its last number whenever the backend changes state.
- A browser without the launcher gets none.
