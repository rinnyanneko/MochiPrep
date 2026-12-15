# Languages, trading terms and open/close labels: implementation plan (PR 1)

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan
> task by task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The web UI speaks four languages, uses the owner's trading terms, and says whether an order
or fill opens or closes a position.

**Architecture:** English source text is the catalog key; `t()` reads module state that the store
sets, and `App` subscribes to it, so a change re-renders the tree without a remount (forms, focus and
scroll survive). The backend derives `effect` in the read routes; no store or domain type changes.

**Tech stack:** React 19, zustand, vitest, Playwright, axum, rusqlite. No new dependency.

**Spec:** `docs/superpowers/specs/2026-12-15-ui-language-terms-layout-design.md`

## Global constraints

- Display only: no change to API values, stored data, AI prompts or parsing, or typed phrases.
- Text the Rust tests pin (`unconfirmedExpiry` in `Paper.tsx`) keeps its exact English source.
- Numbers stay `en-US`, times ISO 8601. Leaderboard CSV headers stay English.
- English users download no catalog.
- Undeterminable `effect` is absent and reads BUY/SELL.

## Review focus

1. Break-even close: no `REALIZED_PNL` row exists (zero postings are skipped), yet it must read CLOSE.
   `MARGIN_RELEASE` also means closed. Task 1.
2. A catalog that cannot load (backend stopped): the old language stays and the owner is told. Task 2.
3. Two quick language picks: the last one wins. Task 2.
4. Damaged or hand-edited `mochi.terms` / `mochi.locale`: defaults, no crash. Task 2.
5. A value containing `{name}` (an agent called `{pnl}`): shown as typed, never expanded. Task 2.

## Tasks

### Task 1: `effect` on order and fill reads

**Files:** create `crates/mochi-server/src/routes/effect.rs`; modify `routes/{mod,accounts,orders}.rs`,
`packages/shared/src/domain.ts`; test `crates/mochi-server/tests/order_effect.rs`.

**Produces:** JSON `effect?: 'OPEN' | 'CLOSE' | 'CLOSE_AND_OPEN'` on `/accounts/:id/orders`,
`/accounts/:id/fills`, `/orders/:id`; TS `export type OrderEffect` and the optional field on both types.

- [ ] Failing tests: open, add, reduce, full close, flip, break-even close, liquidation, stop fill,
      resting order with and without an opposite position, canceled order, and exchange rows
      (entry, reduce-only, entry that realized PnL, unfilled entry).
- [ ] Implement `fill_effects(runtime, account, fills)` and `order_effects(runtime, account, orders)`,
      each `Vec<Option<OrderEffect>>`, by the rules in the spec.
- [ ] `cargo test -p mochi-server`; commit.

### Task 2: language and terms helpers

**Files:** create `apps/web/src/lib/{i18n,terms,effect}.ts`; modify `store.ts`, `main.tsx`, `App.tsx`;
test `apps/web/test/{i18n,terms,effect}.test.ts`.

**Produces:**
- `i18n.ts`: `type Locale = 'en' | 'zh-Hant' | 'zh-Hans' | 'ja'`, `LOCALES`, `detectLocale(stored, browser)`,
  `loadCatalog(locale)`, `activate(locale, catalog)`, `locale()`, `t(text, values?)`,
  `tn(one, other, n, values?)`, `tc(context, text, values?)`, `rich(text, values)`, `msg(text)`.
- `terms.ts`: `Terms`, `DEFAULT_TERMS`, `parseTerms(raw)`, `setTerms`, `directionTerm(side)`, `profitTerm()`.
  `{long}`, `{short}` and `{pnl}` are filled in by `t` without being passed.
- `effect.ts`: `sideLabel(side, effect?)`, `actionLabel(action)`.
- store: `locale`, `terms`, `setLocale(locale)`, `setTerms(terms)`.

- [ ] Failing tests for every row of the spec's label table, detection, fallback, plurals, bad stored
      values, last pick wins, failed load.
- [ ] Implement; `pnpm test`; commit.

### Task 3: convert the UI and add the catalogs

**Files:** every `apps/web/src/**/*.tsx` and the text-producing `lib/*.ts`; create
`apps/web/src/locales/{zh-Hant,zh-Hans,ja}.json`; test `apps/web/test/catalog.test.ts`.

- [ ] Failing test, which reads the source with the TypeScript parser: each language has every string,
      no unused one, the same placeholders; and no JSX text or text attribute is left unwrapped.
- [ ] Convert; translate; `pnpm test`, `pnpm typecheck`; commit.

### Task 4: settings and end-to-end

**Files:** `apps/web/src/pages/Settings.tsx`; test `e2e/language.spec.ts`.

- [ ] Display card: language, direction term, profit term, custom fields, preview of an opening and a
      closing order.
- [ ] Playwright: switch language and terms, reload, still set; a closing fill reads as a close.
- [ ] `pnpm build`, `pnpm test:e2e`, look at the app in four languages at desktop and phone width.
- [ ] CodeRabbit, fix valid findings, push, PR to `dev`.
