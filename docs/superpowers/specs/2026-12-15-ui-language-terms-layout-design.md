# Web UI: languages, trading terms and page layout

Status: approved by the owner on 2026-12-15.

## Why

The owner asked for a better UI/UX, several languages, and trading terms the user can change. They
prefer LONG/SHORT to BUY/SELL and PnL to P&L. Today the UI is English only, mixes "PnL" and "P&L",
shows Long/Short on buttons and BUY/SELL on orders and fills, and its pages overlap.

## Decided by the owner (2026-12-15)

- Languages: English, 繁體中文, 简体中文, 日本語.
- Terms: presets plus free text. LONG/SHORT and PnL are the defaults for everyone.
- Orders and fills say whether they open or close a position. Where that is not known: BUY/SELL.
- UI: keep positions visible on the trading page, categorise Settings, fix the phone layout, make
  tables readable, a collapsible sidebar, and five pages instead of seven.
- Two pull requests to `dev`: language, terms and open/close first; layout second.

## Non-goals

- Text made by the backend (errors, notifications, ledger memos, risk check text), model output and
  the launcher's own pages stay English.
- No change to existing API values, stored data, AI prompts or parsing, or the typed arming and
  plugin approval phrases. A phrase to type is shown as it must be typed, in every language.
- The leaderboard CSV keeps its English headers, so spreadsheets and scripts do not break.

## Anti-goals

- An exit that reads as opening the opposite position.
- A warning about real money that is softer or missing in one language.
- A heavier first load: an English user must not download the other catalogs.

## Approaches considered for translation

1. **English text as the key, small helper in the repo (picked).** `t('Stop all agents?')`. A missing
   translation falls back to English by itself, the code stays readable, no dependency.
2. i18next with named keys. Mature, but adds weight and turns every string into an indirection the
   app does not need for four languages.
3. Browser translation. No work, but it translates pairs, sides and numbers unpredictably, which is
   not acceptable for orders.

## PR 1: language, terms, open/close

**Language.** `apps/web/src/lib/i18n.ts` holds `t(text, values?)`, with plural forms from
`Intl.PluralRules`. Catalogs are one file per language under `apps/web/src/locales/`, loaded on
demand. The same English text with two meanings ("Close" a dialog or a position) takes a context.
The choice is kept in `localStorage` as `mochi.locale`; the first visit follows the browser (zh-TW,
zh-HK and zh-Hant give Traditional, other zh Simplified). `<html lang>` follows it. Numbers keep the
en-US format and times ISO 8601.

**Terms.** Settings > Display gains a direction term and a profit term, kept as `mochi.terms`.
Direction: LONG/SHORT, BUY/SELL, the local words for either (做多/做空, 買入/賣出, ロング/ショート, 買い/売り; none in English), or custom. Profit: PnL, P&L, 損益 (written for the language),
or custom. Custom text is trimmed, 1 to 12 characters, and the two directions must differ; invalid
stored values fall back to the defaults. A preview shows an opening and a closing order.

**Open/close.** `Order` and `Fill` responses gain an optional, read-only `effect`: `OPEN`, `CLOSE` or
`CLOSE_AND_OPEN`. It is derived when read; nothing new is stored and there is no migration.

| Record | Rule |
|---|---|
| Paper fill | From its own ledger rows: realized PnL or a margin release means it closed (a break-even close realizes nothing), a margin lock means it opened, both means both. Exact, and works for old fills. |
| Exchange fill | Reduce-only or protection order: `CLOSE`. Otherwise `OPEN`, since the engine refuses an entry while a position is held, unless it realized PnL: then absent. |
| Filled order | The combination of its fills. |
| Order not filled | Reduce-only or protection: `CLOSE`. An exchange entry: `OPEN`. A resting paper order: `OPEN` while no opposite position is held, else absent. |

| Effect and side | LONG/SHORT | 做多/做空 in 繁中 | BUY/SELL |
|---|---|---|---|
| OPEN, BUY | OPEN LONG | 開多 | BUY · open |
| CLOSE, SELL | CLOSE LONG | 平多 | SELL · close |
| CLOSE_AND_OPEN, SELL | CLOSE LONG → OPEN SHORT | 平多 → 開空 | SELL · close + open |
| absent, SELL | SELL | 賣出 | SELL |

Chart markers, hover details and limit lines use the same function. Colours still follow the order
side, as now.

## PR 2: layout

| Page | Contents |
|---|---|
| Dashboard | As now. |
| Trading | One chart with an indicators switch, the ticket, and tabs: positions, pending orders, news. |
| AI | Tabs: agents, decisions, arena. |
| History | Tabs: closed positions, orders, fills, ledger. |
| Settings | Categories: general, AI, exchanges, notifications, security. |

- Old addresses (`#paper`, `#markets`, `#agents`, `#arena`) open the new place.
- The chart's height follows the window, so at 1440x900 the first position row and its close button
  are visible without scrolling.
- The sidebar collapses to icons with tooltips and remembers it. Stop all stays reachable.
- Phone: five entries fit the bottom bar, the top bar takes at most two rows, and Trading has a
  button that opens the ticket.
- Tables show a short time, with the full ISO time on hover, and statuses in words.

## Testing

- Unit: language choice and fallback, plurals, term validation and persistence, every row of the two
  tables above, old address mapping.
- A catalog test reads the source and fails when a language lacks a string, has an unused one, or
  changes a placeholder.
- Rust: `effect` for open, reduce, full close, flip, break-even close, liquidation, and exchange rows.
- Playwright: switch language and terms, reload, and see them kept; an exit reads as a close.
- Looked at in the running app in all four languages, at desktop and phone width.

## Left to the builder

Component structure, wording of each translation, spacing, and where the collapse button sits. The
Japanese wording should be read once by a native speaker; the PR will say so.
