# Integrations page: Discord webhook, RSS feed, and who made a plugin

**Status:** approved by the owner on 2026-12-23. Nothing is built.

**Why:** the owner found the Discord webhook's setup under Settings > Notifications, where it does
not belong. They want notifications to go out as an RSS feed too. They also worry that "Official"
beside a name like OKX or Telegram reads as if that company made the plugin.

**Goals**

- Everything that connects MochiPrep to somewhere else for notifications is set up in
  Settings > Integrations. Settings > Notifications only says which event goes where.
- An RSS reader on this computer, or on a device on the same network, can read the notifications.
- A plugin's badge says who made it.

**Not goals:** serving the feed to the internet or over HTTPS by itself (see Reading it from
outside); acting on a suggestion from the feed; reading news (Settings > AI has that);
moving Settings > Exchanges; renaming Integrations.

**Must not happen:** the feed opens a way to MochiPrep's own API, or keeps MochiPrep from starting.

## Approaches

For the feed:

1. An address on this computer only. The safest and smallest, but a phone cannot read it.
2. **Picked by the owner: an address the same network can read too.** It needs a port of its own,
   and what it sends is not encrypted.
3. A file the owner syncs or hosts. It could be read anywhere, but the owner would have to publish
   it, and anyone with its address could read it.

Listening on the network with the main port (`MOCHIPREP_HOST`) was ruled out: it opens the whole
API, including trading.

For the badge: "Verified" was considered. Discord and Telegram use a verified mark of their own, and
every plugin's signature is checked, third-party ones included, so it would not say who made it.

## Settings > Integrations

Two built-in rows come first, then the plugins as today:

    Integrations                                          [Upload plugin]
    ---------------------------------------------------------------------
    Discord webhook   Built in   Set up                        [Settings]
    RSS feed          Built in   Off                           [Settings]
    Discord   0.3.1   By MochiPrep   Running   Connected       [Settings]
    Telegram  0.3.1   By MochiPrep                              [Install]

**Settings** opens the row's own page, as a plugin's does.

- **Discord webhook:** the webhook URL, Remove, and the user ids a ping mentions, moved as they are.
  A saved webhook, its ids and its events do not change.
- **RSS feed:** see below.

Settings > Notifications keeps the table, **Send test** and the public IP lookup. It gets an **RSS**
column (Off or On) while the feed is on. With no webhook, feed or plugin set up, one line points to
Settings > Integrations. It replaces the line about Telegram.

## The RSS feed

It is off until the owner turns it on:

    RSS feed    Built in    On                                  [Turn off]
    Port  [8788]  [Save]
    Link  http://192.168.1.20:8788/rss/••••••••••       [Show]  [Copy]
    [Make a new link]
    Anyone on your network who has this link can read your notifications.
    What it sends is not encrypted. Use it only on a network you trust.

- **What it holds:** the newest 100 notifications sent to it since it was turned on, kept over a
  restart. Each has the same title, fields, reason and time as the other places get, in the owner's
  language and words, and no buttons. Names and reasons are shown as text, never as HTML.
- **Events:** turning it on switches every event on for RSS. The owner changes them in the table.
- **Send test** adds a test entry to the feed.
- **Turning it off** closes the port, deletes the kept entries and the link, and switches its events
  off.
- **Make a new link** keeps the entries, and the old link stops working at once.
- **Links:** one for each private IPv4 address of this computer, so a VPN's address shows as well, each
  with its network adapter's name: virtual machines and WSL add addresses a phone cannot reach.
  The page says that an address can change, and that Windows may ask to allow access: choose
  private networks, and have the network itself set to Private.
- **While MochiPrep is closed or its master password is locked,** the feed cannot be read, and
  nothing is added to it, as nothing is sent to the webhook then. Afterwards a reader gets the kept
  entries it missed.

## Safety

- The feed has its own listener, on its own port (8788 unless changed). It answers `GET` and `HEAD`
  for the link and 404 for anything else. It is handed the finished feed text and the key, and has
  no way to reach the runtime, the API or the web page. The main port stays on `127.0.0.1`.
- The link holds a random 128-bit key, compared in constant time.
- It answers only private addresses: this computer, `10/8`, `172.16/12`, `192.168/16`, `169.254/16`
  and `100.64/10` (Tailscale and similar). Some computers have a public address of their own, for
  example when they dial the internet connection themselves, and there the port must not answer the
  internet. IPv4 only.
- At most 32 connections at once, each closed after 10 seconds, so one that stalls holds nothing up.
- A link can leak, through a reader's own servers or a message it is pasted into. **Make a new link**
  is the answer to that.
- If the port cannot be opened, the row says so and the rest of MochiPrep runs as usual. The feed's
  port may not be the main port.
- The key is stored as the webhook URL is: sealed once a master password is set, never in a log or
  an error. The page gets it only when the owner presses **Show** or **Copy**.
- The kept entries are stored unsealed, as positions and trades already are.

## Reading it from outside

MochiPrep does not do this itself: without encryption, any network on the way would see the link and
with it the key. An owner who wants it runs a tunnel or a reverse proxy with HTTPS on the same
computer (Cloudflare Tunnel, for example) and points it at the feed's port. Its requests come from
this computer, so they are answered, whatever host name they carry. The guide says so, and that a
service such as Feedly then holds the link.

## Who made a plugin

- The badge **Official** becomes **By MochiPrep** (繁中「MochiPrep 提供」, 简中「MochiPrep 提供」,
  日本語「MochiPrep 製」). **Third party** stays.
- Settings > Exchanges says that MochiPrep makes and signs the OKX, Bybit and Binance plugins, not
  the exchanges. Today it leaves Binance out.
- The notice about moving from Dev to Stable says "MochiPrep's own plugins".
- Settings > Exchanges, Settings > Integrations and the README say: "MochiPrep is not affiliated
  with OKX, Bybit, Binance, Discord or Telegram."
- User guides change the same way. Code, API fields and signing keep the name `official`. "Official"
  stays where it means the company's own, such as an AI provider's official endpoint.

## How it is built

- `ChannelConfig` gets an RSS kind (port and key), so saving, sealing, unlocking and redaction work
  as they do for the webhook. The listener runs exactly while that config is loaded.
- The events are a list at the top level of the saved routing, which an older MochiPrep ignores. A
  new field inside each event would make it drop the whole routing.
- A migration adds a table for the entries. Entry ids never repeat, so a reader shows none twice.
- A known limit: after going back to a version without the feed, turning the master password off is
  refused while the feed's sealed config is there. Turning the feed off first avoids it.
- RSS 2.0. Text is escaped once for HTML and once for XML, without characters XML forbids.
- `if-addrs` is added, to list this computer's addresses.
- The README and docs/SELF_HOSTING.md say today that only this computer can reach the server. They
  are changed to name the feed as the exception. In Docker the feed's port has to be published, and
  the link needs the host's address in place of the container's.
- Two pull requests: the page, the webhook and the badge first, then the feed.

Left to the builder: file and component names, exact wording within the rules above, how the feed
text reaches the listener.

## Tests

- Feed: the right link answers with valid RSS; a wrong key, another path, another method and a
  public peer address get nothing useful; no API path answers on the feed's port; `<script>` and
  control characters in an agent's name stay text; the 101st entry drops the first; entries survive
  a restart; a new link stops the old one; a taken port is reported and MochiPrep still starts; a
  stalled client holds nothing up; with a master password the port opens only after the unlock.
- Feed: a request from this computer with a foreign host name is answered, as a tunnel sends it.
- Settings: a webhook and routing saved by v0.3.0 load unchanged; turning the feed on and off changes
  no other event; the key is in no settings answer, log or error.
- Page: both rows and their pages, the RSS column only while the feed is on, all four languages.
- Checked by the owner, since no test can: reading the feed from a phone on the same Wi-Fi, and the
  Windows firewall prompt.
