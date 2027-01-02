# Staged trailing stop

**Status:** approved by the owner on 2026-12-22, with stages by hand in the position's protection
dialog added at that point. Built for paper (phase 1) and OKX (phase 2).

**Changed on 2026-12-23:** the owner opened stages to real-money OKX accounts before the checks in
"Check on OKX Demo before real money" were done, knowing that nothing has run on OKX itself. The
checks stay open. The web app and the guide say so wherever real money can use stages.

**Why:** the owner exits by trailing stops, not by a fixed stop and target. A wide trailing stop on
the whole position stands in for the stop loss. Once it has moved up to a small profit, a tighter
one is added on half the position. At the price they expect to reach, a much tighter one on the
whole position stands in for the take profit. MochiPrep holds one trailing stop per position, so
an agent cannot trade this way.

**Goal:** an agent can open a position with all its stages resting on the exchange, so no stage
waits for the agent's next cycle. The number of stages is not fixed: the owner sets it, or lets the
agent choose up to a limit. The owner can also set the stages by hand on an open position.

**Not goals:** better entries or a promise of profit; more than five stages; stages on Bybit or
Binance; setting stages in the order ticket, before a position exists.

## The stages

A position has 1 to 5 stages. Each has a size (a percentage of the filled position), a callback and
a start. These rules hold for any number an agent asks for (see "By hand" for the owner's own):

- Stage 1 is always 100% and starts at once. It is what stands in for the stop loss.
- Every later stage has a smaller callback than the one before and starts further into profit.
- No later stage starts before stage 1's trigger has reached a small profit.
- Later stages may be 10% to 100%. A 100% stage ends the position, so only the last may be 100%.

The owner's own way is three stages, and the examples below use it:

| Stage | Size | Starts | Callback | Stands in for |
|---|---|---|---|---|
| 1 wide | 100% | at once | widest | the stop loss |
| 2 middle | 50% | when stage 1's trigger has reached a small profit | middle | |
| 3 tight | 100% | at the target price | tightest | the take profit |

A fixed stop loss stays on the exchange just outside stage 1. It should not fire while stage 1
works. It is there for when stage 1 does not: on OKX the fixed stop goes with the entry, while
trailing stops are sent after the fill, and that later order can be late or refused.

Example, long from 100 with callbacks 2, 1.2 and 0.5, a target of 105 and a round-trip cost of 0.12
(fees and slippage). The fixed stop is 97.8 and stage 2 starts at 102.32. Results are per unit and
assume fills at the trigger:

| Highest price before it falls back | What closes it | After costs |
|---|---|---|
| 100 | stage 1, all at 98 | -2.12 |
| 102.32 | stage 2, half at 101.12; stage 1, half at 100.32 | +0.60 |
| 104 | stage 2, half at 102.8; stage 1, half at 102 | +2.28 |
| 105 | stage 3, all at 104.5 | +4.38 |

A gap through a trigger fills worse than this.

## Approaches

- **Chosen: all trailing stops resting at once, the later ones with an activation price.** The
  exchange runs them, so they work between agent cycles and while MochiPrep is closed. The cost is
  that the engine must learn to hold several trailing stops for one position.
- Not chosen: one trailing stop that the agent tightens. It needs almost no code, but the change
  waits for the next cycle (an hour in the owner's template), and closing half is impossible.
- Not chosen: MochiPrep watches the price and swaps the stop itself. It reacts faster than the
  agent, but nothing happens while the app is closed, and each swap risks a gap or an unknown
  outcome.

## Who decides what

- **The owner** turns it on per agent: "Staged trailing exit", off by default, also kept in
  templates. It cannot be on together with "Trail instead of take profit". They also set the
  number of stages, 1 to 5 (default 3), and choose one of:
  - **Exactly this many** (default): a decision with another number is refused.
  - **Up to this many**: the agent picks the number for each trade.
- **The model** gives each stage's callback and, for the later stages, the size and the start:
  either a price or `BREAKEVEN`. It gives no fixed stop and no take profit. The owner can ask for
  particular sizes or widths in the strategy notes, as with everything else there.
- **Code** works out the rest, so the model cannot get the arithmetic wrong:
  - Fixed stop: 1.1 times the stage 1 callback from the entry, rounded away from the entry.
  - The `BREAKEVEN` start: where stage 1's trigger equals the entry plus the round-trip cost plus a
    small profit, which is 10% of the stage 1 callback distance. For a long with a price-distance
    callback `C1` that is `entry + C1 + cost + 0.1 * C1`; a ratio callback `r` gives
    `(entry + cost + small profit) / (1 - r)`. Shorts mirror it. Rounded away from the entry.
  - Each stage's quantity: its percentage of the filled quantity, rounded down to the size step.

The 1.1 and the 10% are constants in the first version, not settings.

## Behaviour

- **Decision.** With the setting on, the reply may carry `trailingStages`: `{kind, stages}`, one
  `kind` (RATIO or SPREAD) for all, and `stages` a list of `{callback, sizePct, start}` in order.
  Stage 1 has `sizePct` 100 and `start` null. LONG and SHORT must have the key. With the setting
  off, the prompt stays byte for byte as it is now and a reply that carries the key is refused.
- **Risk checks for a new position**, each shown like the current ones:
  - the number of stages is the owner's number, or at most that, by the owner's choice;
  - each callback is within today's trailing limits, and the stages follow the rules above;
  - `stopLoss`, `takeProfit` and `trailingStop` are absent or null;
  - the exchange can hold stages.

  The fixed stop is worked out before the existing checks run. "Require a stop loss", the
  liquidation check and position sizing then apply to it unchanged. Because it sits 10% outside
  stage 1, sizing is slightly conservative.
- **After the fill.** A `BREAKEVEN` start is worked out again from the real average entry price. The
  fixed stop keeps the price sent with the entry. If slippage puts stage 1's first trigger outside
  the fixed stop, the fixed stop simply fires first.
- **Order of sending.** Fixed stop with the entry, then the stages in order. A stage that is refused
  is shown with its reason and is not sent again; the others are still sent. An unknown answer is
  resolved by lookup, never by resending.
- **A stage too small to place.** If a stage's quantity rounds below the minimum size, that stage is
  left out and the decision record says so. The others still apply, stage 1 always among them.
- **When a partial stage fills**, the others stay as they are. Replacing one would restart its
  tracking and could loosen it. They are reduce-only, so they should close only what is left (see
  "Check on OKX Demo").
- **When the position is closed**, the remaining stages and the fixed stop are cancelled by the
  existing cleanup, and new positions on that pair wait for it as they do today.
- **While the position is open**, the agent sees each stage's state: waiting, tracking with its
  trigger, filled, or refused. It may HOLD, CLOSE, or PROTECT with a tighter fixed stop. It cannot
  change or remove a stage in the first version.
- **By hand.** The protection dialog, opened by the position's pencil button, sets the stop loss, the
  take profit and the trailing stops together. The trailing part becomes a list of 1 to 5 rows, each
  with its callback, its size and its start: at once, at `BREAKEVEN`, or at a price.
  - It is the owner's own decision, so only what cannot work is refused: a callback outside today's
    limits, a start on the wrong side of the price, a size outside 10% to 100%. The agent's rules
    on order and size do not apply, and a take profit may be set together with stages.
  - With no stop loss and no 100% row that starts at once, the dialog warns that the position has no
    stop from the start. It does not block, as leaving the stop loss empty does not today.
  - Saving leaves the rows that did not change alone, so they keep the best price they tracked. A
    changed row starts tracking again from the current price, and the dialog says so.
  - One row that covers 100% is today's single trailing stop.
  - An agent leaves stages set by hand in place unless its own decision replaces the trailing stop.

## What changes in the code

- **`mochi-domain`:** a `TrailingStages` type, an optional field on `Protection`, `OrderRequest`,
  `PositionView` and the AI decision, and an optional `stagedTrailingExit`
  (`{count, exact}`) in `RiskSettings`. New fields are left out of the JSON when unset, so existing golden fixtures stay valid and are not regenerated.
- **`mochi-store`:** a migration adding a nullable `trailing_stage` (1 to 5) and
  `attached_trailing_stages` to `orders`. Existing rows read as before.
- **`mochi-core`:** one module for the derived prices, used by the risk engine, the paper engine and
  the exchange engine, so they cannot disagree. The paper engine tracks each stage's best price and
  closes `min(stage size, position)`; today every protection order closes the whole position.
- **`mochi-exchange`:** the main risk. `SymbolProtection` has one `trail` slot, and sync groups rows
  by leg: when the newest row covers the position, it cancels the older ones as replaced. The
  stages would therefore cancel each other. Grouping has to use the leg and the stage, and only an
  older row of the same stage may be replaced. The dialog's removal and the cleanup must still find
  every stage.
- **`mochi-plugin-protocol`:** a capability, `native_protection.trailing_stages`, default `false`.
  The algo requests themselves already carry a size, a callback and an activation price.
- **`mochi-ai`:** the reply key, its rules and the stage state, only when the setting is on.
- **Web:** the rows in the protection dialog, the switch in the agent form and templates, the stages on the position and in the
  decision details, all locale files.

## Check on OKX Demo before real money

Real money no longer waits for these (see the change of 2026-12-23 at the top); they are still to be
done. The owner enters the Demo keys.

1. OKX accepts five trailing stops plus a fixed stop on one position, together several times its
   size, and what limit it sets if not. A lower limit becomes the most stages allowed on OKX.
2. After a partial stage closes, the other stages and the fixed stop close only the rest and never
   open a position the other way.
3. OKX does not cancel or resize the remaining orders when the position shrinks, or if it does,
   MochiPrep shows it and the position keeps a stop.
4. A stage with an activation price starts tracking there, not from submission.
5. When two stages trigger at almost the same time, the total closed is the position and no more.

If check 1 or 2 fails, OKX support stops there and comes back to the owner with a new proposal.

## Delivery

1. **Paper:** types, derived prices, risk checks, paper engine, prompt, the protection dialog and the
   agent form. Usable on paper and replay accounts, so it can run beside the fixed-target and single-trailing templates.
2. **OKX:** the exchange engine against the fake exchange, then the Demo checks, then real money.

Each is its own PR to `dev`. Phase 2 starts only if the owner still wants it after seeing phase 1.

## Tests

- Derived prices for long and short, RATIO and SPREAD, with tick rounding; stage 1's trigger at the
  `BREAKEVEN` start is never below entry plus costs.
- One, three and five stages; exactly and up to; each risk check, refused and passed; both exit
  settings on; the setting off leaves the prompt and existing decisions unchanged.
- Paper: every row of the example table; a gap through several stages on one quote; a restart keeps
  each stage's best price; an odd size step; a stage too small to place; several partial
  stages in turn.
- OKX, fake exchange: the stages do not replace each other on sync; one refused or unanswered
  stage; a partial stage filled and then another; a partly filled entry; a restart between stages;
  closing by hand; replacing the set from the dialog; cleanup after the close.
- By hand: setting, editing one row while the others keep tracking, removing, and the warning.
- An exchange without the capability refuses the setting and is not offered the rows.

## Risks

- **More orders on real money.** Every stage can fail on its own, and more stages mean more to go
  wrong. The fixed stop is the backstop, so a change that weakens it is not acceptable in this work.
- **It does not create an edge.** In the owner's 130 agent trades, results before fees were about
  zero. Staging changes how wins and losses are spread; whether it helps has to be seen on paper.
- **Wide first callback.** For the same risk per trade a wider stop means a smaller position.

## Calls made here, for the owner to correct

- The owner sets how many stages; the model picks callbacks, sizes and starts for each trade. The
  owner does not set them as ATR multiples.
- At most five stages. More would split a small position into pieces below the minimum size.
- "Small profit" is costs plus 10% of the wide callback.
- Only the last stage may close 100%, apart from stage 1.
- By hand, the agent's order and size rules are not enforced; the dialog only warns about a missing
  stop.
