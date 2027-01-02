# MochiPrep

*Your cute little AI trading companion.*

MochiPrep is a local AI trading terminal for USDT-margined perpetuals: crypto, and the stock, ETF and commodity contracts the exchanges list. You bring your own AI key, and AI agents trade for you on a simulated paper account, on OKX, Bybit or Binance Demo Trading, or on a real OKX, Bybit or Binance account. Everything runs on your own computer.

> **DYOR: do your own research.** MochiPrep is not financial advice. AI output can be wrong, and you are responsible for your own trades. Simulated results are not predictions of future performance.

> **Real money:** MochiPrep's tests run OKX, Bybit and Binance trading only against simulated exchanges. The developer has tried OKX on a real account and found no problems, but has not worked through every point that is still unconfirmed. Bybit and Binance have never run against Demo Trading or a real account. Read [Exchanges and exchange plugins](docs/EXCHANGES.md) before connecting a real account.

## Install

Download the build for your system from the [latest GitHub release](https://github.com/rinnyanneko/MochiPrep/releases/latest) and start MochiPrep. A tray app starts the backend and opens the interface in its own window. On first launch you read and accept the risk warning; nothing runs before that.

| System | Download |
| --- | --- |
| Windows | `.exe` installer, one per CPU type. It shows the license, then asks who to install for (only you, or everyone on the computer) and where |
| macOS | `.dmg`, one per CPU type (Apple silicon or Intel) |
| Linux | `.deb` (`sudo apt install ./MochiPrep_*.deb`) or `.AppImage` (`chmod +x MochiPrep_*.AppImage`, then run it) |

### Arch Linux

Download the [latest PKGBUILD](https://github.com/rinnyanneko/MochiPrep/releases/latest/download/PKGBUILD) into an empty folder. GitHub Actions generates it for each release with a SHA-256 checksum for the matching source archive. The following commands build and install MochiPrep from the official release.

```bash
sudo pacman -S --needed base-devel
```

```bash
makepkg -si
```

`makepkg` installs everything the build needs from the official repositories, then builds and installs the package. The build compiles Rust code, so it takes several minutes.

Your data lives in your operating system's application data folder. See [the launcher guide](docs/LAUNCHER.md#where-things-live) for the exact paths. Nothing else is required: no Docker, no account, no paid service.

### Unsigned builds

The installers are not code-signed by Windows or Apple, so your system warns you the first time.

- **Windows:** SmartScreen shows "Windows protected your PC". Choose **More info**, then **Run anyway**.
- **macOS:** the first launch is blocked. Open **System Settings > Privacy & Security**, scroll to the message about MochiPrep, and choose **Open Anyway**.
- **Linux:** no prompt. Mark the AppImage executable first.

### Updating

- Windows, macOS and the Linux AppImage update from the tray. When a newer release exists, the menu shows an update item. Clicking it downloads, installs and restarts.
- A `.deb` updates through your package manager. The tray only shows that a new version exists and opens the release page.
- To update the Arch package, download the latest release's PKGBUILD and run `makepkg -si` again. The tray shows when an update is available.
- The launcher checks for a new version at start and every 24 hours. Turn this off with **Check for updates automatically** in Settings.

## Build from source

You need Node.js 22.13 or newer, pnpm 12 (pinned in `package.json`), and a Rust toolchain. Node is only used for the web UI; the backend is Rust.

```sh
git clone https://github.com/rinnyanneko/MochiPrep.git
cd MochiPrep
pnpm install
pnpm build
pnpm start
```

Then open <http://localhost:8787>. The release server embeds the UI and listens on `127.0.0.1` only. The [RSS feed](docs/RSS.md), if you turn it on, has a port of its own that your network can reach.

To run it in Docker instead, see [Self-hosting with Docker](docs/SELF_HOSTING.md). The image is built from source with `docker compose up -d`.

The data folder for a source build is `.mochiprep/` in the repository. For development setup, tests and installer builds, see [Development](docs/dev/DEVELOPMENT.md).

## Getting started

Add an AI provider and its key in **Settings > AI**, then create an agent in **AI > Agents** on a paper account. Pick **Replay** in the top bar to trade recorded market data, or **Live OKX** for live prices.

The replay plays recorded one-minute bars of the pairs and dates you pick: press **Choose replay dates** in the top bar (or the database button once a replay is loaded). Pick an exchange, then pairs from its list; each pair's bars come from its own exchange, so one replay can play OKX's BTC and Bybit's BTC side by side on the same clock. Any pair in an exchange's list can be replayed, up to 20 at once in all; a pair that a replay agent, position or open order uses is always included. Bybit and Binance pairs need that exchange's plugin installed, and a pair Binance has not reported leverage brackets for waits for a connected Binance account, as on live paper. Up to 90 days, ending yesterday at the latest; 4 more days before your start are downloaded too, so indicators are ready on the first bar. Before anything downloads, MochiPrep tells you how long it should take (about half a minute per day for ten OKX pairs, set by each exchange's rate limit; Bybit and Binance send more minutes a request, so they are quicker) and how much disk it needs (about 0.8 MB per day). Bars are kept in the database, so what you have downloaded before is reused, and only the missing days of each pair are fetched. The same dialog lists what is saved and deletes what you no longer need, except the dates the loaded replay is playing. A replay paper account belongs to one exchange and trades only that exchange's bars and contracts. Every agent on the replay sees the same bars, so runs are comparable. Replay trades, PnL and leaderboard results are simulations on past data, not forecasts. Without a network connection (`MOCHIPREP_OFFLINE=1`), the replay plays a bundled synthetic tape instead.

## AI providers

Add a provider in **Settings > AI**, paste its key, and pick it when you create an agent. Supported providers:

- OpenAI and OpenAI-compatible services, including local models such as Ollama
- Anthropic Claude
- Google Gemini
- DeepSeek
- OpenCode
- OpenRouter

Step-by-step instructions for getting each key are in [How to get API keys](docs/API_KEYS.md).

By default, AI keys are saved **unencrypted** in a local database, so they survive restarts. To protect them, set a **master password** in **Settings > Security**. AI keys are then stored encrypted, and you unlock once after each restart. There is no password recovery. See [How to get API keys](docs/API_KEYS.md) for details.

Model output is checked strictly, and it must pass the risk checks before any order is placed. Keys are never shown in the browser or written to logs.

## Agents: suggest or trade automatically

An agent trades one pair or several, up to ten. With several, one AI call each cycle sees every pair's market data and decides each of them; every pair's decision then goes through the risk checks on its own, one after another, and gets its own record in the history.

When the risk checks refuse a decision, or the model's reply cannot be read, the agent asks the model once more in the same cycle. It shows the model its refused reply and each reason, for example a missing stop loss, so it can fix the decision or hold. Only the refused pairs are asked about again; a pair that already traded or held keeps its decision. A second refusal ends the cycle. The decision's details show the refused try, and its tokens and cost count toward that decision. The retry uses the same market data and risk limits, so it never loosens a check, and a cycle can make up to two model calls.

A running agent also runs at once, without waiting for its interval, when a position on one of its pairs changes without it: a stop loss, take profit or trailing stop fills, a resting entry fills, or you trade that pair yourself. Its own orders do not wake it. A paper account notices on the next price update. An exchange account notices on the next sync: every 5 seconds, or within about a second when the exchange's private stream reports the change, so the agent's own OKX order waits one more sync before it counts as seen. A change by someone else on that pair within those few seconds may be taken for the agent's own; the agent then sees it on its next scheduled run. The decision's details show **A position changed** as what ran it. A liquidation still pauses the account's agents instead. Each run is a model call, so a busy pair costs more.

To correct an agent, type a message in the box on its card and press **Send**, for example "funding flipped, stay flat". It runs one cycle at once, with the message added to that prompt only; the decision's details show what you sent. If a cycle is already running, or this one stops before asking the model (stale data, for example), the message goes with the next cycle instead. A message is guidance like the strategy notes: it cannot change the risk limits, and every order still goes through the risk checks.

**Min confidence** in an agent's risk limits holds back new positions the model states less confidence in, for example 70%. It is off at 0. Closing or protecting a position is never held back. The confidence is the model's own guess, not a calibrated probability, so a high floor does not make trades more likely to win; it only makes the agent trade less.

**Trail instead of take profit** makes an agent exit winners with a trailing stop rather than a fixed target. Every new position must carry a trailing stop with an activation price on the profitable side of the entry, so the stop only starts following the price once the trade is in profit, and no take profit. A stop loss is still required, even with **Require a stop loss** off, and it still sizes the trade. A decision that breaks this is refused by the risk checks, not changed. Turning it on also allows trailing stops for that agent. Positions that already have a take profit keep it, but the agent cannot set a new one.

**Staged trailing exit** makes an agent leave a position in stages, with up to five trailing stops that all rest at once, instead of a fixed target. The first closes the whole position and starts at once; the later ones can start once the trade is in profit and close a part or all of it with a tighter distance. You choose an exact number of stages, or a maximum and let the agent pick. It works only on paper, replay and OKX accounts for now, has never run on OKX itself, and cannot be combined with **Trail instead of take profit**. It changes how wins and losses are spread; it does not promise better results. You can also set several trailing stops on such a position yourself, from its pencil button. See [Paper engine](docs/PAPER_ENGINE.md#several-trailing-stops-at-once).

Each agent has one of two modes:

- **Suggest to me** (the default for new agents). The agent shows its entry, stop and target on the chart and in a list. Nothing is ordered until you accept. Accepting runs the risk checks again and resizes the order at current prices. Suggestions expire after one agent interval.
- **Trade automatically.** The agent places approved orders without asking you first.

### Let an agent choose its pairs

Press **AUTO**, the first button among the pairs in the agent form, and the agent picks its own pairs from everything its exchange lists. You set three things: the most pairs it may have at once, how often it looks again (every 1, 4, 12 or 24 hours), and pairs it must never choose.

Each look starts with fixed rules. A pair stays only if it is crypto, was listed at least 30 days ago, traded at least 10 million USDT in the last 24 hours, and has a bid/ask spread of at most 0.05%. Pairs that another agent already has on the same account, or that the account already holds, are left out, and so are built-in pairs you removed from OKX's list. The agent's own model then picks from at most 25 of the rest, plus the agent's current pairs, by the agent's strategy notes. That is one more AI call for each look. If nothing suits, the agent has no pairs and opens nothing until the next look.

A pair that is dropped while a position or an entry order is still open on it stays with the agent, which can only protect or close it, and leaves once nothing is open. Choosing pairs never places an order: every trade still comes from a normal cycle and goes through the same risk checks and limits. When a look fails, the agent keeps the pairs it had, and its card says why.

The agent's card and the Arena show **AUTO** where the pairs would be; hover it to see them. Each look is also an entry in the agent's decisions, with what was picked, kept or dropped, and why. **Scan now** in that entry looks again at once. The reasons are the model's own words and are not checked, and pairs an agent picks are not more likely to do well than yours.

AUTO works only on live paper accounts for now, not on Demo or real accounts, and not in the replay. The exchange's plugin must be installed and recent enough. On Binance an agent chooses only among pairs whose leverage limits have been read, which happens for the pairs on your list once you connect a Binance account (Demo or real).

## Agent templates

A template is a saved set of agent settings: strategy instructions, timeframe, schedule, execution mode, news, trailing stops and risk limits. It can also carry a risk level, **Low**, **Medium** or **High**, to choose by. The level is only a label: the risk limits are what holds an agent. When you create an agent, pick one under **Start from template** to fill in the form, then change anything you like before saving. The template only fills in the form. The agent's limits are checked when it is created, and every order still goes through the risk checks. Provider, model, pair and account are chosen per agent, so templates do not store them.

MochiPrep includes eight built-in templates. They are starting points, not proven strategies. All of them use Suggest mode and require a stop loss.

| Risk level | Template | Trades | Leverage, risk per trade, daily loss |
| --- | --- | --- | --- |
| Low | Conservative | 1h trend pullbacks, fixed target | 2x, 0.25%, 1% |
| Low | Balanced | 15m trend pullbacks, fixed target | 3x, 0.5%, 2% |
| Medium | Trend following | 1h breakouts with the trend, one trailing stop | 5x, 1%, 3% |
| Medium | Trend pullback | 1h trend pullbacks, fixed target | 10x, 0.5%, 2% |
| Medium | Staged pullback | 1h trend pullbacks, three trailing stages | 10x, 0.5%, 2% |
| Medium | Fast staged pullback | 15m trend pullbacks with looser entries, three trailing stages | 10x, 1%, 3% |
| High | Range reversion | 5m, from the edges of a range, fixed target | 10x, 2%, 6% |
| High | Staged breakout | 15m breakouts, three trailing stages, up to three positions | 10x, 2%, 6% |

A built-in is Low when none of its limits is above what a new agent starts with, Medium with more leverage or up to 1% per trade and 3% a day, and High above that. Higher leverage uses less margin for the same risk, since the stop distance sizes the position, but a fast move past the stop costs more. Ten losing trades in a row take about 5% of the account at 0.5% per trade, 10% at 1% and 18% at 2%. The staged ones work on paper and OKX accounts. An exchange account's own limits in Settings still cap whatever a template asks for. To have any template read headlines, turn on **Read recent news headlines** in the form.

You need not explain the switches in the strategy instructions. Trailing stops, staged exits, news and learning from past trades each add their own rules to what the model is told. With a staged exit, the model is told to read a stop distance in your instructions as the first stage and a target as the start of the last one.

Open **AI > Agents > Templates** to manage them:

- **New template** creates your own from scratch.
- **Duplicate** copies any template, including a built-in one, so you can change it.
- **Edit** changes your own templates. Built-in templates cannot be edited, so updates to MochiPrep can improve them. Duplicate one to change it.
- **Delete** removes your own template. Deleting a built-in only hides it, and **Restore built-ins** brings back every hidden one.
- **Export** (on a row) or **Export mine** (all your own templates) shows a `.json` file you can download or copy. It holds only template settings, never keys or account details.
- **Import** reads an exported file, either picked from disk or pasted as text, and adds its templates as your own. A name that already exists gets a copy suffix. Each imported template is checked like one you create by hand, and the file is refused if it is not a MochiPrep template export. Only import files you trust, and review the templates before using them: strategy text is sent to the AI model, and an imported template may use Trade automatically.

Changing or deleting a template does not change agents already created from it.

## Paper trading and live prices

Switch the top bar to **Live OKX** to paper trade against OKX public market data. No exchange key is needed. Paper orders are simulated locally. With the Bybit or Binance plugin installed, **New account** also asks which exchange the paper account trades on. Its prices, pairs and contract rules then come from that exchange, again without a key, and it cannot be changed later. Its positions are valued and closed at that exchange's quotes: while its plugin is removed or cannot run, they are only shown, without a price, and closing waits until quotes come again. If the exchange stops listing a pair you hold, the position can still be closed, but nothing new can be opened there. Binance reports leverage limits only to a connected account, so a Binance paper account opens no position on a pair until you have connected a Binance account (Demo or real) once. See [How paper trading works](docs/PAPER_ENGINE.md) for the rules.

The chart on **Trading** shows the selected account's trades: markers that say what each fill did (such as `OPEN LONG` or `CLOSE LONG`), the entry line with live PnL, and the stop, take-profit, trailing stop, liquidation and limit levels. Hover a marker to see the fill's size, price and fee.

## Trading pairs

Each exchange has its own pair list, and the same symbol on two exchanges is two pairs. Every list starts with ten pairs: BTC, ETH, BNB, XRP, SOL, TRX, HYPE, ZEC, DOGE and LINK, the largest coins by market cap that OKX lists as USDT perpetuals (stablecoins left out, as of 2026-11-22). To trade another coin, pick the exchange in **Settings > Exchanges** and add it there; only pairs that exchange lists can be added. Any live USDT perpetual the exchange lists on crypto, a stock or ETF, or a commodity can be added, and its contract specifications are read from that exchange. The pair lists and pickers show stocks and ETFs, and commodities, apart from crypto. An agent on a stock or commodity pair is told what the pair is and that its home market can be closed while the contract trades; MochiPrep does not know trading hours or holidays, and agents may trade at any hour the exchange does. Forex and pre-market contracts (companies not listed yet) cannot be added. Binance trades stock and commodity contracts only once you have signed its TradFi agreement on Binance; MochiPrep never signs it for you. To replay a pair you added, tick it in the replay data.

You can remove any pair there, the built-in ones too, unless an agent, an open position or an open order on that exchange uses it. One pair always stays. A removed pair leaves the pair lists, its prices are no longer followed, and new orders and agents on it are refused. Add it again, or press **Restore built-in pairs**, to get it back. It also comes back by itself if a connected account turns out to hold a position on it, or an open order placed by MochiPrep, so you can always close it. An unfilled order you placed in the exchange's own app does not bring it back until it fills. At least one pair always stays in the list.

An agent on **AUTO** adds the pairs it picks to its exchange's list, where they are marked **AUTO**. Such a pair leaves the list by itself once no agent, position or order uses it; while a Demo or real account on that exchange is disconnected it stays, since that account may hold it. Add it yourself to keep it.

## Trading Arena

The arena (**AI > Arena**) ranks agents side by side, in five views: **Historical replay**, **Live paper** (live prices, paper accounts), **OKX**, **Bybit** and **Binance** (Demo Trading and real accounts). Paper agents chart their account's equity. Exchange agents chart their own P&L since they were made instead, since deposits and transfers move an exchange account's equity. An exchange agent that shares a pair with another agent on the same account has no P&L of its own. The Bybit view counts open positions only: closed Bybit positions cannot be rebuilt from Bybit's closed-PnL records, so they are not in its results. The Binance view counts open positions only too, since Binance keeps no record that rebuilds a closed position. **Export CSV** on the leaderboard gives the view's rows as a CSV file you can download or copy, in leaderboard order.

## Language and trading terms

The web interface comes in English, 繁體中文, 简体中文 and 日本語. It follows your browser until you pick one under **Settings > General**. Messages from the backend, alerts and the desktop launcher's own windows are in English only.

The same card sets your words for direction (LONG / SHORT, BUY / SELL, the local words, or your own) and for profit and loss (PnL, P&L, the local word, or your own). The local words follow the interface language, such as 做多 / 做空 and 買入 / 賣出, or ロング / ショート and 買い / 売り; English offers none. Orders and fills say whether they open or close a position, so the SELL that ends a long reads **CLOSE LONG**. When MochiPrep cannot tell, it shows the plain BUY or SELL. These choices stay in your browser and only change what is shown.

## Notifications

In **Settings > Integrations**, set up a Discord webhook or an [RSS feed](docs/RSS.md), or use the [Telegram bot](docs/TELEGRAM.md) or [Discord bot](docs/DISCORD.md) plugin described below, to hear about events away from the screen: an agent auto-pausing, a lost exchange sync, a saved key that cannot reconnect, and an exchange position opening, changing size or closing, or left without an exit that its entry asked for. MochiPrep can also tell you when an agent suggests a trade (live data only, not replays) and when an exchange refuses your API key because of your IP address, which happens when your home IP changes. That alert comes from the regular sync and from reconnecting a saved key; connecting by hand shows the exchange's error on the page instead. It names the IP the exchange saw when its error says it (OKX and Binance do; Bybit does not). If you allow it, MochiPrep then asks `api.ipify.org` for this computer's public IP instead and says it was looked up, since it may not be the address the exchange saw; this is off until you turn it on.

In **Settings > Notifications**, choose for each event **Off** or **On** for the desktop, and **Off**, **On** or **Ping** for the Discord webhook and each place a plugin posts to, separately. The RSS feed has **Off** and **On**. **Ping** mentions the Discord user ids listed on the webhook's page, so your phone rings; in a private chat with a plugin's bot, **On** arrives silently and **Ping** with sound. Use **Send test** to check them. Alerts are sent from your computer, so only while MochiPrep is running and online. A position alert says what happened to the position, not why: it does not tell a fill from a stop, a take-profit or a trade you made yourself.

The alert of a close leads with the **realized PnL** and adds the size, the entry and exit price, the leverage and, where the exchange reports them, the fees, the funding, how long it was held, and a liquidation or auto-deleveraging. The figures are the exchange's own, never an estimate, so the alert can take up to about 20 seconds while MochiPrep waits for them. If they do not come, or cannot be told apart from another trade on the same pair, it is sent without them and says so. OKX and Bybit report the result after fees. On Binance it is the sum of the closing fills before fees, with the closing fee beside it when it was paid in USDT.

On an exchange, a take profit or trailing stop beside a fixed stop is sent only after the entry has filled. If it then cannot be placed, an alert says which exit is missing, why, and which stop loss is still in force. MochiPrep does not send it again, so set it on the position by hand if you still want it.

The **RSS feed** holds the newest 100 notifications for a reader on this computer or on your own network. It is off until you turn it on. Its link holds a key, and anyone on your network who has the link can read the feed, unencrypted, so use it only on a network you trust. MochiPrep does not put it on the internet. See [the guide](docs/RSS.md).

**Settings > Integrations** also runs plugins that connect MochiPrep to a chat platform, for example as a bot that can write to you privately. A plugin can post these notifications and, if you allow it, take commands from the people you list: show accounts, positions, agents, trades and charts, pause or stop agents, and, after a confirmation, start agents, close positions and execute suggestions. Arming an account, limits and keys stay in the app. MochiPrep's own are a [Discord bot](docs/DISCORD.md) and a [Telegram bot](docs/TELEGRAM.md) of your own, which you install there; it runs on your computer, so it works only while MochiPrep does. Anyone who wants to write another can start from the [integration plugin protocol](docs/INTEGRATION_PROTOCOL.md). An integration plugin runs as you, with no sandbox, so install only ones you trust. One that passes on your commands also passes on your confirmations, so it could confirm one itself.

The desktop app also shows the same events as system notifications, with no setup and with its window closed. Turn this off, or send a test, in **Settings > General > Desktop**. If the test does not appear, check that your system allows notifications from MochiPrep. A browser without the desktop app shows none.

## News

On live data, an agent can read recent headlines from RSS feeds. Turn this on per agent, and choose feeds in **Settings > AI**. Agents see up to 8 headlines from the last 24 hours, with headlines about their coin first.

Events outside crypto move it too, so up to three of the eight places are kept for the economy. The Federal Reserve's monetary policy releases and CNBC Economy are on from the start; the European Central Bank and the SEC are there to turn on. The Federal Reserve's own titles say that a decision is out, not what it was, so CNBC is there for the result. An agent that reads news is told to compare each headline with how the price has already moved, never to guess a result, and to wait for closed candles after such an event. It has no calendar of coming events, so it cannot step aside before one.

Headlines are untrusted input: they can be wrong, or written to mislead an AI. The risk checks still limit every order, but they cannot tell a misled decision from a sound one. On a real account, use Suggest mode when news is on.

## Learning from past trades

An agent normally starts every decision from nothing. Turn on **Learn from past trades** in its settings and each prompt also shows, per pair, what a trade costs and what the agent's own last closed trades made after fees: up to 30 summed up, once there are ten, and the last five one by one. MochiPrep computes these numbers; no AI writes them. The costs are estimates from the account's fee settings, not your exchange's own fee tier. This works on paper and OKX accounts. On Bybit and Binance, and when two agents trade the same pair on one account, only the costs are shown. A decision in History shows what its agent saw. A record of past trades does not predict the next one, and the risk checks stay the same.

## Trading on OKX

Connect an account in **Settings > Exchanges**, using Demo Trading or a real account. Your OKX key needs **Trade** permission and must **not** have Withdraw permission. Keys that can withdraw are refused. Step-by-step instructions are in [How to get API keys](docs/API_KEYS.md), and the safety rules are in [Exchanges and OKX](docs/EXCHANGES.md). The account's own limits cap every order from you or an agent, starting at 100 USDT per order. Change them at any time with **Ceilings** on the account's row, or from the form of an agent on that account.

## Trading on Bybit

Install the Bybit plugin in **Settings > Exchanges**, then connect an account there. The account must be a Unified Trading Account in Isolated Margin and one-way mode, and the key needs Contract Trade permission and must **not** have Withdraw permission. Trailing stops are not available on Bybit. Bybit has only been run against a simulated exchange, never Bybit Demo Trading or a real account; the list of what is unconfirmed is in the [Bybit appendix](docs/EXCHANGES.md#appendix-bybit).

## Trading on Binance

Install the Binance plugin in **Settings > Exchanges**, then connect a USDⓈ-M futures account there. The account must be in one-way mode and Single-Asset Mode, not Portfolio Margin, and MochiPrep sets each pair it trades to isolated margin. Create an **HMAC** API key with Futures enabled and **Withdrawals off**; keys that can withdraw are refused. Binance cannot hold a stop on an order before it fills, so each new fill is briefly unprotected until MochiPrep places its stop. Trailing stops are by ratio only. Binance has only been run against a simulated exchange, never Binance Demo Trading or a real account; the list of what is unconfirmed is in the [Binance appendix](docs/EXCHANGES.md#appendix-binance).

## Your data

- MochiPrep keeps its database and launcher settings in your operating system's application data folder. Only your user account should be able to read them. See [the launcher guide](docs/LAUNCHER.md#where-things-live).
- **AI keys** are unencrypted unless you set a master password. Anyone who can read the database, including backups and copies, can read unencrypted keys. Do not keep the data folder in iCloud, Dropbox or other sync folders.
- **Notification channels** (a Discord webhook URL) are stored like AI keys: unencrypted unless you set a master password, and never shown in the browser. So are an integration plugin's settings, such as its bot token. The RSS feed's link is stored the same way and shown when you ask for it; the notifications the feed holds are stored unencrypted, as your trades are.
- **Exchange keys** (OKX, Bybit and Binance) are kept only in memory by default, so they are gone after a restart. You can save them encrypted with your master password when you connect.
- Keys are never sent to a model or shown in the browser.
- If you turn on the RSS feed, devices on your network that have its link can read it from your computer.
- Requests leave your computer only to the AI provider you chose, to OKX, Bybit and Binance when you use them (the OKX public feed also serves live prices, OKX's replay history and OKX paper accounts; a paper account or replayed pair on Bybit or Binance reads that exchange's public feed), to the news feeds you turned on, to Discord or Telegram when you set up notifications, to the sites an integration plugin you installed connects to, and to `api.ipify.org` only if you turn on the public IP lookup.

## Current limits

- OKX, Bybit and Binance are the supported exchanges. Only linear USDT perpetuals with isolated margin and one-way position mode are supported: crypto, stocks and ETFs, and commodities. Forex and pre-market contracts are excluded. Stock and commodity orders have run only against the simulated exchanges, never on Demo Trading or a real account.
- OKX order handling is tested against a simulated exchange. The developer has tried it on a real account and found no problems, but that trial did not check every unverified point. See [Exchanges and OKX](docs/EXCHANGES.md) for what is still unverified.
- Paper trading uses one maintenance rate per pair, while exchanges use tiers: 0.5% on OKX and Bybit, and on Binance the rate of its first bracket. Simulated liquidation is less accurate on small coins and large positions.
- Paper fills, funding and liquidation are simplified. There is no order-book queue, partial liquidity, cross margin, or exact exchange-matching liquidation.
- Several trailing stops on one position work only on paper, replay and OKX accounts. On OKX they have been tested only against a simulated exchange, never on Demo Trading or a real account, though a real account can use them. See the [checks to do first](docs/EXCHANGES.md#several-trailing-stops-on-okx).
- Trailing stops and other protection changes on OKX have not been verified on OKX Demo Trading.
- Bybit has no trailing stops, and its closed positions are not counted in the Arena.
- The Discord and Telegram plugins have only been run against a simulated Discord and Telegram, never the real ones.
- Desktop notifications have not been seen on a screen yet: on the developer's computer, Windows refuses them from a build run out of the project folder. **Test desktop notification** in **Settings > General > Desktop** shows whether yours appear.
- Binance trails by ratio only, places each fill's stop after the fill, and its closed positions are not counted in the Arena.
- Other exchanges are planned but not available.

## Memory

Every release is measured on Windows x86_64 with the interface closed and the live OKX feed connected. The budgets are split:

- the backend (`mochi-server`) must stay at or under 32 MiB of working set;
- each exchange plugin process must stay at or under 20 MiB. The OKX plugin, which delivers the live feed, is one such process.

The total of the backend and its plugins is reported but not gated. Each plugin is its own process, and a working set counts the shared libraries a process maps (TLS, HTTP, the async runtime) in every process that maps them, so the sum counts that shared code more than once. Measure it yourself with `node scripts/measure-memory.mjs --binary <mochi-server> --plugin <okx .mochiplugin> --gate` after a release build.

## Not affiliated

MochiPrep is not affiliated with OKX, Bybit, Binance, Discord or Telegram. Its plugins for them show **By MochiPrep**: MochiPrep makes and signs them, those companies do not.

## License

MochiPrep is licensed under the [GNU Affero General Public License](LICENSE), version 3 or (at your option) any later version. If you run a modified version as a network service, you must offer its users the source.

Charts use [TradingView Lightweight Charts](https://www.tradingview.com/lightweight-charts/) (Apache-2.0), copyright TradingView, Inc.

## Documentation

- [How to get API keys](docs/API_KEYS.md)
- [Exchanges, OKX, Bybit and Binance](docs/EXCHANGES.md)
- [Use MochiPrep from Discord](docs/DISCORD.md)
- [Use MochiPrep from Telegram](docs/TELEGRAM.md)
- [Read your notifications in an RSS reader](docs/RSS.md)
- [Plugin protocol](docs/PLUGIN_PROTOCOL.md)
- [Integration plugin protocol](docs/INTEGRATION_PROTOCOL.md)
- [How paper trading works](docs/PAPER_ENGINE.md)
- [The desktop launcher](docs/LAUNCHER.md)
- [Self-hosting with Docker](docs/SELF_HOSTING.md)

For developers:

- [Development](docs/dev/DEVELOPMENT.md)
- [Architecture](docs/dev/ARCHITECTURE.md)
- [Desktop launcher (development)](docs/dev/LAUNCHER.md)
- [Roadmap](docs/dev/ROADMAP.md)
