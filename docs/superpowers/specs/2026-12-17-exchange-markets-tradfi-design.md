# Each exchange's own markets, replay sources and TradFi pairs

Status: approved by the owner on 2026-12-17.

## Why

The owner asked for TradFi support (stock, ETF and commodity perpetuals settled in USDT), and
said that an agent belongs to one exchange, so its pairs and prices must be that exchange's.
Today that holds for exchange accounts only in part, and not for paper accounts or the replay:

- There is one shared pair list, filled from OKX's contracts. A pair only Bybit or Binance lists
  cannot be added, and a pair added on OKX joins the others by its name alone. `BBUSDT` is a stock
  contract on OKX and the BounceBit token on Bybit (seen in both public lists on 2026-12-17).
- Paper accounts always use OKX's prices and contract specs.
- The replay downloads OKX history only.

## Approaches

- **A, chosen by the owner:** every exchange has its own pair list, and a paper account belongs to
  an exchange. The largest change.
- **B:** own pair lists, paper stays on OKX. Smaller, but pairs only Bybit or Binance list could
  not be tried on paper.
- **C:** keep the shared list and refuse name clashes. Smallest, but prices would still not follow
  the account's exchange everywhere.

The owner also asked for the replay's data source to be selectable.

## Rules

A market is an exchange and a symbol. Nothing matches pairs across exchanges by name.

**Part 1: pair lists and paper accounts**

- Settings shows one pair list per exchange. Pairs are added from that exchange's own contracts and
  removed from that list only. At least one pair stays in each list.
- A paper account is made on an exchange, which cannot be changed afterwards. Existing ones are
  OKX's. Its quotes, candles, specs, fills and agents use that exchange only.
- An agent takes its exchange from its account, as now, and the form names it.
- Existing Bybit and Binance lists start as the pairs they offer today, so no pair disappears.
- The Bybit and Binance plugins also run while a live paper account on that exchange exists. They
  get no credentials for that.
- Binance publishes no usable leverage or margin rate without a signed read. A paper account on
  Binance opens no position on a pair until a Binance account has been connected once; the reason
  is shown, and nothing is guessed.

**Part 2: replay sources**

- The replay dialog picks an exchange, then pairs from its list. One replay may mix exchanges on
  one clock, so agents on different exchanges can be compared. The limit stays 20 pairs in all.
- A replay account belongs to an exchange too, and trades that exchange's bars only.
- The Bybit and Binance plugins learn to serve one-minute history. Both exchanges returned
  one-minute bars from 89 days back for BTC, XAU and TSLA on 2026-12-17.
- Saved bars are kept per exchange. Bars saved before this are OKX's.
- Time estimates use each exchange's own measured pace.

**Part 3: TradFi pairs**

- Stocks, ETFs and commodities can be added on all three exchanges. The pair pickers group them
  apart from crypto. The kind comes from the exchange's own field: `instCategory` 3 and 4 on OKX,
  `symbolType` on Bybit, `contractType` and `underlyingType` on Binance.
- Forex is left out, and so are companies that are not listed yet: OKX marks those contracts
  `pre_market` and Binance `PREMARKET` (OpenAI, Moonshot and Oura on 2026-12-17). Once a company
  lists and the exchange marks its contract as an ordinary stock, it can be added. Anthropic
  (Nasdaq: ANT, since 2026-11-19) is one: `ANTHROPICUSDT` on OKX, `ANTUSDT` on Bybit and Binance.
- They use the same linear perpetual math. `marketType` keeps its value; the kind is a new field.
- The model is told the kind of the asset and that its home market can be closed while the
  contract trades. Prompts for crypto pairs do not change.
- Agents may trade at any hour the exchange does; the risk checks are unchanged. MochiPrep does not
  claim to know holidays it has no source for.
- Binance refuses these orders until the owner signs its TradFi agreement. MochiPrep never signs
  it; it shows what to do on Binance. The same goes for any agreement Bybit asks for.

## Builder's calls

- Storage: an exchange column on added pairs, saved bars and their coverage, a market exchange on
  accounts, and removed pairs kept per exchange, all defaulting to OKX.
- API fields that are missing mean OKX, so old data and plugins keep working. A plugin too old to
  name a pair's kind has its pairs shown without one.
- The default ten pairs stay the starting list on every exchange that lists them.

## Delivery

One PR per part, in this order, each into `dev`. Tests run against the fake exchanges; TradFi
orders on real or Demo accounts stay untested until the owner tries them, and the docs say so.

## Not included

Forex, pre-IPO contracts, spot stock tokens, MT5-style CFDs, signing
agreements, and blocking entries by market hours.
