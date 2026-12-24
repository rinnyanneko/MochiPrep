# Agent auto pairs, phase 3 (the app and the documents) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The owner can turn AUTO on in the agent form, and see on the card and in the Decisions list what each scan did.

**Architecture:** The core already scans, records and serves scans. The web app gains the form's AUTO part, a scan's list entry and detail, and the marks in Settings and the Arena. The core gains one thing: the pair lists say why an exchange cannot do AUTO, so the form knows before it creates an account. What can be decided without a screen is a pure function in `apps/web/src/lib`, tested with vitest; clicks are tested with Playwright against stubbed answers, since the e2e server is offline and cannot scan.

**Tech Stack:** React, TypeScript, vitest, Playwright; Rust for Task 1.

**Spec:** `docs/superpowers/specs/2026-12-24-agent-auto-pairs-design.md`, sections "Settings" and "Order of work". Phases 1 and 2 are merged.

## Global Constraints

- The card shows only `AUTO` where the pairs are, never the pairs; they are its tooltip. AUTO gets no badge, and the form has no note about AUTO and "Trade automatically" (both the owner's calls).
- Manual pairs and AUTO are never mixed. Off by default; existing agents do not change.
- Defaults: at most 5 pairs, look again every 4 hours, nothing excluded. Choices: 1 to 10 pairs; 1, 4, 12 or 24 hours.
- The replay data dialog does not get the button. Templates do not store AUTO.
- Every new text goes through `t`, `tn` or `msg`, and is in `ja.json`, `zh-Hans.json` and `zh-Hant.json`. Text from the core stays English. `AUTO` reads the same in every language.
- A model's reason is shown as plain text, never as markup.
- Nothing says or suggests that chosen pairs do better.
- `crates/golden` is not regenerated. Rust builds run with `-j 4`.
- PR to `dev`. CodeRabbit locally before the push; the publishing GitHub login must be `rinnyanneko`.

## Calls made here, where the design says nothing

- **Where the reason for a disabled AUTO shows:** as the button's tooltip. It is also written under the picker when the owner can fix it (a plugin that is missing or too old), or when moving the agent turned AUTO off.
- **An AUTO agent stays editable while its exchange cannot scan** (offline, plugin removed). Today the core refuses every edit of it then, even of its name. Only turning AUTO on, or moving the agent, needs a working exchange.
- **Pressing AUTO off and on again** in one form keeps the three settings.
- **Never choose** takes `doge` or `DOGEUSDT`, suggests the exchange's pairs, and refuses one the exchange does not list, so a typo is not silently useless.
- **One line in the form says what a look costs:** "Each look is one more AI call. If nothing suits, the agent opens nothing."
- **Old scans do not outlive the decisions beside them.** The list holds the newest 60 decisions; a scan older than the oldest of those is left out, or the list would look as if the agent had decided nothing for days. The newest scan always stays (added after the final review): five pairs every 15 minutes fill 60 decisions in three hours.
- **History > Decisions keeps only decisions.** Scans are in the agent's own list on the AI page.
- **Scan now** is in every scan's detail while the agent is on AUTO. An agent that never scanned has no entry yet, so its first scan comes from **Start** or **Run one cycle**.
- **The Arena's row** says `AUTO` with the pairs in its tooltip, like the card. The CSV export keeps the pairs.

## Review Focus

- The pair lists have not loaded, or failed to: AUTO on must not create an account that the agent is then refused for. (Task 2)
- An AUTO agent is opened and saved for its name only: AUTO, its limits and its pairs stay. (Task 2)
- AUTO is turned off for an agent that has no pairs: Save waits for a pair, and no empty pair button shows. (Task 2)
- The agent on screen changes while its scans load: another agent's scans never show under it. (Task 4)
- A reason or an error from outside holds markup or 200 characters without a space: it stays text and does not widen the page. (Task 4)

## Files

| File | Holds |
| --- | --- |
| `crates/mochi-server/src/runtime/ai_api.rs`, `exchange_pairs.rs` | why an exchange cannot do AUTO, in the pair lists |
| `packages/shared/src/domain.ts` | `AutoPairsSettings`, `AutoPairs`, `PairScan`, `PairChange` |
| `apps/web/src/lib/auto-pairs.ts` (new) | the settings' defaults and choices, why AUTO cannot be used, the merged list |
| `apps/web/src/components/AgentPairs.tsx` (new) | the form's pair part: the AUTO button, its settings, or the picker |
| `apps/web/src/components/PairScans.tsx` (new) | a scan's row and detail |
| `apps/web/src/components/PairPicker.tsx`, `trading.tsx`, `PairsCard.tsx` | a slot before the pairs; `DecisionRow` and `Row` exported; the mark in Settings |
| `apps/web/src/pages/Agents.tsx`, `Arena.tsx` | the form, the card, the list; the leaderboard row |
| `apps/web/test/auto-pairs.test.tsx`, `e2e/auto-pairs.spec.ts` (new) | tests; the e2e file sorts after `agents.spec.ts`, as it must |

---

### Task 1: The core says where AUTO works

**Files:**
- Modify: `crates/mochi-server/src/runtime/ai_api.rs`, `exchange_pairs.rs`
- Test: `crates/mochi-server/tests/pair_scan.rs`

**Interfaces:**
- Produces: `GET /api/instruments/lists` rows may carry `"noAutoPairs"`: `"OFFLINE"`, `"PLUGIN"` (missing or cannot start) or `"OLD_PLUGIN"`. Absent when AUTO works there.
- In the runtime: `enum NoAutoPairs { Offline, Plugin(String), OldPlugin }` and `fn no_auto_pairs(&self, exchange: &ExchangeId) -> Option<NoAutoPairs>`. `auto_pairs_refusal` keeps its texts and calls it after its two account checks.

- [ ] **Step 1: Write the failing tests**

In `auto_is_refused_where_it_cannot_work`, beside each refusal, read the lists: offline gives `lists[0]["noAutoPairs"] == "OFFLINE"`, no OKX plugin `"PLUGIN"`, the old OKX and Bybit manifests `"OLD_PLUGIN"` on both rows, and the last world has no such key on Bybit's row.

`an_auto_agent_can_be_edited_while_its_exchange_cannot_scan`: with the AUTO agent stored in the offline world, a PUT with another name answers 200, and `symbols` and `autoPairs.maxPairs` are as they were. The same PUT on another live paper account is refused with the offline text, and so is turning AUTO on for a manual agent.

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test -j 4 -p mochi-server --test pair_scan -- auto_`
Expected: FAIL, `noAutoPairs` is null; the edit answers 400

- [ ] **Step 3: Implement.** `assert_auto_pairs` takes the agent being edited (`Option<&rows::Agent>`) and passes when it is on AUTO and stays on its account.

- [ ] **Step 4: Run them to see them pass**, then the crate: `cargo test -j 4 -p mochi-server`. Expected: PASS

- [ ] **Step 5: Commit** ("Say where an agent can choose its own pairs")

---

### Task 2: AUTO in the form

**Files:**
- Create: `apps/web/src/lib/auto-pairs.ts`, `apps/web/src/components/AgentPairs.tsx`, `e2e/auto-pairs.spec.ts`
- Modify: `packages/shared/src/domain.ts`, `apps/web/src/store.ts` (`PairList`), `PairPicker.tsx`, `PairsCard.tsx` (its `normalize` moves out), `pages/Agents.tsx`, the three locale files, `test/catalog.test.ts` (`AUTO` joins the names that read the same everywhere)
- Test: `apps/web/test/auto-pairs.test.tsx`, `e2e/auto-pairs.spec.ts`

**Interfaces:**
- Consumes: `noAutoPairs` from Task 1.
- Produces, in `packages/shared`:
  - `AutoPairsSettings { maxPairs: number; scanHours: 1 | 4 | 12 | 24; exclude: SymbolId[] }`
  - `AutoPairs extends AutoPairsSettings { nextScanAt: number | null; failures: number; leaving: SymbolId[]; problem: string | null }`, and `Agent.autoPairs?: AutoPairs`
- In `store.ts`: `PairList` gains `agentAdded?: SymbolId[]` and `noAutoPairs?: 'OFFLINE' | 'PLUGIN' | 'OLD_PLUGIN'`.
- In `lib/auto-pairs.ts`: `AUTO = 'AUTO'`, `NEW_AUTO: AutoPairsSettings`, `SCAN_HOURS`, `pairSymbol(text: string): SymbolId` (from `PairsCard`), `autoSettings(agent: Agent | null): AutoPairsSettings` (only the three settings), and

```ts
/** Why an agent on this account cannot choose its own pairs, and whether the owner can fix that
 *  in Settings. Null when it can, or when the lists have not loaded: the core checks on save. */
export function noAuto(account: MarketAccount, source: DataSource, lists: PairList[] | null): { text: string; fixable: boolean } | null
```

- `PairPicker` gains `first?: ReactNode`, shown before the pairs, or on a row of its own above them when the kinds have rows. `PairButton` is exported from it, so AUTO looks like a pair.

- [ ] **Step 1: Write the failing unit tests**

`noAuto`: a Demo and a real account; the replay; each `noAutoPairs` value; an exchange missing from loaded lists counts as `PLUGIN`; null for a live paper account on a list without the key, and for `lists === null`. `fixable` is true only for `PLUGIN` and `OLD_PLUGIN`. `autoSettings`: null and a manual agent give `NEW_AUTO`; an AUTO agent gives its three settings and no other key. `pairSymbol`: `doge`, `DOGEUSDT` and `DOGE-USDT-SWAP` all give `DOGEUSDT`.

Static renders of `AgentForm`: a manual agent on a live paper account shows an unpressed, enabled `AUTO` before `BTC`; an AUTO agent shows `Pairs (chosen by the agent)`, its settings, and no pair button; on Demo and on the replay the button is disabled with the reason as its title.

- [ ] **Step 2: Run them to see them fail**

Run: `pnpm test -- auto-pairs`
Expected: FAIL, no such module

- [ ] **Step 3: Implement**

Form state: `auto: boolean` and `autoPairs: AutoPairsSettings`; `symbols` stays, for when AUTO is turned off. The body carries `symbols: []` and `autoPairs` with AUTO on, and today's body without `autoPairs` when off.

The button is disabled when `noAuto` gives a reason, except for an AUTO agent still on its own account. When a reason appears while AUTO is on (the account was changed), an effect turns AUTO off and the form says `AUTO is off: {reason}` until AUTO is pressed again. Save needs a picked pair with AUTO off; with AUTO on it needs the loaded lists and no reason, except for that same agent on its own account. `dropped-pairs`, `Add more pairs in Settings.` and the "One AI call decides every picked pair" line do not show with AUTO on.

**Never choose** is a small `<form>` (Enter adds) with the exchange's pairs as suggestions (`/instruments/available`, which leaves out the owner's own, plus the exchange's pair list), each excluded pair a badge with a remove button.

- [ ] **Step 4: Write the e2e tests**

`AUTO is offered only where it can work` (nothing stubbed: the server is offline): on the replay and on Live the button is disabled and its title says why; the replay data dialog has no AUTO button.

`an agent on AUTO is saved with its settings`: with `**/api/instruments/lists` stubbed without `noAutoPairs`, and the POSTs to accounts and agents stubbed and recorded: press AUTO, at most 3, every 12 hours, never choose `doge`, press AUTO off (the pairs are back) and on (3, 12 and DOGE are still set), create. The body has `symbols: []` and `autoPairs: {maxPairs: 3, scanHours: 12, exclude: ['DOGEUSDT']}`.

`an account that cannot do AUTO turns it off and says so`: an AUTO agent and two accounts stubbed; saving only a new name sends `autoPairs` unchanged; choosing the Demo account shows `AUTO is off:` and the reason, and Save waits for a pair.

- [ ] **Step 5: Run everything**

Run: `pnpm test && pnpm typecheck`, then `pnpm test:e2e`
Expected: PASS; `catalog.test.ts` finds every text in all three files

- [ ] **Step 6: Commit** ("Offer AUTO in the agent form")

---

### Task 3: AUTO on the card, in the Arena and in Settings

**Files:**
- Modify: `pages/Agents.tsx` (`AgentCard`, exported for its test), `pages/Arena.tsx`, `components/PairsCard.tsx`, `lib/auto-pairs.ts`, the locale files
- Test: `apps/web/test/auto-pairs.test.tsx`

**Interfaces:**
- Produces: `pairsLabel(agent: Pick<Agent, 'autoPairs' | 'symbols'>): { text: string; title: string }`: `AUTO` and the pairs, or `No pairs now`; for a manual agent the pairs twice.

- [ ] **Step 1: Write the failing tests**

The card of an AUTO agent with two pairs contains `AUTO · 15m`, has the pairs only in a `title`, and has no other badge than before. With `problem` set it says `Could not choose pairs: {problem}`; with `statusDetail` set as well (a critical error sets both) only that shows. A manual agent's card is as it was. The Arena's row of an AUTO agent, looked up in the store by `agentId`, reads the same. A pair in `agentAdded` has `AUTO` in its badge in Settings, with the title `Added by an agent. It leaves the list once nothing uses it, unless you add it yourself.`; the others have not.

- [ ] **Step 2: Run them to see them fail**, implement, run them to see them pass

Run: `pnpm test -- auto-pairs`
Expected: FAIL (the card shows the pairs), then PASS

- [ ] **Step 3: Commit** ("Show which agents choose their own pairs")

---

### Task 4: A scan among the decisions

**Files:**
- Create: `apps/web/src/components/PairScans.tsx`
- Modify: `packages/shared/src/domain.ts`, `lib/auto-pairs.ts`, `components/trading.tsx`, `pages/Agents.tsx`, the locale files
- Test: `apps/web/test/auto-pairs.test.tsx`, `e2e/auto-pairs.spec.ts`

**Interfaces:**
- Produces, in `packages/shared`:
  - `PairChange { symbol: SymbolId; change: 'ADDED' | 'KEPT' | 'LEAVING' | 'DROPPED' | 'SKIPPED'; reason: string }`
  - `PairScan { id; agentId; ts; trigger: 'SCHEDULE' | 'RUN_ONCE' | 'SCAN_NOW'; outcome: 'PICKED' | 'NO_PAIRS' | 'NO_SLOTS' | 'FAILED' | 'STOPPED'; detail: string | null; market; passed; looked; maxPairs: number | null; changes: PairChange[]; nextScanAt: number | null; providerKind; model; rawResponse; latencyMs; inputTokens; outputTokens; estimatedCost }`, typed as the same fields of `DecisionRecord`
- In `lib/auto-pairs.ts`: `type AgentEntry = { decision: DecisionRecord } | { scan: PairScan }` and `agentEntries(decisions: DecisionRecord[], scans: PairScan[], limit: number): AgentEntry[]`, newest first. A scan and the cycle after it can share a millisecond: the decision is the newer. With `limit` decisions, scans older than the oldest are left out.
- `ScanRow({ scan, agentName, selected, onSelect })`, `ScanDetail({ scan, agent, onScanned })`. `DecisionList`'s row becomes `DecisionRow`, so both kinds share one `<ul>`.

- [ ] **Step 1: Write the failing tests**

`agentEntries`: the order, the tie, and the cut at the limit but not below it. `ScanDetail`, static:

| Outcome | Badge | Must contain |
| --- | --- | --- |
| `PICKED` | Pairs chosen | `288 pairs → 24 looked at → 2 picked`; one line per change with `+`, `=`, `→`, `-` or `×`, its pair and its reason |
| `NO_PAIRS` | No suitable pairs | the counts, `0 picked` |
| `NO_SLOTS` | No free slot | no counts, since the market was not read |
| `FAILED` | Scan failed | `detail` |
| `STOPPED` | Scan stopped | cost and tokens, if the model was asked |

Each mark has a spoken name (Added, Kept, Leaving, Dropped, Not used). `picked` counts `ADDED` and `KEPT`. A reason `<b>x</b>` renders escaped. **Scan now** shows only while the agent is on AUTO.

- [ ] **Step 2: Run them to see them fail**

Run: `pnpm test -- auto-pairs`
Expected: FAIL, no such export

- [ ] **Step 3: Implement**

The page reads `/agents/{id}/scans` on the topic `decisions`, and keeps the agent's id with the answer, as `useExchangeInstruments` does. The detail also has the time, what ran it, the model, the next look, latency, tokens, cost and the raw reply, and one line under the changes: `The reasons are the model's own and unverified. DYOR.` **Scan now** posts to `/agents/{id}/scan`, is disabled while it waits, and selects the scan it answers with; a refusal is a toast, as for every action.

- [ ] **Step 4: Write the e2e test**, `a scan is an entry among the decisions`: an AUTO agent, one decision and two scans stubbed. The list shows the three in time order; choosing the scan shows its counts and changes; **Scan now** posts once and the new entry is selected.

- [ ] **Step 5: Run everything** as in Task 2, then **commit** ("Show each scan among the agent's decisions")

---

### Task 5: The documents, and one real run

**Files:**
- Modify: `README.md`, `docs/PLUGIN_PROTOCOL.md`, `docs/dev/ROADMAP.md`, `AGENTS.md`, the design's status

- [ ] **Step 1: Write them**
  - README, "Agents": what AUTO does, its three settings, how a scan filters and what it costs, what happens to a pair that is dropped while held, that nothing suitable means no trade, and where it works: live paper accounts only, not on Demo or real accounts or in the replay, and on Binance only among pairs whose leverage limits a connected account has read. "Pairs": a pair an agent adds, and when it leaves. No claim about results.
  - PLUGIN_PROTOCOL: name AUTO as what asks for `market_summary`.
  - ROADMAP: a line under Done; under Ideas, "AUTO on Demo and real accounts", waiting for the order-book-aware limits and for Arena results over every pair an agent has traded.
  - AGENTS.md: one note on `symbols` being empty for an AUTO agent and on where the scan lives.

- [ ] **Step 2: Run it for real.** The release build on its own port and database, with the three exchanges' public data and the fake model: create an AUTO agent on OKX and on Bybit in the browser, run one cycle, and check the card, the scan's entry, **Scan now**, Settings and the Arena, in light and dark, at 375 px and at desktop width, and once in Traditional Chinese. Expected: no console error, nothing wider than the page.

- [ ] **Step 3: Run every check**

Run: `cargo fmt --check`, `cargo clippy --workspace --all-targets`, `cargo test -j 4 -p mochi-server`, `pnpm test`, `pnpm typecheck`, `node --test "scripts/*.test.mjs"`, `pnpm test:e2e`
Expected: PASS

- [ ] **Step 4: Commit** ("Describe agents that choose their own pairs")
