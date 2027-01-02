# Read your notifications in an RSS reader

MochiPrep can put the notifications it sends into an RSS feed. A reader on the same computer, or on another device on your network, follows it with one link. There is no account and no bot to set up.

The feed comes from your computer. It can be read only while MochiPrep is running there and, if you set a master password, unlocked. Nothing is added to it otherwise.

## Turn it on

1. Open **Settings > Integrations** and press **Settings** beside **RSS feed**.
2. Keep port 8788, or enter another from 1024 to 65535 that no other program uses, and press **Turn on**.
3. If Windows asks whether to allow access, choose **private networks**. Without it, only this computer can read the feed. Then check that Windows has your network set to **Private**, in **Settings > Network & internet** under your Wi-Fi or Ethernet network's properties. It often sets a new network to Public, and then other devices stay blocked. Do this only for a network you trust.
4. Press **Show the link**. There is one link for each network this computer is on, and one that works only on this computer.
5. Copy the link of the network your other device is on, usually Wi-Fi or Ethernet, and add it to the reader there.

Turning it on switches every event on for the feed. Choose which events it gets in the **RSS** column of **Settings > Notifications**. **Send test** adds a test entry.

The feed holds the newest 100 notifications since it was turned on, also after a restart. How soon you see one depends on how often your reader checks. For something urgent, use Discord or Telegram with **Ping**.

## Who can read it

**Treat the link like a password.** It holds a random key. Anyone on your network who has the link can read the feed, which shows account names, pairs, sizes, prices and what your agents suggest. It never shows an API key, and nobody can trade or change a setting through it: the feed has a port of its own that answers this link and nothing else.

- **It is not encrypted.** Someone who can watch the traffic on your network can read the feed and its link. Use it only on a network you trust, not in a café or a hotel.
- **It answers only private addresses**: this computer, your local network, and a VPN such as Tailscale. A request from an internet address is dropped.
- **If the link got out,** press **Make a new link**. The old one stops working at once, and the entries stay.
- **Turn off** closes the port and deletes the link and the entries.

The link is stored like an AI key: unencrypted unless you set a master password. The entries are stored unencrypted, as your trades are.

## Read it away from home

MochiPrep does not put the feed on the internet. Do not forward its port on your router: the link would then travel unencrypted, and MochiPrep would drop the requests anyway.

- **A VPN between your own devices**, such as Tailscale, is the simplest way. Its address shows among the links, and it encrypts the traffic.
- **A tunnel or a reverse proxy with HTTPS** also works, if it runs on the same computer. Point it at `http://127.0.0.1:8788`, and in your reader replace `http://127.0.0.1:8788` in the link with your own `https://` address. Every request then comes from this computer, so MochiPrep cannot tell who is asking: the key in the link is the only protection left.

An online reader, such as Feedly, fetches feeds from its own servers. It can only read yours through such a tunnel, and the service then holds your link and your notifications.

## If the reader finds nothing

- **The row says "Not available"**: another program uses the port. Its page says so. Choose another port.
- **It works on this computer but not on another device**: check that both are on the same network, that you copied that network's link, that your firewall allows MochiPrep on private networks, and that Windows has the network set to Private. Guest Wi-Fi often keeps devices apart.
- **It worked before**: your computer may have a new address. Copy the link again. A fixed address for this computer, set in your router, avoids this.

## Before you go back to an older version

Versions up to 0.3.0 have no feed. Turn the feed off before you install one of them, whether or not you use a master password. If you leave it on:

- **That version cannot turn a master password off**, whether you set it before or after going back. It names an RSS channel that it has no setting for. Installing a newer version again and turning the feed off there solves it.
- **The feed may lose its events.** This happens once you change an event or a ping in that version, or remove a plugin there that gets notifications. In a newer version the feed then shows as on but gets no notifications, until you choose its events again in the **RSS** column of **Settings > Notifications**.

## In Docker

Publish the feed's port as well, in `compose.yaml`:

```yaml
    ports:
      - "127.0.0.1:8787:8787"
      - "192.168.1.20:8788:8788"   # your machine's address on the network you trust
```

The links MochiPrep shows then hold the container's address. Replace it with your machine's.

Docker may pass every request on from an address of its own, so MochiPrep may not be able to tell a request from the internet from one on your network. Publish the port only on a private address, never on every interface of a machine the internet can reach. This has not been tried on a Docker host.
