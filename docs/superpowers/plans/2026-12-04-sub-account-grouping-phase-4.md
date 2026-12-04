# Sub-account Grouping (Phase 4) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Group exchange accounts by exchange, then main account, then sub-account. The main account comes from the `master_uid` the plugin reports, or from a group name the owner types when the plugin cannot report one.

**Architecture:**
- Every adapter already reports `VenueAccountConfig::master_uid` (OKX `mainUid`, Bybit `parentUid`, Binance none). The connect flow drops it today.
- This phase stores it, and an owner-set `group_label`, on the account row (migration 020).
- It serves both on `PaperAccount`, adds one route to set the label, and groups accounts in the web UI.
- Nothing about arming, risk or trading changes: each sub-account stays its own account.

**Tech Stack:** Rust (mochi-store, mochi-domain, mochi-server, axum), SQLite migrations, React + TypeScript (apps/web, packages/shared), vitest.

**Spec:** `docs/superpowers/specs/2026-11-27-modular-exchanges-design.md`, §6 (子帳戶) and §8 第 4 階段.

## Global Constraints

- Every sub-account connects with its own key and is its own account. Arming, risk limits and the daily loss are per sub-account and never combined (spec §6).
- Out of scope: main-account keys, transfers, creating sub-accounts (spec §6).
- OKX behaviour, error texts and `crates/golden` fixtures stay unchanged. Do not regenerate golden files. A `PaperAccount` without a master uid or label serializes exactly as before.
- The migration is `020_account_groups.sql`; dev's last is `019_exchange_plugins.sql`.
- Plugin output is untrusted. A `master_uid` is only displayed and grouped on, never used to authorize anything.
- PRs go to `dev`. Run CodeRabbit (`coderabbit review --agent --base origin/dev`) before pushing. Commits end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.

## Decisions (mine; the owner can overrule)

- **Normalising `master_uid`.** OKX's `mainUid` equals `uid` on a main account. The server stores `master_uid` only for a sub-account: a value that is non-empty, differs from the account's own uid, and is 1–64 ASCII letters, digits, `-` or `_`. Anything else is stored as NULL.
- **Group key.**
  - Accounts with a `group_label` group by `(venue, label)`. The owner's choice wins over the master uid.
  - Otherwise they group by `(venue, master_uid ?? exchange_uid)`, so a main account and the subs that report it share a group.
  - Venue, meaning exchange plus environment, is part of every key, so Demo and real-money accounts never share a group.
  - Paper accounts form one group.
- **Label validation.**
  - The label is trimmed. Empty or `null` clears it.
  - It must be at most 40 characters (counted as chars) with no control characters.
  - Refusal texts: `A group name is at most 40 characters.` and `A group name cannot contain control characters.`
  - A paper account is refused with `Only exchange accounts have a group.`
- **Saving.** The master uid is rewritten on every successful connect or reconnect, in the same `save_account_profile` write that stores the limits, because a key can be re-issued under another main account.

## Review Focus

1. A plugin reporting `master_uid == uid`, `""`, `"0"` or junk (spaces, 500 chars, HTML) must not make an account look like a sub-account. → Task 2's `sub_account_master` tests.
2. Golden byte-compat: an account with neither field set serializes without `masterUid` and `groupLabel` keys. → Task 1's serialization test, plus the existing `golden_api` and `paper_store` tests passing unchanged.
3. Demo and Live accounts under the same OKX uid (OKX Demo reuses the uid) must land in different groups. → Task 3's `groupAccounts` test.
4. A label made only of spaces clears the label instead of creating an empty-named group. → Task 2's `group_label_input` tests.
5. Selects with a single group (the paper-only list, or one exchange account) render flat as today, so existing web tests and e2e selectors keep working. → Task 3's test.

---

### Task 1: Store the master uid and group label

**Files:**
- Create: `crates/mochi-store/migrations/020_account_groups.sql`
- Modify: `crates/mochi-domain/src/accounting.rs` (`PaperAccount`, ~line 552)
- Modify: `crates/mochi-store/src/paper.rs` (`to_account` ~198-215, `insert_account` ~377, `save_account_profile` ~35)
- Modify: every `PaperAccount { .. }` literal the compiler then flags. Add `master_uid: None, group_label: None`.
- Test: `crates/mochi-store/tests/paper_store.rs`, and a serde test beside `PaperAccount`.

**Interfaces:**
- Produces:
  - `PaperAccount.master_uid: Option<String>` and `PaperAccount.group_label: Option<String>`, both `#[serde(default, skip_serializing_if = "Option::is_none")]` (JSON `masterUid`, `groupLabel`).
  - `Store::save_account_profile` also writes `master_uid`.
  - `Store::set_account_group_label(&self, id: &str, label: Option<&str>) -> Result<bool, StoreFailure>`, where `true` means a row was updated.

- [ ] **Step 1: Write the failing tests.**
  - `account_groups_round_trip`: insert an account with `master_uid: Some("900")` and `group_label: None`. `list_accounts` returns `Some("900")`. Then `set_account_group_label(id, Some("Desk A"))` returns `true` and reads back `Some("Desk A")`. Then `set_account_group_label(id, None)` reads back `None`. `set_account_group_label("nope", None)` returns `false`.
  - `save_account_profile_writes_master_uid`: change `master_uid` and save; it reads back changed.
  - `paper_account_without_group_serializes_as_before`: `serde_json::to_value` of an account with both `None` has no `masterUid` or `groupLabel` key. With `Some`, the keys appear.
- [ ] **Step 2: Run.** `cargo test -p mochi-store -p mochi-domain` fails to compile on the missing fields.
- [ ] **Step 3: Implement.**
  - The migration has two `ALTER TABLE accounts ADD COLUMN` lines: `master_uid TEXT` and `group_label TEXT`. Add a leading comment saying why: grouping only, never authorization.
  - Read both columns in `to_account`, write both in `insert_account`, and add `master_uid=?` to `save_account_profile`.
- [ ] **Step 4: Run** `cargo test -p mochi-store -p mochi-domain -p mochi-server --test golden_api`. All pass, golden unchanged.
- [ ] **Step 5: Commit.** Message: `Store each exchange account's main-account uid and group name`.

### Task 2: Record the master uid on connect; route to set the group name

**Files:**
- Modify: `crates/mochi-server/src/runtime/exchange.rs`
  - after `let uid = config.uid.unwrap_or_default();` (~540)
  - `okx_account` (~662)
  - the registration path that calls `save_account_profile`
- Modify: `crates/mochi-server/src/routes/accounts.rs`. Add the route and its handler.
- Modify: wherever `create` and `remove` in that file announce an accounts change. Announce this one the same way, so the web store refreshes.
- Test: unit tests in `exchange.rs` and `routes/accounts.rs` (or the module the validators live in); `crates/mochi-server/tests/bybit.rs` for the end-to-end path.

**Interfaces:**
- Consumes: Task 1's fields and `set_account_group_label`.
- Produces:
  - `fn sub_account_master(config: &VenueAccountConfig) -> Option<String>`: the normalisation in Decisions.
  - `fn group_label_input(raw: Option<&str>) -> Result<Option<String>, String>`: the label validation in Decisions.
  - `PUT /api/accounts/{id}/group`, body `{"groupLabel": string | null}`, returns the updated `PaperAccount`.
    - An unknown id gives the same 404 the other `/api/accounts/{id}` routes give.
    - A paper account gives 400 `Only exchange accounts have a group.`

- [ ] **Step 1: Write the failing unit tests.**
  - `sub_account_master` returns `Some("900")` for `uid 1, master 900`. It returns `None` for each of these masters with `uid 1`: `Some("1")`, `Some("")`, `None`, `Some("a b")`, `Some("<b>")`, and a 65-char string. A 64-char alphanumeric master is kept.
  - `group_label_input`:
    - `None` gives `Ok(None)`; `Some("   ")` gives `Ok(None)`.
    - `Some("  Desk A ")` gives `Ok(Some("Desk A"))`.
    - 41 chars gives `Err("A group name is at most 40 characters.")`; 40 multi-byte chars give `Ok`.
    - `Some("a\nb")` gives the control-character error.
- [ ] **Step 2: Write the failing integration test** in `tests/bybit.rs`: `sub_account_connect_records_its_main_account`.
  - Connect a fake Bybit whose `parent_uid` is set to a non-`"0"` value. `GET /api/accounts` shows that value as the account's `masterUid`.
  - Then `PUT /api/accounts/{id}/group` with `{"groupLabel":"Desk A"}` returns `groupLabel: "Desk A"`.
  - `{"groupLabel":null}` removes the key.
  - A paper account gets 400 with the paper text.
  - Use the support harness the other tests in that file use.
- [ ] **Step 3: Run** `cargo test -p mochi-server --features test-seams sub_account` and then `cargo test -p mochi-server --features test-seams group_label` (cargo takes one filter per command; use the features the file's other tests need). The tests fail.
- [ ] **Step 4: Implement.**
  - Thread `sub_account_master(&config)` into `okx_account`. Set it on a new row; on an existing row, set the field so the registration-time `save_account_profile` writes it.
  - Keep `okx_account`'s name: OKX code paths are not renamed in this phase.
  - The handler parses `{ groupLabel: string | null }` the way sibling routes parse their bodies (`validate::parse_input` with a new `Schema` variant), refusing unknown keys. It validates, writes through the store on the runtime, announces the change, and returns the account.
- [ ] **Step 5: Run** `cargo test -p mochi-server` (all features the CI uses) and `cargo clippy --workspace --all-targets -- -D warnings`. They pass.
- [ ] **Step 6: Commit.** Message: `Record a sub-account's main account on connect and let the owner name its group`.

### Task 3: Group accounts in the web UI; document it

**Files:**
- Modify: `packages/shared/src/domain.ts`. Add `PaperAccount.masterUid?: string` and `groupLabel?: string`, with doc comments.
- Create: `apps/web/src/lib/accountGroups.ts`
- Modify: `apps/web/src/components/trading.tsx` (`AccountPicker`)
- Modify: `apps/web/src/pages/Agents.tsx` (account select, ~line 159)
- Modify: `apps/web/src/components/ExchangeCard.tsx` (`ExchangeCard` and `StatusRow`)
- Modify: `docs/EXCHANGES.md`. Add a short "Sub-accounts" section:
  - Each sub-account connects with its own key, and the plugin reports the main account where it can: OKX and Bybit do, Binance does not.
  - A group name can be set by hand.
  - Arming and limits stay per account.
  - MochiPrep never uses a main-account key and never transfers.
- Test: `apps/web/test/account-groups.test.ts`; extend `apps/web/test/exchanges-card.test.tsx`.

**Interfaces:**
- Consumes: Task 2's route and JSON fields.
- Produces:
  - `export interface AccountGroup { key: string; title: string; accounts: PaperAccount[] }`
  - `export function groupAccounts(accounts: PaperAccount[]): AccountGroup[]`: groups in first-appearance order. Within a group, the main account (whose `exchangeUid` is the group's uid) comes first, the rest keep their input order.
  - Titles:
    - paper: `Paper`
    - label: `${venueTitle} · ${groupLabel}`
    - uid: `${venueTitle} · Main account ${uid}`
    - empty uid: `${venueTitle}`
  - `venueTitle` is `exchangeName(id)` for live and `demoLabel(venue)` for demo.

- [ ] **Step 1: Write the failing tests** in `account-groups.test.ts`.
  - Main OKX live `uid 1` and sub `uid 2, masterUid 1` give one group, titled `OKX · Main account 1`, main first even when the sub comes first in the input.
  - OKX Demo `uid 1` and OKX live `uid 1` give two groups.
  - Two Binance accounts without a master but with `groupLabel: "Desk A"` give one group, titled `Binance · Desk A`.
  - A label overrides a master uid.
  - Paper accounts give one `Paper` group.
- [ ] **Step 2: Write the failing UI tests** in `exchanges-card.test.tsx`.
  - With a main and a sub account, the card shows the group title once, above both rows.
  - The sub's row shows `Sub-account of 1`.
  - A "Group" button opens a dialog whose Save sends `PUT /accounts/<id>/group` with the typed name. An empty field sends `null`.
  - Add an `AccountPicker` test: a single group renders no `<optgroup>`; two groups render one `<optgroup label=title>` each.
- [ ] **Step 3: Run** `pnpm test`. The new tests fail.
- [ ] **Step 4: Implement.**
  - `groupAccounts`.
  - `optgroup`s in `AccountPicker` and the Agents select, only when there is more than one group.
  - In `ExchangeCard`, render statuses grouped by looking each `status.accountId` up in the app's `accounts`. A status whose account is not loaded yet goes in a trailing untitled group.
  - Give `StatusRow` the sub-account line and the Group button. The dialog has one `Input`, Save and Cancel, uses `attempt(() => api.put(...))`, and shows the server's refusal text.
  - Write the EXCHANGES.md section.
- [ ] **Step 5: Run** `pnpm test`, `pnpm typecheck` and `pnpm build`. They pass.
- [ ] **Step 6: Commit.** Message: `Group exchange accounts by main account in the UI`.
