# Roadmap

Last reviewed on 2026-12-24, after v0.3.0. Everything outside [Done](#done) is a plan or an idea, not an implemented feature.

MochiPrep trades on paper and through OKX, Bybit and Binance. What it lacks most is not features but proof on the real exchanges, so that comes first.

## Next: prove what is built

These need the owner's own accounts and keys. In order:

1. **Several trailing stops on OKX.** They have been open to real-money accounts since 2026-12-23 and have only run against the simulated OKX. Go through the [five checks](../EXCHANGES.md#several-trailing-stops-on-okx) on Demo before the next release.
2. **The rest of the OKX list.** The owner tried a real account on 2026-12-06 and found no problems, but which points that covered was not recorded. Each one stays open until it is checked on its own, the private stream included. See the [OKX appendix](../EXCHANGES.md#appendix-okx).
3. **Bybit**, on Demo Trading first. It has never run against Bybit. See [what is not confirmed](../EXCHANGES.md#not-yet-confirmed-against-bybit).
4. **Binance**, on Demo Trading first. It has never run against Binance. See [what is not confirmed](../EXCHANGES.md#not-yet-confirmed-against-binance).

## Planned

1. **Order-book-aware limits.** Before opening a position, read the exchange's order book, estimate the average fill price, and shrink or refuse the order when it would move the price too far. Today sizing uses a fixed slippage estimate and never looks at depth. It limits entries only: an exit or a stop is never held back by a thin book.
2. **Skip a contract of an unknown kind.** A core that does not know the kind a newer exchange plugin sends would fail to read that exchange's whole pair list, crypto included (read from the code, not tested). It should leave out that one contract instead. This has to ship before any new kind of asset does.
3. **FX and CFD brokers.** They need calculation and execution models of their own (lots, overnight swaps, market hours, account currency); do not reuse perpetual assumptions. MetaTrader 5 is one way in, and one plugin would reach many brokers: a small program inside the owner's own terminal talks to the plugin, so MochiPrep never holds the broker password. Its margin is shared by the whole account and its trailing stops run in the terminal, not on the server. The owner asked for two brokers:
   - **XM** offers MetaTrader 5, demo accounts included, so it is the one to try first. Check whether the account nets or hedges positions: MochiPrep holds one direction per pair, so netting comes first. Broker reviews say it has no API of its own for clients, which leaves MetaTrader as the way in.
   - **Mitrade** cannot be connected as of 2026-12-24. It has only its own platform, and broker reviews say it has no MetaTrader, no automated trading and no API. Look again if it opens one; driving its app or website by script is not an option.

   A broker with an API of its own would need no terminal left running, and would fit the plugin model as the crypto exchanges do. Compare these before building for MetaTrader: the cTrader Open API, which reaches every broker on cTrader, and OANDA's v20 REST API, which accounts of OANDA Global Markets and OANDA TMS cannot use.

   FX perpetuals on the crypto exchanges are a different matter: see [New markets](#new-markets).
4. **Other crypto exchanges**, only after Bybit and Binance are proven.

## Ideas

Not decided and in no fixed order, apart from the first in each group being the one to look at first. Each needs its own design before any work starts.

### Safer trading

- **Cost check.** Refuse an entry whose fees and spread take too large a share of its stop distance. Today fees and fixed slippage make such a trade smaller, but nothing refuses it, and the live spread is not counted.
- **Exposure limit for a whole account.** The limits cap how many positions are open and how large each may be. Several agents can still all be long on coins that move together, which is close to one large position.
- **Scheduled events.** Hold back new positions around rate decisions and inflation reports. Agents can read news about the economy, but have no calendar of what is coming. This needs a source that is reliable and free to use. MetaTrader 5 has a calendar its programs can read, but only while it runs.
- **Market hours for stocks and commodities.** An optional hold on new positions while the home market is closed. MochiPrep has no source for trading hours and holidays yet, and must not guess them.

### More honest simulation

- **Paper fills from the order book.** Fill a paper order against the depth seen at that moment, so thin pairs stop looking cheaper to trade than they are. It can share the depth data of the order-book-aware limits. The replay has no recorded depth and would keep the fixed estimate.
- **Maintenance margin tiers.** Paper liquidation uses one rate per pair, so it is least accurate on small coins and large positions.

### Agents and results

- **AI spending limit.** Pause an agent when its estimated model cost for the day reaches an amount the owner sets. The cost of each decision is already estimated where the model's price is known; nothing acts on it.
- **Long only.** A switch that makes the risk checks refuse every SHORT. Today only the strategy text can ask for it, which a model may ignore. With 1x leverage it comes close to spot, apart from funding, and spot would need it anyway.
- **A baseline in the Arena.** Show buy-and-hold and doing nothing next to the agents, over the same period and after fees, so a rising market does not pass for a good agent.
- **How confidence turned out.** The model's stated confidence is uncalibrated. Show, per agent, how trades did at each level, so **Min confidence** can be set from a record instead of a guess. Say when there are too few trades to tell.
- **AUTO on Demo and real accounts.** An agent can choose its own pairs only on live paper accounts. Two things come first: the order-book-aware limits, since a scan can reach thin pairs, and Arena results over every pair an agent has traded, since an exchange agent's row reads only the pairs it has now.
- **Closed results on Bybit and Binance.** The Arena counts open positions only there, since neither exchange keeps a record that rebuilds a closed position. Look into rebuilding them from the fills MochiPrep has read.

### Signals from other programs

- **Signals from a MetaTrader 5 program (EA).** An agent that takes its trades from the owner's EA instead of an AI model, and places them on OKX, Bybit or Binance. The EA decides; MochiPrep sizes the trade and runs every risk check, and by default only suggests it. A signal gives its stop as a distance, since a broker's price is not the exchange's, and an entry without a stop is refused. That leaves out most grid and martingale EAs. It suits gold, crypto and stocks, not FX, until there is an FX market worth trading.

### Exchange gaps

- **Trailing stops on Bybit.** Bybit's is a setting on the position with no order id, so an unknown outcome cannot be looked up. A design has to solve that first.
- **Several trailing stops on Binance**, once they are proven on OKX.
- **Ed25519 keys on Binance.** Only HMAC keys work today, and Binance calls them deprecated.

### New markets

- **Spot on OKX, Bybit and Binance.** Buying and holding the coin itself: no leverage, no funding and no liquidation, on exchanges MochiPrep already talks to. It needs a model of its own, on paper first and then OKX, whose spot orders can carry a stop. What a design has to settle:
  - Spot has no position to read back and no reduce-only. MochiPrep must work out what it bought, at what price, from its own fills, and must never sell coins the owner already held.
  - A spot pair is written `BTC/USDT` in MochiPrep and a perpetual stays `BTCUSDT`, so the two never mix. Bybit and Binance call both `BTCUSDT` and tell them apart by the endpoint or category, so each plugin translates. Symbols allow only letters and digits today, and some are part of a URL path, where a slash has to be encoded.
  - Buying fees are usually taken in the coin, so slightly less arrives than was bought.
  - There is no shorting, so a SHORT has to be refused and the model told so.
  - Bybit attaches a stop to limit entries only, and Binance's combined orders also start from a limit order. A market entry there would be unprotected until its stop is placed.
- **USDC-settled contracts.** Balances, the ledger and the risk checks assume USDT, so this is a second settlement currency throughout, not another pair list.
- **FX perpetuals on Bybit and Binance.** The USDT-settled ones fit the perpetual model already in use, so the work is a new kind of asset, much as stocks and commodities were. They are left out because hardly anyone trades them: on 2026-12-24 the median weekday turnover of Bybit's four was between 70,000 and 160,000 USDT, against 170 million for gold. Look again when that has grown. OKX lists none, and Binance settles its EUR, GBP and JPY pairs in USDC.

### The app

- **Backup and restore.** Save the data to one file and load it again from Settings. AI keys and bot tokens are unencrypted unless a master password is set, so a backup must leave unsealed ones out or warn clearly.
- **Export of trades and decisions.** Only the Arena leaderboard can be exported as CSV today. Fills, fees and funding would help with tax records and with studying an agent's decisions elsewhere.
- **Code-signed installers.** Windows and macOS warn on first launch because the builds carry no Microsoft or Apple recognized signature. This takes paid certificates.

## Done

- OKX, Bybit and Binance trading, each as a signed plugin. Built and tested against simulated exchanges; see above for what is still unproven.
- Stock, ETF and commodity perpetuals, with each exchange's own pair list.
- Editing stops on open positions, and several trailing stops at once on paper, replay and OKX accounts.
- The exchanges' private WebSocket streams, which bring the next sync forward when an order, position or balance changes. The REST sync stays the one way the account is read.
- The desktop app: a tray launcher with installers for Windows, macOS and Linux (see [the launcher guide](../LAUNCHER.md)).
- Agents that choose their own pairs (**AUTO**), on live paper accounts. See the [design](../superpowers/specs/2026-12-24-agent-auto-pairs-design.md).
- Discord and Telegram bots, a Discord webhook and an RSS feed for notifications. The bots have only run against a simulated Discord and Telegram.

## What every exchange adapter must meet

OKX, Bybit and Binance are built to this list, but none has finished the sandbox verification in the last point:

- live trading is disabled by default and requires an unmistakable opt-in;
- API credentials with withdrawal permission are rejected;
- every order passes the same server-side risk engine immediately before submission;
- client and venue idempotency prevent duplicate submission and safely reconcile ambiguous responses;
- reconnect performs a full venue reconciliation of orders, fills, positions, and balances before trading resumes;
- kill switch, bounded retries, audit logs, sandbox verification, and independent E2E tests are complete.
