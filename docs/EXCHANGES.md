# Exchanges and exchange plugins

> **DYOR: do your own research.** MochiPrep is not financial advice. AI output can be wrong, and you are responsible for your own trades.

An exchange is a plugin: a separate program that MochiPrep starts and talks to over a small protocol ([plugin protocol](PLUGIN_PROTOCOL.md)). OKX and Bybit are the exchanges today, and each has its own plugin program in this repository. What is specific to OKX is in the [OKX appendix](#appendix-okx), and what is specific to Bybit is in the [Bybit appendix](#appendix-bybit), both at the end of this page.

## What a plugin does, and what it does not

A plugin translates MochiPrep's calls into the exchange's own API and translates the answers back. It receives the API key for its own exchange and nothing else: never the master password, the data key, your AI keys, or another exchange's key. It is started with a cleared environment, and its key is sent over standard input only, so the key is never on the command line or on disk in plain text.

MochiPrep itself decides every safety rule: the account limits, arming, the refusal of a key that can withdraw, never resending an order after an unknown outcome, and the ledger. A plugin cannot switch these off. It can still place any order with the key it holds, which is why only plugins you trust should get a key.

## Official and third-party plugins

- **Official plugins** are built and signed by the MochiPrep release process. Each release publishes a signed list of them (`plugins.json`). MochiPrep checks the list's signature against the MochiPrep updater key before it downloads anything, and checks each plugin's signature and hash again. On upgrade, if you already have OKX accounts, the OKX plugin installs automatically from this list. Otherwise press **Install** in **Settings > Exchanges**. With `MOCHIPREP_OFFLINE=1` nothing is downloaded.
- **Third-party plugins** are anyone else's. You upload a `.mochiplugin` file in **Settings > Exchanges**. MochiPrep shows the publisher's key id and public key and the sites the plugin says it connects to, and warns you in these words: "This plugin is not made by MochiPrep. It receives your API key for this exchange and can place any order with it, and it could misreport positions or key permissions. MochiPrep's risk checks only cover orders placed through MochiPrep, and MochiPrep cannot limit which sites it connects to. Only use plugins you trust, with a sub-account that cannot withdraw and holds limited funds."

To approve a third-party plugin you type `TRUST` and the publisher's key id, for example `TRUST 0123456789ABCDEF`. The key id is 16 upper-case hex digits. Typing it means you have read the key shown on screen. Check that it is the key the publisher announced somewhere else, such as their website. MochiPrep remembers the approval for that key only: a plugin signed by another key asks again. An upload that waits more than 10 minutes for your approval is dropped.

A plugin that is not signed, or whose signature or hash does not match its file, never starts. This is checked before every start, not only when you install it.

## Plugin states

Settings > Exchanges shows each plugin as stopped, starting, running, crashed or invalid.

- **Crashed.** MochiPrep restarts a plugin that exits, waiting 1, 2, 4, 8 and 16 seconds. After 5 restarts within 10 minutes it stops trying, and the plugin stays crashed until you press **Retry**.
- **Invalid.** The installed files no longer match their signature, or the plugin cannot run on this computer. It does not start again until you press **Retry** or install it again.
- **A call that gets no answer** is treated like an exchange that did not answer: the outcome is unknown, and MochiPrep looks the order up. It does not send it again.

## A missing plugin

An account whose exchange has no installed plugin stays listed, disconnected. It shows: "Needs the {name} plugin. Install it in Settings > Exchanges."

Without its plugin MochiPrep cannot read the account's positions, so the account's row in Settings also says: "Positions on {name} cannot be closed through MochiPrep until the plugin is installed. Stop-loss and take-profit orders already on {name} still work. Close positions on the {name} website if needed." The orders already on the exchange stay there. MochiPrep cannot place, change or cancel anything until the plugin is back, so close what you need to close on the exchange's website.

## Removing a plugin

Remove it in Settings > Exchanges. This first disarms and disconnects every account of that exchange. It does not touch positions or orders on the exchange. Accounts that used it become "missing plugin" accounts as above.

Keys you saved with your master password stay saved. When a plugin for that exchange is installed again while MochiPrep is unlocked, those accounts reconnect at once, through every check a manual connect runs. While MochiPrep is locked, they reconnect at the next unlock. A real account always comes back **disarmed**, so you must arm it again yourself.

## Updating a plugin

An installed plugin is not updated automatically yet, and Settings > Exchanges offers the catalog's Install only for a plugin that is not installed. To move to another version, upload its `.mochiplugin` file in Settings > Exchanges. A package signed by the key already installed (the official key for the official plugin, or the third-party key you approved) replaces the installed version at once: MochiPrep disarms and disconnects that exchange's accounts, swaps the files, and reconnects the accounts with saved keys if MochiPrep is unlocked, with real accounts disarmed. A third-party package signed by another key waits for `TRUST` and its key id, as a first install does. An official package never replaces a third-party plugin of the same id, or the other way round: remove the installed one first.

## What has not been verified

This applies to every exchange plugin, and the OKX and Bybit plugins in particular: each has only been run against its own in-process fake exchange. The plugin catalog and the automatic install have never fetched from a real release, because no release with `plugins.json` exists yet. The release workflow's plugin signing and upload have not run in CI. The OKX-specific list is at the end of the [OKX appendix](#appendix-okx), and the Bybit-specific list is in the [Bybit appendix](#appendix-bybit).

---

## Appendix: OKX

> **DYOR: do your own research.** MochiPrep is not financial advice. AI output can be wrong, and you are responsible for your own trades.

> **Status: tested only against a simulated exchange.** The OKX client follows OKX's published API, and its signature format was accepted by the real endpoint, but no order has ever been placed on OKX Demo Trading or a real account. Real money can be lost, including through a bug in this software, and AI decisions can be wrong. You are responsible for every order.

### Before your first real order

Go through these steps in order, and stop at the first surprise.

1. In OKX, set the account to **Futures mode** and **one-way** position mode.
2. Create a **Demo Trading** API key with **Trade** permission only, as described in [How to get API keys](API_KEYS.md). Bind it to your IP address if you can.
3. In **Settings > OKX trading**, connect with the **Demo Trading** environment.
4. Place a market order with a stop loss from **OKX Trading**. On OKX, confirm that the order, its stop loss and the isolated margin are what you expect.
5. Close the position. Then try a limit order, a cancel, and one agent run.
6. Stop the network or MochiPrep while a position is open, and confirm the stop loss is still on OKX.
7. Only then create a real key, again with **Trade** only and no Withdraw permission, and start with small limits.

### How orders are protected

| Layer | What it does |
| --- | --- |
| Connect | Refuses a key that can withdraw or cannot trade, and refuses accounts in hedge mode or Spot mode. Contract specifications must match what was read when the pair was added. |
| Arm | Real orders stay off until you type `TRADE REAL MONEY`. Demo accounts do not need arming. |
| Account limits | Order size, leverage, number of positions and daily loss, checked on every order from you or an agent. The default maximum is 100 USDT per order. |
| Stop loss | Required on every new position. It is sent to OKX as an attached order, so it keeps working if MochiPrep stops. |
| Sync | Balance, positions and orders refresh every 5 seconds. New positions are refused if sync has been lost for 30 seconds, and agents pause. |
| Stale prices | New positions are refused when the price is older than 10 seconds. |
| Duplicates | Each order is saved before it is sent, so a repeated request does not send a second order. |
| Unknown outcome | If OKX does not answer, MochiPrep looks the order up by its client ID. It is **never sent again**. |
| Stop All | Stops every agent and disarms real orders. Open positions and their stop losses stay on OKX. |

Closing isolated net positions is available while disarmed. The close request identifies the selected row; MochiPrep checks that identity and size against OKX before sizing and again before submission. OKX accepts an instrument and margin mode on its order endpoint, so this check cannot lock the position against trades happening after the last read. Close cross-margin positions in OKX.

This changed the API in v0.1.1: on an OKX account, `POST /api/positions/{accountId}/{symbol}/close` now requires the `positionId` of the row to close, and answers 400 without it. Paper accounts do not need it. A script, or a web page cached from an earlier version, that closes OKX positions without it must send it.

To reduce an isolated position by a specified quantity, select **Reduce only** on the trading ticket, choose the position, then choose Market or Limit. The ticket sends the selected `positionId` with `reduceOnly: true` to `POST /api/orders`. MochiPrep verifies that the order reduces that position and the requested quantity fits. OKX handles the matching and lifetime of a resting reduce-only limit order.

An agent in Suggest mode can run without arming, because it places no orders. Accepting a suggestion needs an armed account, except for a close, and the risk checks run again at that moment.

Starting, resuming or running one cycle of an Auto agent on a disarmed real account opens the arm dialog first, and the agent starts only once you have typed the phrase. Disarming an account pauses its running Auto agents, with a note on each, so they stop asking the AI for orders that would be refused; its Suggest agents keep running.

An agent that reads news on a real account takes third-party text as input. Anyone can publish a headline written to steer an AI. The account limits limit the damage, but not the decision, so prefer Suggest mode here.

Keys with Trade permission can also transfer funds and change account settings on OKX. Store them as carefully as a password. We suggest a separate OKX sub-account that holds only money you can afford to lose.

### Stop losses, take profits and trailing stops

A position's protection is its stop loss, an optional take profit and an optional trailing stop. You can change them from the position's pencil button. An agent can also change them with a `PROTECT` decision.

- **Placed before cancelled.** New protection is placed on OKX first, and the old protection is cancelled only after OKX has accepted the new one. The position is never left without a stop. If OKX refuses a change, the protection that OKX already accepted stays in force, and the dialog shows what is in force now.
- **Arming.** Changes that can only lower risk work while disarmed, like an exit. Changes that add risk need the account to be armed. Adding a stop loss or trailing stop where there was none, and moving a stop loss toward the price, are examples of changes that add risk. A refused change says `NOT_ARMED: this change increases risk`.
- **Risk budget for agents.** A new or looser stop loss from an agent must keep the loss within the agent's risk per trade if it fires. Keeping or tightening a stop is always allowed. Manual changes in the dialog do not use this budget.
- **Awaiting confirmation.** If OKX does not answer a change, the order is never sent again. The dialog says "Sent to OKX, awaiting confirmation", the old protection stays in force, and further changes wait until it is resolved.
- **No record yet.** If OKX still has no record of an ordinary order a minute after it was sent, MochiPrep shows it as canceled with "OKX has no record of this order yet; check its outcome in OKX". OKX did not confirm a cancellation: MochiPrep keeps looking the order up and takes up whatever OKX then reports, and the order ticket keeps its retry key meanwhile. Three days after that local expiry, the next lookup that OKX answers with no record changes the reason to "OKX has no record of this order". A lookup that fails or goes unanswered leaves the order unconfirmed. A deferred market take profit has its own reason, "OKX has no record of this market take profit; check its outcome in OKX", and keeps being looked up without this three-day limit. Nothing is resent in any of these cases.
- **External orders.** Stops and targets you place in the OKX app appear on the position as External. MochiPrep never cancels or edits them.
- **Cleanup.** When a position closes on OKX, MochiPrep cancels its own leftover stops only after the position has been missing for two checks at least 10 seconds apart. A failed cancel shows as a Cancel pending badge and is retried on every sync.

### Trailing stops: what is not verified yet

Live trailing stops and protection changes have not been verified on OKX Demo Trading, and they are untested with real money. Treat them as experimental until you have tried them on a Demo account. These points are still unconfirmed against OKX. Until they are, MochiPrep does the following:

1. **Callback range.** MochiPrep accepts a ratio callback from 0.1% to 30% only, and refuses anything else before sending.
2. **Activation direction.** MochiPrep assumes OKX starts tracking once the last price reaches the activation price, and refuses an activation price that is not beyond the reference price on the profitable side.
3. **Combined trailing protection.** OKX rejected a fixed SL plus attached trailing stop with `54091`. MochiPrep now attaches the fixed SL by itself, then submits the optional TP and trailing stop separately after the entry fills. If the remainder of a partially filled order is canceled, it is unconfirmed whether OKX keeps the attached stop for the filled size. MochiPrep sends the optional exits only after it confirms that attached stop on OKX, or a replacement fixed stop covering the current position. Until you have checked the stop on OKX, do not rely on it for a partially filled position. TP plus trailing without SL also defers trailing. A trailing-only entry remains attached, subject to the account's stop-loss requirement. The trailing stop starts tracking only when that separate order reaches OKX; it is not atomic with entry and cannot recover earlier price extremes. A rejection leaves the fixed stop untouched and is shown on the trailing order row. Unsent intent survives restart; once submission starts, it is resolved only by lookup and is never resent. A crash immediately before sending may therefore leave the trailing stop unplaced.

   Before sending, MochiPrep verifies the entry fills that still belong to the current isolated position. It allows a short window for the position, execution history, or fixed stop to appear. Each deferred exit is sized to the entry fills verified in the current position. Executions from before a close are excluded. OKX fills do not state their margin mode, so an ordinary fill on the same pair from an order MochiPrep did not place (a cross-margin trade, or one made in the OKX app) leaves the entry unverified. MochiPrep then waits and cancels the deferred exit with its reason, rather than sizing it to part of the entry. An exit already waiting for evidence of a position adjustment is not cancelled by this: it stays pending, neither sent nor cancelled, until that evidence arrives. While a deferred exit shows as pending, check the position's orders on OKX rather than assume the exit is active. If MochiPrep cannot verify any remaining entry fills or confirm the fixed stop after a partial cancel, it cancels the deferred exit and shows the reason. If a fresh OKX quote dated strictly after the final entry fill shows that the activation price has been reached, OKX starts trailing from submission. If a fresh OKX quote, within the account's maximum quote age and dated strictly after the final entry fill, shows that take profit has been reached, MochiPrep sends a reduce-only market order for the verified quantity. A stale quote leaves the target pending. Simultaneous targets keep separate allocations when execution history confirms that the earlier reduction came from another verified target and the position remained open. The execution price can differ from the target. This lifecycle has fake-exchange regression coverage and still needs Demo verification. See the [OKX order contract](https://www.okx.com/docs-v5/en/#order-book-trading-trade-post-place-order) and [attached trailing changelog](https://www.okx.com/docs-v5/log_en/#2026-04-13).
   A position adjustment can advance its update time without a trade. An otherwise attributable deferred exit stays pending when the adjustment is unexplained. If the same position, trade and quantity were already verified in the session, the adjustment alone does not block the exit.
4. **Cancelling trailing stops.** If OKX refuses to cancel a trailing stop after its position closed, new positions on that pair stay refused until you cancel it in the OKX app.
5. **Reduce-only stops after a close.** It is not confirmed what OKX does with reduce-only stops once their position closes. MochiPrep cancels its own after the cleanup wait, and never touches External ones.
6. **Which price is tracked.** It is not confirmed whether OKX trails the last, mark or index price. MochiPrep shows the trigger price that OKX reports.
7. **Fixed size.** Protection orders are sent with the position size at the time they were placed. If you add to the position in the OKX app, MochiPrep's stop covers only the original size until the protection is changed again.
8. **Stop size with stacked entries.** When two entries fill into one position, it is not confirmed how OKX reports each attached stop's size. MochiPrep keeps every entry's stop until a stop sized to the whole position replaces them.
9. **Extra full-position stop.** It is not confirmed whether OKX accepts one more stop sized to the whole position beside the per-entry stops. If it refuses, the per-entry stops stay in force.
10. **Oversized stop at trigger.** It is not confirmed whether OKX trims or rejects a triggered reduce-only stop that is larger than the remaining position. If it rejects, part of the position may stay open after its stop triggers.
11. **Net-mode fill classification.** The OKX fills endpoint documents subtypes `3` and `4` for opening long and short. MochiPrep requires these explicit open subtypes before using a newer fill to confirm that an earlier entry still belongs to the current position. Demo testing is needed to confirm which subtypes OKX returns for adds to an isolated net swap position. [OKX fills endpoint](https://www.okx.com/docs-v5/en/#order-book-trading-trade-get-transaction-details-last-3-days)

### Agent results in the Trading Arena

An exchange account's balance moves with deposits and transfers, so the arena shows no return for an OKX agent. It shows the agent's own P&L in USDT instead:

- Closed positions come from OKX's position history (`account/positions-history`), read once a minute and kept in MochiPrep, because OKX keeps only three months. Each counts OKX's `realizedPnl`, which includes fees and funding. Stops, take profits and closes made in the OKX app count too. A long history is read over several minutes.
- The open position on the agent's pair adds what OKX has realized on it so far (fees, funding, partial closes) and its unrealized P&L.
- A confirmed opening-side execution from one of the agent's orders must fall inside an isolated net position's exchange timestamps. An order that is only partially filled still provides execution evidence. MochiPrep uses OKX's execution time even if reconciliation happened later. Ambiguous overlapping lifetimes cannot establish ownership. MochiPrep records recent executions immediately and backfills OKX's three-month transaction history in bounded pages. Executions that OKX can no longer supply stay outside the reported total. The result covers the whole net position, including manual activity that changes it.
- Agents configured for the same account and pair do not get separate P&L. Confirmed participation by another agent also marks the P&L as shared after that agent is moved or deleted.

Not yet confirmed against OKX:

1. **Partial closes.** It is not confirmed whether a partly closed position's history record carries the total realized so far or only the latest part. MochiPrep keeps one record per position (its posId and open time) and takes the newest, which would undercount if OKX reports each part separately.
2. **Paging.** MochiPrep assumes `after` returns records last updated before the given time. The first read stops after 1,000 records.
3. **Open time.** MochiPrep reads a position's open time from `cTime`, and assumes a position that went flat and reopened gets a new `cTime`. An open position without one is left out.
4. **Realized P&L on an open position.** MochiPrep assumes the open position's `realizedPnl` already includes any partial close, and then skips that position's history record so it is not counted twice.

### Trading pairs

Pairs you add in **Settings** trade on OKX like the built-in ones. Orders are sent in contracts, and contract sizes vary widely: a BTC contract is 0.01 BTC, and a PEPE contract is 10,000,000 PEPE. One contract can be larger than a small order, and each pair has its own minimum size.

Specifications are read from OKX when you add a pair, and checked again every time you connect. If they have changed, connecting stops. Prices are rounded to the pair's tick size before they are sent. Check the first order on any new pair on OKX, and remember that small coins move faster and have thinner order books than BTC.

### Restarts

By default, OKX keys are held only in memory. After a restart, the account stays listed but is disconnected and disarmed, and its agents are paused. Your positions and stop losses remain on OKX. Reconnect in **Settings**, then arm again.

With a master password set, you can tick **Save encrypted with my master password** when you connect. The key is then stored encrypted, and it reconnects when you unlock after a restart. Reconnecting runs every check a manual connect does. A real account always comes back **disarmed**, so you must arm it again yourself. Disconnecting an account, or turning off the master password, deletes the saved key.

### Limits

- Balances and positions come from OKX and refresh every 5 seconds. MochiPrep keeps no ledger for exchange accounts.
- You can change protection from MochiPrep. Anything you place on OKX yourself is shown as External and is never touched.
- A stop or take profit that fills on OKX appears as a position change, not as a fill in MochiPrep's history, so it has no chart marker.
- Daily loss is measured from the first equity snapshot of each UTC day, and it includes deposits and withdrawals made that day.
- Order status is checked by polling, not streamed.

### Plugin-specific items not verified yet

These were added when OKX became a plugin. They have the same status as the OKX list above.

1. **The OKX plugin on a real account.** Like OKX before it, the plugin has only been run against the in-process fake OKX, never OKX Demo Trading or a real account.
2. **The plugin catalog and automatic install.** MochiPrep has never fetched `plugins.json` from a real release, and no release with that file exists yet.
3. **Release signing and upload.** The release workflow's plugin signing and upload have not run in CI.

---

## Appendix: Bybit

> **DYOR: do your own research.** MochiPrep is not financial advice. AI output can be wrong, and you are responsible for your own trades.

> **Status: never run against Bybit Demo Trading or a real Bybit account.** The Bybit plugin has only been run against a simulated Bybit that MochiPrep's own tests provide. No order has ever reached Bybit. Real money can be lost, including through a bug in this software, and AI decisions can be wrong. You are responsible for every order.

Bybit works like OKX in MochiPrep: the same account limits, arming, stop-loss requirement, sync, unknown-outcome rule and Stop All apply, as listed in [How orders are protected](#how-orders-are-protected). Only the differences are described here.

### Before your first real order

Go through these steps in order, and stop at the first surprise.

1. In Settings > Exchanges, press **Install** for the Bybit plugin. It is not installed automatically.
2. In Bybit, make sure the account is a **Unified Trading Account (UTA)**. A Classic account is refused. How to upgrade is in Bybit's own help center; read Bybit's notes first, because an upgrade cannot always be undone.
3. Set the account's margin mode to **Isolated Margin**. MochiPrep cannot choose it per order, because Bybit sets it for the whole account. Cross Margin and Portfolio Margin are refused. Where Bybit keeps this setting is described in Bybit's help center, and it may move.
4. Set USDT perpetuals to **one-way** position mode. Bybit's help center describes where to change it; Bybit may refuse the change while a position or order is open on that contract. Hedge mode is refused.
5. Create a **Demo Trading** API key with **Contract Trade: Orders and Positions** only, no Withdraw permission and, if you can, no transfer permission. Bind it to your IP address if you can. Bybit's help center explains how to reach Demo Trading and create its keys; [How to get API keys](API_KEYS.md#bybit) has the permissions MochiPrep needs.
6. In **Settings**, connect the account with the Demo environment. Then follow steps 4 to 6 of the [OKX list](#before-your-first-real-order) on Bybit: a market order with a stop loss, closing it, a limit order and a cancel, one agent run, and stopping MochiPrep while a position is open.
7. Only then create a real key, again with Contract Trade only, and start with small limits.

A key that can withdraw is always refused. A key that is read-only, or that lacks Contract Trade orders, counts as a key that cannot trade and is refused.

### What differs from OKX

- **No trailing stops.** Bybit's trailing stop is a setting on the position, with no order id of its own, so MochiPrep could not look it up after an unknown outcome. A trailing stop on a Bybit account is refused, whether you enter it or an agent proposes it, and agents on a Bybit account are told it is unavailable. An agent on a Bybit account cannot be saved with trailing stops allowed or with "exit by trailing stop"; an agent saved that way earlier, or a Bybit account's own "exit by trailing stop" limit, is ignored there, so its entries take a take profit as usual. MochiPrep does not substitute a trailing stop of its own. Stop loss and take profit work.
- **The transfer warning.** A key with a transfer permission (`AccountTransfer`, `SubMemberTransfer` or `SubMemberTransferList`) can still connect, but the connect answer and the account row say: "This key can transfer funds out of this account." Create a key without these permissions if you can. A key with the Withdraw permission is refused. OKX has no such transfer permission, so it never shows this warning.
- **Account requirements.** A Unified Trading Account, Isolated Margin and one-way mode are all required. If one is missing, connecting stops with a text that says which setting to change, as in steps 2 to 4 above. One-way mode is checked on the built-in pairs and on every pair with an open position, not on every pair MochiPrep knows for Bybit, so set it for every USDT perpetual you will trade.
- **Attached stops have their own ids.** The stop loss and take profit sent with an entry get ids from Bybit, linked to the entry by `parentOrderLinkId`. MochiPrep matches them to the entry that way. Stops that MochiPrep replaces or edits later are Bybit conditional orders that carry MochiPrep's own client ids.
- **Quantities are in the coin.** Bybit orders are sized in the base coin (for example 0.001 BTC), not in contracts. Specifications are read from Bybit's instrument list, and the contract size in MochiPrep's records for Bybit is 1.
- **The Arena shows open positions only.** Bybit's closed-PnL records describe one closing order each, with no position id or open time, so MochiPrep cannot rebuild a closed position's lifetime from them. A Bybit agent's result in the Trading Arena therefore counts only what is on its open position, and the realized profit of a position that has fully closed drops out of it. Its trade count is the number of the agent's own fills, and it shows no win rate. Read closed results on Bybit itself.
- **Realized PnL per order** comes from Bybit's closed-PnL records, matched by order id and added up with the fees. It is empty until Bybit has written that record.
- **Replay and paper trading stay on OKX prices.** The replay plays recorded OKX bars, and a paper account uses the OKX feed. A Bybit account trades live only. Its quotes, candles and instruments come from Bybit's public feed, which needs no key and is the same for Demo and real accounts.
- **The plugin runs only while needed.** The Bybit plugin starts when a Bybit account connects (or reconnects after you unlock, or when you install the plugin while such an account exists), and stops one minute after its last account session closes and no Bybit quote is in use. The OKX plugin keeps running as before.
- **Pairs.** A pair Bybit does not list cannot be chosen for a Bybit agent. An existing agent skips it, with the reason recorded.

### Limits

- Balances and positions come from Bybit and refresh every 5 seconds, as on OKX.
- Looking up an attached stop leg reads the pair's order history (up to 7 days) page by page, from the newest, up to 20 pages. On a very busy pair the leg can lie past that, and its lookup then answers "unknown" until it is listed again. Nothing is cancelled or resent while it is unknown, but the account's sync reports an error and its agents pause. The lookup is not bounded by the entry's time, because the core does not send that time to the plugin.
- Bybit keeps a cancelled or rejected order that never filled for only 24 hours. A lookup of an older one reads "does not exist". That is safe, because such an order never filled, but the record cannot then be told apart from an order that was never sent.
- Closing and reducing positions, protection changes, restarts and saved keys behave as in the OKX appendix, apart from the differences above.

### Not yet confirmed against Bybit

**Never run against Bybit Demo or a real account.** The owner's recommended check before trusting real money is to go through each item below on a Demo account. Wherever Bybit answers differently, the plugin's translation is wrong and an order could be misread. Every value in the simulated Bybit that is not in Bybit's documentation was chosen by us, and is listed here.

**Orders and stops**

1. **Attached stop loss and take profit.** An entry's stop is sent with the order (`tpslMode=Partial`, market orders, triggered by the last price), and MochiPrep expects Bybit to create stop legs that point at the entry through `parentOrderLinkId`. Check on Demo that the legs appear, that they carry that link, and that their trigger type matches. We assume one leg per entry and kind, though with several partial fills Bybit may create one per fill. We also assume the legs read as partial stop loss or take profit (`PartialStopLoss`, `PartialTakeProfit`), or as plain stop loss or take profit with a parent.
2. **Where stops are listed.** It is undocumented whether partial stop legs are listed under the stop-order filter or the TP/SL filter, and whether order history accepts a filter at all or what its default is. The plugin reads each, with and without the filter. Check that the reads find every leg and that none shows twice.
3. **Open orders and recent closed ones.** Bybit documents `openOnly=0` (the default) as open orders only and `openOnly=1` as up to the 500 most recent closed orders, and says a query by order id or client id ignores `openOnly`. A lookup reads both, then the history, so it does not depend on which of them lists the order; the simulated Bybit answers as documented. Check that a recently closed order is found in one of the two open-orders reads. A plain order's trigger price of `0` or empty is read as "not a conditional order".
4. **A stop whose trigger already passed.** If a conditional order is created after its trigger price was passed, we assume real Bybit refuses it with `110092` (expected rising) or `110093` (expected falling). MochiPrep reads both as its "would fire now" refusal, as for OKX: a take profit whose target has already passed waits for a fresh quote and is then closed with a reduce-only market order. The simulated Bybit answers those two codes; check on Demo that Bybit does too, and that it never fires such an order at once instead.
5. **Order states.** `New` and `Untriggered` count as live, `PartiallyFilled` as partly filled, `Filled` as filled, and `Cancelled`, `Rejected` and `Deactivated` as cancelled, with the filled amount kept. On top of that we assume `Triggered` on an ordinary order is live, `PartiallyFilledCanceled` is cancelled, a conditional order that is `Created` is still waiting (live), and a conditional order that is `Triggered`, `New`, `Filled` or `PartiallyFilled` is in force. A state not on this list passes through unchanged, and MochiPrep then reads the order as open or no longer alive. Check which words Bybit uses at each stage of a market, a limit and a stop order.
6. **Cancelling an attached stop.** We assume cancelling a stop leg by its order id works like cancelling by client id.
7. **Duplicate client id.** A repeated client order id (`110072`) is treated as a refusal. MochiPrep never resends, so it can appear only if Bybit already holds the order, and the next sync then finds it by lookup.
8. **Leverage.** A leverage change that changes nothing (`110043`) is read as success. The simulated Bybit also uses `110013` for leverage out of range and `110017` for a reduce-only order with no position. Those two codes are our invention. Check what Bybit answers.
9. **Lookup by client id.** A lookup reads open orders first, then recent closed orders, then up to 7 days of order history, and answers "none" only when all are empty. Bybit keeps cancelled or rejected orders without fills for only 24 hours. An order's last trade is read from its executions by order id alone, since Bybit ignores every other parameter, a time window included, when the order id is given; how far back such a read reaches is not documented, and the simulated Bybit keeps the default 7 days, so an order last filled longer ago may show no trade id. Check how long each kind of order stays visible, and how far back an executions read by order id reaches.
10. **Unknown outcomes.** A timeout after the request was written, an HTTP 5xx, `retCode` 10000 (server timeout) or 10016 (server error), or an unreadable answer is treated as unknown, and the order is looked up, never resent. On a write, 10002 (time window) and 10006 (rate limit) are treated the same way. Check that Bybit has no other code for "accepted, result unclear".

**Fills, ids and history**

11. **Ids that MochiPrep reads as numbers.** MochiPrep orders fills by a number and pages history by another. Bybit has an execution id that is a UUID, and a sequence number per symbol. We use: trade id = the sequence number; for forced closes (`BustTrade`) and auto-deleveraging (`AdlTrade`) the negative of it, because MochiPrep reads negative ids as system fills, as on OKX; history id = execution time in milliseconds times 1000, plus the sequence number modulo 1000. Two executions of different pairs in the same millisecond whose sequence numbers agree modulo 1000 get the same history id, and one of them may be skipped by the next page. Check that the sequence number really increases per symbol, that a position's `seq` is the same counter as its fills', that a position's update time equals the time of the fill that last changed it, and what Bybit does with `seq` on a forced close.
12. **History windows.** We assume the end time of an executions request is inclusive, that with only an end time the window is the 7 days before it (and with only a start time the 7 days from it), that the symbol is optional on the account-wide history, and that funding rows are listed (and are left out of fills). Check each.
13. **Closed PnL.** We assume the end time is inclusive, that a closed-PnL row carries the order id of the closing order, and that a row appears within 7 days of the order's creation time. We assume `closedPnl` is net of fees, and it is unknown whether it includes funding. Realized PnL per order is built as `closedPnl` plus the open fee plus the close fee, which assumes OKX's gross meaning of order PnL. Check against a closed trade on Bybit's own page.
14. **Fees.** We assume the fee detail for USDT is a positive string and take its absolute value. The simulated Bybit charges a fee rate of 0.00055, which we chose and which may not be your account's rate.
15. **Fill type.** MochiPrep classifies a fill from its side and whether it closed size: opening buy, opening sell, closing sell, closing buy. Bybit's own example of an opening fill writes `closedSize` as an empty string, so an empty closed size counts as zero, an opening fill; the simulated Bybit writes it that way. A fill without the field, or with a value that does not read, has no type, and the position is then read as changed. A fill that flips a position has no type either. Check that Bybit's closed size is empty or `0` on every opening fill and filled in on every closing one.

**Account**

16. **Available balance.** We compute it from the USDT coin as wallet balance minus position margin, order margin and locked amount. Bybit's own total available balance is not used, because it is in dollars across coins and may be empty under isolated margin. Check that the number matches what Bybit shows as available.
17. **Account checks.** A Unified Trading Account is recognized by `unifiedMarginStatus` 3, 4, 5 or 6. One-way mode is recognized by every position row of the built-in pairs (which Bybit returns even at size 0) and of every open position showing position index 0. Other pairs are not checked. A pair that Bybit does not list is skipped in that check when its position read answers with `retCode` 10001, and we assume 10001 is the code for that. A pair outside a key's symbol whitelist is skipped the same way when it answers 10029, which Bybit documents as "check symbol whitelist"; such a key connects when the pairs it can read and its open positions are all one-way, and is refused when none can be read. Its contract check reads a pair outside the whitelist from Bybit's public instrument list, without the key. That read goes to the account's own host, so on Demo Trading it goes to `api-demo.bybit.com`, which Bybit lists as serving market endpoints; if it does not, a whitelisted Demo key is refused (the safe side). Every other refusal stops connecting. Check each against a real account, and whether Bybit refuses a signed market-data read outside the whitelist at all (the simulated Bybit assumes it does).
18. **Position settings.** A take profit, stop loss or trailing stop set as a setting on the position in Bybit's own app is not read from the position: MochiPrep's position view has no place for it. It shows as external protection only if Bybit also lists it among the account's open conditional orders, which we have not confirmed. Check on Demo whether such a setting appears in Settings > Exchanges as external protection.
19. **Maintenance margin.** The risk checks use a maintenance margin rate of 0.005 for liquidation estimates, as for OKX, though Bybit uses tiers. The simulated Bybit also invents a liquidation price. Treat both as rough.
20. **Instruments.** We read the quantity step as the lot size and take the instrument list's own minimum, tick size and maximum leverage, with a contract size of 1. Check that a small order on a new pair is accepted at the minimum.
21. **Paging.** The cursor of the instrument list is assumed to need URL encoding, which the plugin does, and the funding interval field is assumed to be called `fundingInterval` (in minutes).

**Hosts, time and the public feed**

22. **Demo endpoints.** The plugin uses `https://api-demo.bybit.com` for Demo Trading and `https://api.bybit.com` for a real account. Bybit says demo public market data is the real exchange's, so for both the plugin reads `wss://stream.bybit.com/v5/public/linear` and `https://api.bybit.com`. Check that Demo accepts its key at the demo host, and that Demo prices match the live market closely enough for the stale-price check.
23. **Time.** The plugin reads Bybit's server time when a session opens and corrects its own timestamps by the measured offset, with a 5-second receive window. Check that no request is refused for its time.
24. **Quote time.** The public feed takes the ticker message's own timestamp (`ts`, in milliseconds) as the quote time, and while polling it uses the time in the answer's envelope. We assume the ticker's data is a single object, not a list. The feed counts any message as a sign of life, so the exact shape of Bybit's reply to a ping is not relied on.
25. **Candles.** Candle volume (the sixth value) is assumed to be in the base coin. The last candle is marked closed or still forming from the clock, not from anything Bybit sends.

**The plugin**

26. **The Bybit plugin on Demo or a real account.** Like OKX before it, it has only been run against its in-process fake, which we wrote from Bybit's documentation. This is the main thing the list above cannot cover.
27. **The plugin catalog and release signing.** The Bybit plugin is built, signed and listed in `plugins.json` by the release process, which has never run, so MochiPrep has never downloaded or installed the Bybit plugin from a real release.
