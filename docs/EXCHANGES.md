# Exchanges and exchange plugins

> **DYOR: do your own research.** MochiPrep is not financial advice. AI output can be wrong, and you are responsible for your own trades.

An exchange is a plugin: a separate program that MochiPrep starts and talks to over a small protocol ([plugin protocol](PLUGIN_PROTOCOL.md)). OKX, Bybit and Binance are the exchanges today, and each has its own plugin program in this repository. What is specific to OKX is in the [OKX appendix](#appendix-okx), what is specific to Bybit is in the [Bybit appendix](#appendix-bybit), and what is specific to Binance is in the [Binance appendix](#appendix-binance), all at the end of this page.

## What a plugin does, and what it does not

A plugin translates MochiPrep's calls into the exchange's own API and translates the answers back. It receives the API key for its own exchange and nothing else: never the master password, the data key, your AI keys, or another exchange's key. It is started with a cleared environment, and its key is sent over standard input only, so the key is never on the command line or on disk in plain text.

MochiPrep itself decides every safety rule: the account limits, arming, the refusal of a key that can withdraw, never resending an order after an unknown outcome, and the ledger. A plugin cannot switch these off. It can still place any order with the key it holds, which is why only plugins you trust should get a key.

## MochiPrep's own and third-party plugins

- **MochiPrep's own plugins** (OKX, Bybit and Binance) show **By MochiPrep**. The exchanges do not make them: MochiPrep is not affiliated with any exchange. They are built and signed by the MochiPrep release process. Each release publishes a signed list of them (`plugins.json`). A Dev build reads the Dev channel's own list instead, and also accepts plugins signed with the Dev channel's key. MochiPrep checks the list's signature against the MochiPrep updater key before it downloads anything, and checks each plugin's signature and hash again. On upgrade, if you already have OKX accounts, the OKX plugin installs automatically from this list. Once you remove it, it is never installed automatically again. Otherwise press **Install** in **Settings > Exchanges**. With `MOCHIPREP_OFFLINE=1` nothing is downloaded.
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

MochiPrep never updates a plugin by itself. When MochiPrep's list has a newer version of one of its own plugins, Settings > Exchanges shows **Update to** that version. It asks first, because an update disarms and disconnects that exchange's accounts. On the Dev channel, a new build of MochiPrep brings a newer version of a plugin only when that plugin changed, so a plugin's version can be older than MochiPrep's. Contract lists, and so which pairs you can add, come from the plugin: an old one may leave out pairs that a newer one lists.

You can also upload a `.mochiplugin` file in Settings > Exchanges, which is the only way for a third-party plugin. A package signed by the key already installed (MochiPrep's key for its own plugin, or the third-party key you approved) replaces the installed version at once: MochiPrep disarms and disconnects that exchange's accounts, swaps the files, and reconnects the accounts with saved keys if MochiPrep is unlocked, with real accounts disarmed. A third-party package signed by another key waits for `TRUST` and its key id, as a first install does. A MochiPrep package never replaces a third-party plugin of the same id, or the other way round: remove the installed one first. If the new files cannot be put in place or recorded, the earlier plugin comes back.

A plugin signed for the Dev channel does not run in a Stable build: it shows as invalid, and Settings > Exchanges offers the Stable version instead. Until you install it, that exchange's accounts stay disconnected and MochiPrep cannot close positions there.

## Sub-accounts

Each sub-account connects as its own account, with its own key. The plugin reports the main account's uid where the exchange says it: OKX and Bybit do, so a sub-account shows "Sub-account of" that uid and is listed under its main account's group. Binance cannot report a main account, so its sub-accounts are not grouped by themselves.

You can name a group by hand with the Group button on an account row. Accounts on the same exchange and environment with the same name are listed together, and the name wins over the main account. Demo and real-money accounts never share a group.

Grouping only changes how accounts are listed. Arming, limits and every risk check stay per account. MochiPrep never uses a main account's key to act on a sub-account, and never transfers funds between accounts.

### Sub-accounts: what is not verified yet

Not yet confirmed against OKX:

1. **Main account uid.** MochiPrep reads a sub-account's main account from OKX's `mainUid`, and assumes `mainUid` equals `uid` on a main account. This has been tested only against the fake OKX.

## What has not been verified

This applies to every exchange plugin, and the OKX, Bybit and Binance plugins in particular: each is tested only against its own in-process fake exchange. The one exception is a trial of the OKX plugin on a real account (item 1 below). Release v0.2.0 was the first to publish `plugins.json` and plugins signed by the release workflow. Only its OKX plugin has been installed from a release, on one Windows x64 machine. The OKX-specific list is at the end of the [OKX appendix](#appendix-okx), the Bybit-specific list is in the [Bybit appendix](#appendix-bybit), and the Binance-specific list is in the [Binance appendix](#appendix-binance).

---

## Appendix: OKX

> **DYOR: do your own research.** MochiPrep is not financial advice. AI output can be wrong, and you are responsible for your own trades.

> **Status: tested against a simulated exchange, and tried by the owner on a real account.** The OKX client follows OKX's published API, and its signature format was accepted by the real endpoint. On 2026-12-06 the owner tried it on a real account and found no problems; which of the points below that trial exercised was not recorded, so they stay unconfirmed. Real money can be lost, including through a bug in this software, and AI decisions can be wrong. You are responsible for every order.

### Before your first real order

Go through these steps in order, and stop at the first surprise.

1. In OKX, set the account to **Futures mode** and **one-way** position mode.
2. Create a **Demo Trading** API key with **Trade** permission only, as described in [How to get API keys](API_KEYS.md). Bind it to your IP address if you can.
3. In **Settings > Exchanges**, connect with the **Demo Trading** environment.
4. Place a market order with a stop loss from **OKX Trading**. On OKX, confirm that the order, its stop loss and the isolated margin are what you expect.
5. Close the position. Then try a limit order, a cancel, and one agent run.
6. Stop the network or MochiPrep while a position is open, and confirm the stop loss is still on OKX.
7. Only then create a real key, again with **Trade** only and no Withdraw permission, and start with small limits.

### How orders are protected

| Layer | What it does |
| --- | --- |
| Connect | Refuses a key that can withdraw or cannot trade, and refuses accounts in hedge mode or Spot mode. Contract specifications must match what was read when the pair was added. **Reconnect** is for the account you picked: a key that belongs to any other account is refused, and neither account's limits, connection or saved key change. |
| Arm | Real orders stay off until you type `TRADE REAL MONEY`. Demo accounts do not need arming. The phrase counts only for the connection and the limits shown with it. If the account was connected again or its limits changed after you opened the dialog, for example from another window, arming is refused, and the dialog shows the limits the account has now and asks for the phrase again. |
| Account limits | Order size, leverage, number of positions and daily loss, checked on every order from you or an agent. The default maximum is 100 USDT per order. The risk per trade, 0.5% of the equity by default, applies to agents only: it sizes their positions from the stop loss. Where the account and the agent both set a limit, the stricter one applies, and the agent form names the account's when it wins. You set the account's limits when you connect it, and change them at any time with **Ceilings** on its row in **Settings > Exchanges**, or from the form of an agent on the account, without entering the key again. New limits apply from the next order; open positions and orders stay as they are. An agent's order that was sized before you lowered the risk per trade is not sent; the agent decides again in its next cycle. While a real account is armed, raising any limit takes the phrase again, because you typed it for the lower ones; lowering one does not. |
| Stop loss | Required on every new position. It is sent to OKX as an attached order, so it keeps working if MochiPrep stops. |
| Sync | Balance, positions and orders refresh every 5 seconds. The plugin also listens to the exchange's private WebSocket for the account; when it reports an order, position or balance change, the next sync runs within about a second instead of at the 5-second mark. The stream only brings the sync forward: what the account holds is still read over REST, and while the stream is down nothing else changes. New positions are refused while a sync is failing, or once the last good sync is more than 30 seconds old. Agents pause when syncs have kept failing for the grace period set in Settings under Exchange sync (60 seconds unless you change it; 0 pauses them at the first failed sync), and stay paused until you resume them. While syncs are failing, running agents start no cycles, scheduled or for a position change; a cycle that falls due meanwhile runs once a sync succeeds. The operation log records when a run of failed syncs starts and its cause, each change of cause within the run, the pause, and the recovery; repeated failures with the same cause are not logged again. |
| Stale prices | New positions are refused when the price is older than 10 seconds, or the age you set with the account's limits. |
| Duplicates | Each order is saved before it is sent, so a repeated request does not send a second order. |
| Unknown outcome | If OKX does not answer, MochiPrep looks the order up by its client ID. It is **never sent again**. |
| Stop All | Stops every agent and disarms real orders. Open positions and their stop losses stay on OKX. |

Closing isolated net positions is available while disarmed. The close request identifies the selected row; MochiPrep checks that identity and size against OKX before sizing and again before submission. OKX accepts an instrument and margin mode on its order endpoint, so this check cannot lock the position against trades happening after the last read. Close cross-margin positions in OKX.

This changed the API in v0.1.1: on an OKX account, `POST /api/positions/{accountId}/{symbol}/close` now requires the `positionId` of the row to close, and answers 400 without it. Paper accounts do not need it. A script, or a web page cached from an earlier version, that closes OKX positions without it must send it.

After v0.3.0, arming over the API changed in the same way: `POST /api/exchange/{exchange}/{accountId}/arm` requires, beside the typed `confirmation`, the `sessionId` that `GET /api/exchange/status` gives for the account with its limits. It answers 400 without it, and 409 when the account has been connected again, or its limits changed, since that answer. A script, or a web page cached from an earlier version, that arms without it must send it. A reconnect may name its account as `accountId`, as the web app does; a connect without one still connects whichever account the key belongs to.

`PUT /api/accounts/{accountId}/limits` changes an exchange account's limits. It takes `limits` and `shown`, the `limits` that `GET /api/exchange/status` gave before the change, and answers 409, writing nothing, when the account has others by then. It never turns `requireStopLoss` off. Raising a limit of an armed real account also needs the typed `confirmation`, and answers 400 without it.

To reduce an isolated position by a specified quantity, select **Reduce only** on the trading ticket, choose the position, then choose Market or Limit. The ticket sends the selected `positionId` with `reduceOnly: true` to `POST /api/orders`. MochiPrep verifies that the order reduces that position and the requested quantity fits. OKX handles the matching and lifetime of a resting reduce-only limit order.

An agent in Suggest mode can run without arming, because it places no orders. Accepting a suggestion needs an armed account, except for a close, and the risk checks run again at that moment.

Starting, resuming or running one cycle of an Auto agent on a disarmed real account opens the arm dialog first, and the agent starts only once you have typed the phrase. Disarming an account pauses its running Auto agents, with a note on each, so they stop asking the AI for orders that would be refused; its Suggest agents keep running.

An agent that reads news on a real account takes third-party text as input. Anyone can publish a headline written to steer an AI. The account limits limit the damage, but not the decision, so prefer Suggest mode here.

Keys with Trade permission can also transfer funds and change account settings on OKX. Store them as carefully as a password. We suggest a separate OKX sub-account that holds only money you can afford to lose.

### Stop losses, take profits and trailing stops

A position's protection is its stop loss, an optional take profit and an optional trailing stop. You can change them from the position's pencil button. An agent can also change them with a `PROTECT` decision. Several trailing stops on one position, and the **Staged trailing exit** of an agent, work on paper and replay accounts and, on an exchange, only on OKX for now: see [Several trailing stops on OKX](#several-trailing-stops-on-okx).

- **Placed before cancelled.** New protection is placed on OKX first, and the old protection is cancelled only after OKX has accepted the new one. The position is never left without a stop. If OKX refuses a change, the protection that OKX already accepted stays in force, and the dialog shows what is in force now.
- **Arming.** Changes that can only lower risk work while disarmed, like an exit. Changes that add risk need the account to be armed. Adding a stop loss or trailing stop where there was none, and moving a stop loss toward the price, are examples of changes that add risk. A refused change says `NOT_ARMED: this change increases risk`.
- **Risk budget for agents.** A new or looser stop loss from an agent must keep the loss within the agent's risk per trade if it fires. Keeping or tightening a stop is always allowed. Manual changes in the dialog do not use this budget.
- **Awaiting confirmation.** If OKX does not answer a change, the order is never sent again. The dialog says "Sent to OKX, awaiting confirmation", the old protection stays in force, and further changes wait until it is resolved. The change stops at that order: what came after it, such as later trailing stops or the removal of an old one, is not done when OKX confirms. Check the position then and make the change again, which sends only what is missing.
- **No record yet.** If OKX still has no record of an ordinary order a minute after it was sent, MochiPrep shows it as canceled with "OKX has no record of this order yet; check its outcome in OKX". OKX did not confirm a cancellation: MochiPrep keeps looking the order up and takes up whatever OKX then reports, and the order ticket keeps its retry key meanwhile. Three days after that local expiry, the next lookup that OKX answers with no record changes the reason to "OKX has no record of this order". A lookup that fails or goes unanswered leaves the order unconfirmed. A deferred market take profit has its own reason, "OKX has no record of this market take profit; check its outcome in OKX", and keeps being looked up without this three-day limit. Nothing is resent in any of these cases.
- **External orders.** Stops and targets you place in the OKX app appear on the position as External. MochiPrep never cancels or edits them.
- **Cleanup.** When a position closes on OKX, MochiPrep cancels its own leftover stops only after the position has been missing for two checks at least 10 seconds apart. A failed cancel shows as a Cancel pending badge and is retried on every sync.

### Several trailing stops on OKX

An OKX account, Demo or real money, can hold up to five trailing stops (stages) on one position, as [paper accounts do](PAPER_ENGINE.md#several-trailing-stops-at-once), set by an agent with **Staged trailing exit** or by hand. Bybit and Binance accounts refuse them with a reason, and so does an OKX account whose plugin is from before stages: update it in Settings > Exchanges.

> **Real money warning:** This has run only against the fake OKX. Nothing here is confirmed on OKX itself, on Demo or with real money. It was opened to real-money accounts on 2026-12-23, before the checks below were done. Until 2026-12-25 the stages of an agent's entry were cancelled before they reached OKX (see point 11 of the next list), so having traded with the setting on before then says nothing about these checks. Do them on Demo first. If you use real money anyway, start with a small position and compare the orders in the OKX app with what MochiPrep shows.

- **The fixed stop comes first and stays.** The entry carries its fixed stop. The stages are sent after the entry fills and that stop is confirmed on OKX, each as a reduce-only trailing order of its own. Until then only the fixed stop protects the position. An entry whose stages have no fixed stop is refused.
- **Break-even start.** It is worked out from the real average entry price once the entry has filled, with the account's fees.
- **A stage that cannot be placed.** A stage below the pair's minimum size, or one that OKX refuses, is shown on its order row with the reason, and told as an alert. The other stages and the fixed stop stay in force.
- **Known limit.** A stage still waiting to be sent when another stage has already closed part of the position can no longer be matched to the entry's fills. It is cancelled with its reason rather than sent with a guessed size.

These have not been seen on OKX yet. Check them on an OKX Demo account before you trust this with real money. Use a small position on a liquid pair, and compare the orders in the OKX app with what MochiPrep shows.

1. **Five at once.** Set five stages of 100% and a fixed stop on one position. OKX should accept all six, although together they are several times the position's size. If it refuses one, write down OKX's code and how many it accepted.
2. **Closing in parts.** Set a first stage of 50% with a small callback and a second of 100% with a larger one. After the first closes, the second and the fixed stop should close only the rest, and never open a position the other way.
3. **When the position shrinks.** After that partial close, look at the orders left in the OKX app. OKX should not have cancelled or resized them. If it did, MochiPrep should show it, and the position should still have a stop.
4. **Activation price.** Set a stage that starts at a price the market has not reached. It should start following the price there, not from when it was sent. Note also what OKX shows as its trigger price before that. OKX does not document it, so MochiPrep shows a trigger only once it is where tracking from the activation price would put it.
5. **Two at the same time.** Give two 100% stages nearly the same callback. When both trigger, the total closed should be the position and no more.

If check 1 or 2 fails, close the position and turn the setting off: stages are then not safe on OKX as built.

### Trailing stops: what is not verified yet

Live trailing stops and protection changes have not been verified on OKX Demo Trading, and they are untested with real money. Treat them as experimental until you have tried them on a Demo account. These points are still unconfirmed against OKX. Until they are, MochiPrep does the following:

1. **Callback range.** MochiPrep accepts a ratio callback from 0.1% to 30% only, and refuses anything else before sending.
2. **Activation direction.** MochiPrep assumes OKX starts tracking once the last price reaches the activation price, and refuses an activation price that is not beyond the reference price on the profitable side.
3. **Combined trailing protection.** OKX rejected a fixed SL plus attached trailing stop with `54091`. MochiPrep now attaches the fixed SL by itself, then submits the optional TP and trailing stop separately after the entry fills. If the remainder of a partially filled order is canceled, it is unconfirmed whether OKX keeps the attached stop for the filled size. MochiPrep sends the optional exits only after it confirms that attached stop on OKX, or a replacement fixed stop covering the current position. Until you have checked the stop on OKX, do not rely on it for a partially filled position. TP plus trailing without SL also defers trailing. A trailing-only entry remains attached, subject to the account's stop-loss requirement. The trailing stop starts tracking only when that separate order reaches OKX; it is not atomic with entry and cannot recover earlier price extremes. A rejection leaves the fixed stop untouched and is shown on the trailing order row. Unsent intent survives restart; once submission starts, it is resolved only by lookup and is never resent. A crash immediately before sending may therefore leave the trailing stop unplaced.

   Before sending, MochiPrep verifies the entry fills that still belong to the current isolated position. It allows a short window for the position, execution history, or fixed stop to appear. Where the fills settle nothing, the position can show it by itself: its last trade is the entry's last trade, it has not changed since, its size is exactly what the entry filled, and OKX lists no other order's fill between the entry's own. An entry that added to a position has only its fills to go by, and MochiPrep waits up to a minute for OKX to list all of them. Each deferred exit is sized to the entry fills verified in the current position. Executions from before a close are excluded. OKX fills do not state their margin mode, so an ordinary fill on the same pair from an order MochiPrep did not place (a cross-margin trade, or one made in the OKX app) leaves the entry unverified. MochiPrep then waits and cancels the deferred exit with its reason, rather than sizing it to part of the entry. An exit already waiting for evidence of a position adjustment is not cancelled by this: it stays pending, neither sent nor cancelled, until that evidence arrives. While a deferred exit shows as pending, check the position's orders on OKX rather than assume the exit is active. If MochiPrep cannot verify any remaining entry fills or confirm the fixed stop after a partial cancel, it cancels the deferred exit and shows the reason. If a fresh OKX quote dated strictly after the final entry fill shows that the activation price has been reached, OKX starts trailing from submission. If a fresh OKX quote, within the account's maximum quote age and dated strictly after the final entry fill, shows that take profit has been reached, MochiPrep sends a reduce-only market order for the verified quantity. A stale quote leaves the target pending. Simultaneous targets keep separate allocations when execution history confirms that the earlier reduction came from another verified target and the position remained open. The execution price can differ from the target. This lifecycle has fake-exchange regression coverage and still needs Demo verification. See the [OKX order contract](https://www.okx.com/docs-v5/en/#order-book-trading-trade-post-place-order) and [attached trailing changelog](https://www.okx.com/docs-v5/log_en/#2026-04-13).
   Any exit given up while its position is open is also told as an alert (**Settings > Notifications**).
   OKX stamps some positions a millisecond after the fill that changed them, which MochiPrep reads as the same change. A position adjustment can advance its update time without a trade. An otherwise attributable deferred exit stays pending when the adjustment is unexplained. If the same position, trade and quantity were already verified in the session, the adjustment alone does not block the exit.
4. **Cancelling trailing stops.** If OKX refuses to cancel a trailing stop after its position closed, new positions on that pair stay refused until you cancel it in the OKX app.
5. **Reduce-only stops after a close.** It is not confirmed what OKX does with reduce-only stops once their position closes. MochiPrep cancels its own after the cleanup wait, and never touches External ones.
6. **Which price is tracked.** It is not confirmed whether OKX trails the last, mark or index price. MochiPrep shows the trigger price that OKX reports, once the activation price, if there is one, must have been reached for it.
7. **Fixed size.** Protection orders are sent with the position size at the time they were placed. If you add to the position in the OKX app, MochiPrep's stop covers only the original size until the protection is changed again.
8. **Stop size with stacked entries.** When two entries fill into one position, it is not confirmed how OKX reports each attached stop's size. MochiPrep keeps every entry's stop until a stop sized to the whole position replaces them.
9. **Extra full-position stop.** It is not confirmed whether OKX accepts one more stop sized to the whole position beside the per-entry stops. If it refuses, the per-entry stops stay in force.
10. **Oversized stop at trigger.** It is not confirmed whether OKX trims or rejects a triggered reduce-only stop that is larger than the remaining position. If it rejects, part of the position may stay open after its stop triggers.
11. **Net-mode fill classification.** The OKX fills endpoint documents two ways to type a fill, and not which one a one-way (net mode) account gets: `1` bought and `2` sold, or `3` to `6` for opening or closing a long or a short. MochiPrep reads both. For `1` and `2` it uses the side and size of the position to tell an entry from an exit. Versions before 2026-12-25 read only `3` to `6`. On a real account they cancelled every take profit and trailing stop that waited for its entry, and left the fixed stop in force. That OKX sends `1` and `2` there is concluded from those cancellations, not read from OKX's answer. If a deferred exit is still cancelled with "entry position lifetime cannot be confirmed (fill type …)", the reason names the type OKX sent. [OKX fills endpoint](https://www.okx.com/docs-v5/en/#order-book-trading-trade-get-transaction-details-last-3-days)
12. **How soon OKX lists a fill.** OKX does not say how long the fills endpoint may take to show a new fill. On a real account it usually took about half a second, and now and then, it seems, more than ten seconds. That is concluded from which entries lost their take profit and trailing stops, not read from OKX's answer. Versions before 2026-12-27 cancelled those exits after ten seconds and left the fixed stop in force. If one is still cancelled with "did not list all of the entry's fills in time", the entry had added to a position and OKX took longer than a minute.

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
5. **Closed positions on the History page.** The size (`openMaxPos`) is read as contracts, as on an open position, and a negative `fundingFee` as funding paid. OKX's documentation states neither. The net result is OKX's own `realizedPnl`, which also takes off a liquidation penalty that the page has no column for.
6. **The alert of a close.** It takes the history record with the position's own posId and open time once its `type` says the position is finished (`2`, `3` or `6`). It is not confirmed how soon OKX writes that record; MochiPrep looks for about 20 seconds.

### Trading pairs

Pairs you add in **Settings** trade on OKX like the built-in ones. Orders are sent in contracts, and contract sizes vary widely: a BTC contract is 0.01 BTC, and a PEPE contract is 10,000,000 PEPE. One contract can be larger than a small order, and each pair has its own minimum size.

Specifications are read from OKX when you add a pair, and checked again every time you connect. If they have changed, connecting stops. Prices are rounded to the pair's tick size before they are sent. Check the first order on any new pair on OKX, and remember that small coins move faster and have thinner order books than BTC.

Stock, ETF and commodity contracts (OKX `instCategory` 3 and 4) can be added too. Their orders have run only against the fake OKX: check the first one on OKX itself. While a stock's home exchange is closed, the contract's price is set by OKX's own trading and can jump when that exchange opens.

### Restarts

By default, OKX keys are held only in memory. After a restart, the account stays listed but is disconnected and disarmed, and its agents are paused. Your positions and stop losses remain on OKX. Reconnect in **Settings** with a key of that same account, then arm again.

With a master password set, you can tick **Save encrypted with my master password** when you connect. The key is then stored encrypted, and it reconnects when you unlock after a restart. Reconnecting runs every check a manual connect does. A real account always comes back **disarmed**, so you must arm it again yourself. Disconnecting an account, or turning off the master password, deletes the saved key.

### Limits

- Balances and positions come from OKX and refresh every 5 seconds, or within about a second when the private stream reports a change (see Sync above). MochiPrep keeps no ledger for exchange accounts.
- You can change protection from MochiPrep. Anything you place on OKX yourself is shown as External and is never touched.
- A stop or take profit that fills on OKX appears as a position change, not as a fill in MochiPrep's history, so it has no chart marker.
- Daily loss is measured from the first equity snapshot of each UTC day, and it includes deposits and withdrawals made that day.
- Order status is checked by polling, not streamed.

### Plugin-specific items not verified yet

These were added when OKX became a plugin. They have the same status as the OKX list above.

1. **The OKX plugin on a real account.** The owner tried the OKX plugin on a real account on 2026-12-06 and found no problems. Which points of this appendix that trial exercised was not recorded, so each one stays unconfirmed until it is checked on its own.
2. **The plugin catalog and automatic install.** Release v0.2.0 published `plugins.json`, and its OKX plugin was installed from it on one Windows x64 machine. The other five targets have not been checked.
3. **Release signing and upload.** The release workflow signed and uploaded the plugins for all six targets in v0.2.0.
4. **The private stream.** The plugin logs in to `wss://ws.okx.com:8443/ws/v5/private` (Demo: `wss://wspap.okx.com:8443/ws/v5/private`) with a signature over the timestamp, `GET` and `/users/self/verify`, and subscribes to `orders` and `positions` for swaps and to `account`. Neither host nor the login has been tried. If either is wrong, the account only stays on its 5-second sync.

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
- **Closed positions on the History page** are Bybit's closed-PnL records, one row per closing order, so a position closed in three parts is three rows. The size is what that order closed. Bybit does not report the funding, and its closed PnL appears to include it, so the funding and the gross PnL show a dash. Only the last 7 days are read when an account is first connected; later closes are kept as they are read, and closes more than 7 days before MochiPrep next runs are missed.
- **Realized PnL per order** comes from Bybit's closed-PnL records, matched by order id and added up with the fees. It is empty until Bybit has written that record.
- **Paper and replay accounts use the exchange they were made on.** One made on Bybit trades Bybit's prices and contracts, without a key; on the replay, the Bybit pairs chosen in the replay data, downloaded from Bybit's public kline endpoint. A Bybit account trades live only. Its quotes, candles and instruments come from Bybit's public feed, which needs no key and is the same for Demo and real accounts.
- **The plugin runs only while needed.** The Bybit plugin starts when a Bybit account connects (or reconnects after you unlock, or when you install the plugin while such an account exists), and stops one minute after its last account session closes and no Bybit quote is in use. A live paper account made on Bybit keeps it running, without any key. The OKX plugin keeps running as before.
- **Pairs.** A pair Bybit does not list cannot be chosen for a Bybit agent. An existing agent skips it, with the reason recorded.

### Limits

- Balances and positions come from Bybit and refresh as on OKX: every 5 seconds, or sooner when the private stream reports a change.
- Looking up an attached stop leg reads the pair's order history (up to 7 days) page by page, from the newest, up to 20 pages. On a very busy pair the leg can lie past that, and its lookup then answers "unknown" until it is listed again. Nothing is cancelled or resent while it is unknown, but the account's sync reports an error and its agents pause. The lookup is not bounded by the entry's time, because the core does not send that time to the plugin.
- Bybit keeps a cancelled or rejected order that never filled for only 24 hours. A lookup of an older one reads "does not exist". That is safe, because such an order never filled, but the record cannot then be told apart from an order that was never sent.
- Closing and reducing positions, protection changes, restarts and saved keys behave as in the OKX appendix, apart from the differences above.

### Stock and commodity pairs

Bybit's `symbolType` names stock, ETF and commodity contracts, which can be added; forex is left out. If Bybit asks for an agreement before trading them, sign it on Bybit yourself: MochiPrep never does. These orders have never run against Bybit Demo Trading or a real account.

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
13. **Closed PnL.** We assume the end time is inclusive, that a closed-PnL row carries the order id of the closing order, and that a row appears within 7 days of the order's creation time. We assume `closedPnl` is net of fees, and it is unknown whether it includes funding. Realized PnL per order is built as `closedPnl` plus the open fee plus the close fee, which assumes OKX's gross meaning of order PnL. Check against a closed trade on Bybit's own page. On the History page we also read a row's `side` as the closing order's, so `Sell` closed a long, which Bybit's own example agrees with but its text does not say; `closedSize` as coins; and `execType` `BustTrade` as a liquidation. The alert of a close adds up the rows on the closed side updated more than 1 second after the position's last `updatedTime`, and uses them only when their sizes are together exactly what the position held and the fills since show nothing added and no more closed. It is unconfirmed how soon Bybit writes a row, and that the row of an earlier part is not stamped later than that second.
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
27. **The plugin catalog and release signing.** The Bybit plugin is built, signed and listed in `plugins.json` by the release process, which first ran for v0.2.0, but MochiPrep has never downloaded or installed the Bybit plugin from a release.
28. **Main account uid.** MochiPrep reads a sub-account's main account from Bybit's `parentUid`, and assumes `parentUid` is `"0"` on a main account. This has been tested only against the fake Bybit.
29. **The private stream.** The plugin authenticates on `wss://stream.bybit.com/v5/private` (Demo: `wss://stream-demo.bybit.com/v5/private`) with a signature over `GET/realtime` and an expiry 10 seconds ahead, and subscribes to `order`, `execution`, `position` and `wallet`. None of this has been tried. If it is wrong, the account only stays on its 5-second sync.

---

## Appendix: Binance

> **DYOR: do your own research.** MochiPrep is not financial advice. AI output can be wrong, and you are responsible for your own trades.

> **Status: never run against Binance Demo Trading or a real Binance account.** The Binance plugin has only been run against a simulated Binance that MochiPrep's own tests provide. No order has ever reached Binance. Real money can be lost, including through a bug in this software, and AI decisions can be wrong. You are responsible for every order.

Binance USDⓈ-M perpetuals work like OKX in MochiPrep: the same account limits, arming, stop-loss requirement, sync, unknown-outcome rule and Stop All apply, as listed in [How orders are protected](#how-orders-are-protected). Only the differences are described here. The largest one is that **Binance cannot hold a stop on an order before it fills**, so each fill is briefly unprotected (see [The stop after the fill](#the-stop-after-the-fill)).

### Before your first real order

Go through these steps in order, and stop at the first surprise.

1. In Settings > Exchanges, press **Install** for the Binance plugin. It is not installed automatically.
2. In Binance, set the USDⓈ-M futures account to **one-way** position mode. Hedge mode is refused.
3. Set it to **Single-Asset Mode**. Multi-Assets Mode forces cross margin, and is refused.
4. Use a classic USDⓈ-M futures account. A **Portfolio Margin** account is refused.
5. You do not need to set isolated margin yourself: MochiPrep sets each pair to **isolated** when it sets that pair's leverage, before an entry. A pair still in cross margin with a position or open orders cannot be switched, and entries on it are refused until that position and those orders are gone.
6. Create a **Demo** API key at [demo.binance.com](https://demo.binance.com): an **HMAC** key with **Futures** enabled and **Withdrawals off**, and if you can, no transfer permission. Restrict it to your IP address if you can. [How to get API keys](API_KEYS.md#binance) has the permissions MochiPrep needs.
7. In **Settings**, connect the account with the Demo environment. Then follow steps 4 to 6 of the [OKX list](#before-your-first-real-order) on Binance: a market order with a stop loss, closing it, a limit order and a cancel, one agent run, and stopping MochiPrep while a position is open. Watch the account row after each fill: see [The stop after the fill](#the-stop-after-the-fill).
8. Only then create a real key, again HMAC with Futures only, and start with small limits.

A key that can withdraw is always refused. A key without Futures enabled cannot trade and is refused. A key with a transfer permission (internal or universal transfer) connects, with the warning "This key can transfer funds out of this account."

Binance Demo may have no endpoint that reports a key's permissions. A Demo key whose permissions Binance cannot report connects with the warning "Binance Demo cannot report this key's permissions. Demo funds are not real." A real (Live) key whose permissions Binance does not report is refused: "Binance did not report this key's permissions. MochiPrep connects a live key only when it can check that the key cannot withdraw."

### The stop after the fill

OKX and Bybit hold an entry's stop loss from its first fill, because the stop is sent with the entry. Binance cannot attach a stop to an order that has not filled. MochiPrep therefore sends the entry alone and places the stop loss once the entry has filled. **Between a fill and its stop, that part of the position has no stop on the exchange.** The owner accepted this gap and chose to disclose it rather than refuse limit entries.

- **A market entry** gets its stop in the same submit, as soon as MochiPrep sees the fill: the gap is one round trip to Binance.
- **A limit entry** gets a stop for each part that filled, at the next sync that sees the fill (syncs run every 5 seconds, or within about a second when the user-data stream reports the fill). Each fill gets its own stop, sized to that fill; sync then merges them as it does on OKX.
- **The stop goes first.** The take profit and trailing stop are sent once the entry is done (filled, or cancelled after a partial fill) and each fill's stop has been sent. Until then the web shows them as "Waiting for the stop". A stop that was sent but failed does not hold them back: it shows as an unprotected fill, a separate warning on the account row (below).
- **A stop whose trigger is already crossed** when it is sent (Binance refuses it as "would immediately trigger") is not dropped. A fresh quote then decides: if the price is past the stop, that fill is closed with a reduce-only market order sized to it; otherwise the stop is placed again. A stop waiting for that quote is dropped, even while no fresh quote arrives, once a sync has seen its position turned to the other side, or two syncs in a row, both after the stop was written, have seen it gone, the second at least 10 seconds after the first (a position list can lag behind a fill, so one empty list does not drop it). A sync that read the positions and then failed counts too: a position seen gone and then back on the same side may be another one. A sync that sees the position held starts the count again.
- **A fill left without a working stop** (its stop was refused, never arrived, was refused as crossed and still waits for a fresh quote to decide, or was cancelled on the exchange) shows on the account row in Settings: "{pair} {side} has no working stop on the exchange yet. Close it or set a stop.", followed by the reason. Agents on that pair are told the same in their context, and asked to close the position or protect it with a stop. It clears when the position closes or a later stop covers the whole position. A stop placed again for a fill whose stop never arrived (below) clears it only when that stop, with any other live stop, covers the whole position. The warning appears in the web right after the submit or at the next sync.
- **After a restart** these records are rebuilt from every stored fill stop written since that pair's position last closed, however old.

MochiPrep never resends a stop after an unknown outcome here either: the stop is looked up, as every order is. There is one exception, which the owner approved on 2026-12-04. When a fill's stop that MochiPrep sent in this session is looked up twice by its id, and Binance answers both times that it does not exist, the second time at least 65 seconds (the 5-second receive window plus a minute) after the first, the stop is placed once more under a new id. By then Binance can no longer accept the first request, so the two stops cannot both be in force, provided Binance's lookup shows a stop it accepted within those 65 seconds (item 11 below, not yet confirmed); if it does not, both could be. This happens at most once for each fill. A lookup that failed or went unanswered is no evidence that the stop is missing: it counts as neither answer and lets nothing be placed on that pass, but a later lookup that does answer can still complete the two. It never happens for a stop sent before a restart or reconnect, nor once a sync has seen that position on the other side since the stop was written, or seen it gone 10 seconds or more after the stop was written (positions are only seen on syncs and in one read just before the stop is placed, so a close and reopen between two reads is not seen; see below), nor once you have changed or removed the position's stop since then, counted from when the change is sent, whatever its answer (removing a stop that waits to be placed again takes arming, as removing one in force does, and the removal is kept across a restart). It is placed while the account is disarmed too, since it only protects a position you already hold. It waits while a stop over the whole position, placed since, guards at least the position just read. If the second stop never arrives either, the fill stays reported as unprotected. The Binance plugin declares this exception with the `replaces_lost_stops` capability; no other exchange places a stop again.

### What differs from OKX

- **Trailing stops are by ratio only.** A Binance trailing stop is a callback rate in percent: MochiPrep sends your ratio times 100 (0.015 becomes 1.5), and refuses a rate outside 0.1% to 20%, the range Binance documents, before sending. A trailing stop by price distance (spread) is refused on a Binance account, whether you enter it or an agent proposes it, and agents on a Binance account are told to trail by ratio only. The trailing control in the web offers ratio only on Binance.
- **Isolated margin is set per pair**, at leverage time, as described in step 5 above. A pair held in cross margin blocks entries on it until that pair's position and open orders are gone (Binance `-4048`, `-4047`). Exits stay possible.
- **No closed-position history.** Binance keeps no record that rebuilds a closed position's lifetime, so the Arena's Binance view shows open positions only, as Bybit's does. The Closed positions tab of the History page says so and points to the fills. A Binance agent's result counts only what is on its open position; the realized profit of a position that has fully closed drops out of it. Read closed results on Binance itself. The alert of a close is the exception: it adds up `realizedPnl` of the closing fills, which is before fees and funding, and shows the closing fee when it was paid in USDT.
- **HMAC keys only.** Ed25519 and RSA keys are not supported yet.
- **Leverage brackets.** Binance publishes a pair's maximum leverage and maintenance margin rate only per account, through a signed read (`leverageBracket`). MochiPrep reads them at each connect and each unlock, keeps them in memory for Demo and real accounts, and uses the first bracket. The last ones read are also saved, for paper accounts only. Until a pair's bracket is read it is not tradable: it shows as "Binance has not reported {pair}'s leverage brackets yet. Reconnect a Binance account to read them.", and an agent on it skips it, with the reason recorded. Exits on such a pair stay possible. A pair added after the connect stays in that state until the next connect or unlock. Brackets are kept per environment, because Demo and real brackets can differ: a Demo read never makes a pair tradable for a real-money account, and the reverse also holds; orders are checked against the brackets of the account's own environment. A real-money account on a pair only a Demo connect read is refused with "Binance has not reported {pair}'s leverage brackets for real-money accounts yet. Reconnect a real-money Binance account to read them." (and the Demo wording for a Demo account), while exits stay possible. Within one environment, several accounts keep the stricter value of each (the lower leverage, the higher margin rate). The pair list in the web, and an agent's sizing, still use the stricter of both environments, so a Demo read can lower the leverage a real-money agent sizes with, never raise it. A connect that is refused after the contract check still adds the brackets it read, since they are Binance's limits for that key's account and only ever tighten. A pair added after one account connected is completed by another Binance account's connect or unlock in the same environment, so the first account may trade it on a bracket it never read itself. Binance refuses leverage above an account's own limit (`-4028`), so such an order is refused rather than sent with too much leverage. The local pre-trade check only requires that a bracket was read; it is the agent's risk limits (capped by the pair's reported leverage) and Binance itself that bound an order's leverage. If Binance loosens a bracket, MochiPrep picks it up only after a restart.
- **Account requirements.** One-way mode, Single-Asset Mode and a classic (not Portfolio Margin) futures account are all required. If one is missing, connecting stops with a text that says which setting to change.
- **Quantities are in the coin.** Binance orders are sized in the base coin, not in contracts. Specifications (tick size, step size, minimum quantity) come from Binance's public instrument list, and the contract size in MochiPrep's records for Binance is 1.
- **Paper and replay accounts use the exchange they were made on.** One made on Binance trades Binance's prices (on the replay, the Binance pairs chosen in the replay data, downloaded from Binance's public kline endpoint), without a key, but opens a position on a pair only after a connected Binance account has reported that pair's leverage brackets. The last ones read are kept for paper accounts; a Demo or real account still trades only on brackets read in its own environment since the start. A Binance account trades live only. Its quotes, candles and instruments come from Binance's public feed (`fstream.binance.com` and `fapi.binance.com`), which needs no key and is the same for Demo and real accounts.
- **The plugin runs only while needed.** The Binance plugin starts when a Binance account connects (or reconnects after you unlock, or when you install the plugin while such an account exists), and stops one minute after its last account session closes and no Binance quote is in use. A live paper account made on Binance keeps it running, without any key.

### Limits

- Balances and positions come from Binance and refresh as on OKX: every 5 seconds, or sooner when the user-data stream reports a change.
- Every signed request carries a 5-second receive window (`recvWindow=5000`), with timestamps corrected by Binance's server time read when a session opens.
- Fills are read per pair, in windows of at most 7 days, and Binance keeps them for 3 months. The account history reads every pair the session has used.
- Binance does not find a cancelled or expired order that never filled after 3 days, nor any order after 90 days. A late lookup of such an order reads "does not exist". That is safe only for the 3-day case, because such an order never filled. After 90 days Binance forgets every order, filled or not, so a lookup that old cannot show whether the order filled; MochiPrep never resends an order, so this only limits what a very late lookup can prove.
- Binance allows 200 conditional orders across all pairs of an account.
- Binance reports no position identity. A position closed and reopened on the same side between two syncs (5 seconds apart, or about one with the stream), or while MochiPrep is not running, looks like the same position, and a late stop or a crossed stop's exit can then apply to the new one. Both are reduce-only, so they can only reduce it.
- Closing and reducing positions, protection changes, restarts and saved keys behave as in the OKX appendix, apart from the differences above.

### Stock and commodity pairs

Binance lists stock and commodity contracts as `TRADIFI_PERPETUAL`. It refuses their orders (`-4411`) until you have signed its TradFi agreement on Binance. MochiPrep never signs it: the refusal says to sign it there. Pre-market contracts (`PREMARKET`, such as Binance's `ANTHROPICUSDT` on 2026-12-17) and forex are left out. These orders have never run against Binance Demo Trading or a real account.

### Not yet confirmed against Binance

**Binance has never been run against Binance Demo or a real account.** The owner's recommended check before trusting real money is to go through each item below on a Demo account. Wherever Binance answers differently, the plugin's translation is wrong and an order could be misread. Every value in the simulated Binance that is not in Binance's documentation was chosen by us, and is listed here.

**Keys and account**

1. **Demo permission and account endpoints.** We assume Demo answers `/sapi/v1/account/apiRestrictions` and `/sapi/v1/account/info` with HTTP 404, which reads as "permissions cannot be reported" (and, on Demo, as no Portfolio Margin). The account uid on Demo, as on live, comes from `/api/v3/account` on the spot host (`demo-api.binance.com`); a failed uid read refuses the key. Check what Demo answers for each.
2. **Portfolio Margin.** `isPortfolioMarginRetailEnabled` is read strictly: a missing or unreadable field refuses the connect rather than reading as false. Check that Binance always sends it.
3. **Margin type.** We read `-4046` ("No need to change margin type") as already isolated, and `-4047` (open orders) and `-4048` (a position) as refusals that block the entry. Check that these are the codes Binance answers in each case.
4. **Permission fields.** Withdraw is `enableWithdrawals`, trade is `enableFutures`, and transfer is `enableInternalTransfer` or `permitsUniversalTransfer`. Check them against a real key.

**Orders and stops**

5. **The stop after the fill**, as described above. Check on Demo how long the gap lasts for a market and a limit entry, and that each fill's stop appears, sized to its fill.
6. **A stop whose trigger already passed.** We assume Binance refuses it with `-2021` ("Order would immediately trigger") or `-4142`, and read both as "would fire now". On a fill's stop, a fresh quote then decides between a reduce-only close of that fill and placing the stop again, as above. The stop is placed again under the same `clientAlgoId` (only a stop Binance never received at all gets a new one, as described above), which assumes Binance keeps no record of an id it refused; if Binance answered `-4116` (duplicate) instead, the stop would not be placed and the fill would show as unprotected. "A fresh quote" compares Binance's event time with this machine's clock, so clock skew shifts it: the decision stays guarded either way (a close is reduce-only, and a stop placed again while still crossed is refused again and reported), but it may wait longer or use a quote from just before the refusal. Check on Demo that Binance never fires such an order at once instead, and how it answers the re-placed id.
7. **Callback rate precision.** Binance documents a callback rate from 0.1 to 20, but not the precision it accepts. MochiPrep sends any rate in that range with the precision of your ratio. Check what Binance refuses.
8. **Unknown outcomes.** A timeout after the request was written, an HTTP 5xx or 408, `-1007`, `-1006`, `-1000` or `-1001`, or an unreadable answer is treated as unknown, and the order is looked up, never resent (the one exception, a fill's stop Binance never received, is item 11). On a write, HTTP 429 and 418 and `-1008` are treated the same way. Check that Binance has no other answer for "accepted, result unclear".
9. **Not found.** `-2013` on a lookup and `-2011` on a cancel are read as "does not exist"; `-4046` on a margin type change as "already isolated". Check each. A fill's stop that two such lookups find does not exist is placed again under a new id (item 11), so this reading decides whether a stop can be placed twice.
10. **Error codes and shapes the simulated Binance invents.** It names a triggered algo's order by the client id `algo-<algoId>`, which Binance does not document, and answers `-4044` (callback rate out of range), `-4004` and `-4005` (a quantity below the minimum or above the maximum of the lot filter for the order type), `-1127` (a window longer than 7 days), `-1128` (parameters that cannot be combined), and closes positions by ADL with the client id `adl_autoclose`. Check what Binance itself answers.
11. **A stop Binance never received.** Binance answers a lookup of an algo it never received with does-not-exist, and an algo it accepted is visible to that lookup within 65 seconds; otherwise the stop could be placed twice.

**Fills, ids and history**

12. **Liquidation and ADL ids.** A fill whose order's client id starts with `autoclose-` (liquidation) or `adl_autoclose` (auto-deleveraging) is read as a system fill, and its trade id is the negative of Binance's, as OKX's system fills are. Check both prefixes, the ADL one above all, which we found in no Binance document.
13. **Fill type.** Binance has no closed size per fill. We infer it: a fill of a reduce-only order is closing; a fill of MochiPrep's own other order is opening only when its realized PnL is exactly 0. Any other fill has no type, which reads as no evidence either way. Check this against real fills, including a fill that flips a position.
14. **Position trade id.** We assume a position's `updateTime` equals the time of the trade that last changed it; the position's trade-id cache depends on it. If Binance moves it for other reasons, the id is only read again, never kept wrong. The balance likewise assumes the USDT row's `updateTime` in `/fapi/v3/balance` is the wallet's last change: a balance is reported only when the wallet's value and that time are the same before and after the positions read. A missing or unreadable time makes the balance unknown, and so would Binance answering the current time there instead. Two settlements that offset each other within the same millisecond, on either side of the positions read, would still pass as one snapshot. Check that the time stays put while nothing settles.
15. **Trade visibility.** Binance does not say how soon a fill shows in `userTrades`. The session caches only trade windows that ended more than 10 minutes ago, and drops the cache after 30 minutes, or as soon as an order's filled quantity or a position shows an older fill the cache does not hold. A fill that appears later than 10 minutes may be missing from the account history until then. An order whose trades still do not add up to its filled quantity after three reads is reported as unknown, and read again on the next sync. Check how long Binance takes. The alert of a close adds up the closing fills made more than 1 second after the position's last `updateTime`, and uses them only when their quantities are together exactly what the position held; it looks for about 20 seconds.
16. **The 7-day window edge.** Fills are read in `userTrades` windows whose end is exactly 7 days after their start, with both ends read as inclusive. We assume Binance accepts that edge and does not refuse it as longer than 7 days. Check it.
17. **BNB fees.** When fees are paid in BNB, the order's fee is left out rather than added across assets, so the fee shown leaves it out. Check how a BNB fee appears.

**Hosts and the public feed**

18. **Demo endpoints and prices.** The plugin trades on `https://demo-fapi.binance.com` for Demo and `https://fapi.binance.com` for a real account. Public data for both is the real exchange's (`wss://fstream.binance.com` and `https://fapi.binance.com`). Check that Demo prices match the real market closely enough for the stale-price check.
19. **Keep-alive.** The public feed sends `LIST_SUBSCRIPTIONS` as its keep-alive, and counts only data messages (those carrying a `stream`) as a sign of life; the answer to `LIST_SUBSCRIPTIONS` does not count. Check that Binance does not close a connection that only sends it.

**The plugin**

20. **The Binance plugin on Demo or a real account.** It has only been run against its in-process fake, which we wrote from Binance's documentation and Binance's own connector types. Every ruling marked UNCONFIRMED in the phase 3 plan is on this list. This is the main thing the list above cannot cover.
21. **The plugin catalog and release signing.** The Binance plugin is built, signed and listed in `plugins.json` by the release process, which first ran for v0.2.0, but MochiPrep has never downloaded or installed the Binance plugin from a release.
22. **The user-data stream.** The plugin asks `POST /fapi/v1/listenKey` for a listen key (sent with the API key header only), opens `wss://fstream.binance.com/private/ws/<key>`, the route Binance documents since it retired the old `/ws/<key>` paths on 2026-04-23, extends the key every 30 minutes with `PUT /fapi/v1/listenKey`, redials with a fresh key on `listenKeyExpired` or when the extended key is not the socket's, and counts `ACCOUNT_UPDATE`, `ORDER_TRADE_UPDATE` and `TRADE_LITE` as changes. Binance documents no Demo stream host: the plugin uses `wss://fstream.binancefuture.com/private/ws/<key>`, a guess, and also assumes the Demo REST host issues keys for it. Check both on Demo, and check that the live route delivers account events without an `events` filter. If any of this is wrong, the account only stays on its 5-second sync.
