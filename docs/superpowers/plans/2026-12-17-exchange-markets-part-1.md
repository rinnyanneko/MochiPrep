# Exchange markets, part 1: pair lists and paper accounts

**Goal:** every exchange has its own pair list, and a paper account trades one exchange's market.

**Spec:** docs/superpowers/specs/2026-12-17-exchange-markets-tradfi-design.md

**Constraints:** missing exchange means OKX everywhere (rows, API, web). Money stays `Dec`. Nothing
is guessed: no listing or no brackets means no entry, and exits stay possible.

## Tasks

1. **Account's market.** Migration 023 adds `accounts.market_exchange` (NULL = OKX, or the venue's
   exchange). `PaperAccount.market_exchange: Option<ExchangeId>`, `PaperAccount::market()`.
   Tests: round trip; an account without one serializes as before.
2. **Paper engine per market.** `QuoteLookup` gets the account; specs come from the account's
   market; `on_market_quote(&ExchangeId, &Quote)` touches only that market's accounts; the store's
   `*_for_market` reads take the market. Test: a Bybit quote never fills, funds or liquidates an
   OKX paper account on the same symbol, and the reverse.
3. **Pair lists.** Setting `instruments.exchangePairs` `{exchange: [symbol]}`. Saved once at the
   first start from what each used exchange offers today; an exchange with no entry has the default
   ten. Add, remove, offer, refuse and restore-when-held are per exchange. Tests: adding on OKX
   leaves Bybit alone; adding a Bybit-only pair; removal is refused only by that exchange's use.
4. **Feeds without an account.** Listing contracts for Settings, and a live paper account, use the
   exchange's plugin without credentials. An idle stop never hits a plugin a paper account needs.
   A failed start is tried again every 30 s.
5. **Binance brackets** read at a connect are saved, for paper accounts and the pair list only.
   A live account still trades only on brackets read in its own environment this session.
6. **API.** `?exchange=` on `/instruments` (GET, POST), `/instruments/available` and
   `/instruments/{symbol}` (DELETE); `exchange` on `POST /accounts`, refused for a replay account
   until part 2.
7. **Web.** Pairs card per exchange, exchange picker for a new paper account, the account's
   exchange shown, agent form naming it. Four languages.
8. Workspace tests, clippy, fmt, vitest, e2e, screenshots, CodeRabbit, PR to `dev`.

## Review focus

- The same symbol on two exchanges in two paper accounts at once.
- A restart with an open Bybit paper position: quotes, exit and liquidation resume unaided.
- A pair removed on one exchange while an agent on another uses it.
- The plugin is removed or offline while a paper account on it exists.
- Existing databases: no pair, account or agent disappears.
