# Staged trailing stop

**Status:** draft for the owner's review. Nothing is built.

**Why:** the owner exits by trailing stops, not by a fixed stop and target. A wide trailing stop on
the whole position stands in for the stop loss. Once it has moved up to a small profit, a tighter
one is added on half the position. At the price they expect to reach, a much tighter one on the
whole position stands in for the take profit. MochiPrep holds one trailing stop per position, so
an agent cannot trade this way.

**Goal:** an agent can open a position with all three stages resting on the exchange, so no stage
waits for the agent's next cycle.

**Not goals:** better entries or a promise of profit; more than three stages; stages on Bybit or
Binance; setting stages by hand from the order ticket or the position dialog.

## The three stages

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

- **Chosen: three trailing stops resting at once, the later two with an activation price.** The
  exchange runs them, so they work between agent cycles and while MochiPrep is closed. The cost is
  that the engine must learn to hold several trailing stops for one position.
- Not chosen: one trailing stop that the agent tightens. It needs almost no code, but the change
  waits for the next cycle (an hour in the owner's template), and closing half is impossible.
- Not chosen: MochiPrep watches the price and swaps the stop itself. It reacts faster than the
  agent, but nothing happens while the app is closed, and each swap risks a gap or an unknown
  outcome.

## Who decides what

- **The owner** turns it on per agent: "Staged trailing exit", off by default, also kept in
  templates. It cannot be on together with "Trail instead of take profit".
- **The model** gives the three callbacks and the target price. It gives no fixed stop and no take
  profit.
- **Code** works out the rest, so the model cannot get the arithmetic wrong:
  - Fixed stop: 1.1 times the stage 1 callback from the entry, rounded away from the entry.
  - Stage 2 start: where stage 1's trigger equals the entry plus the round-trip cost plus a small
    profit, which is 10% of the stage 1 callback distance. For a long with a price-distance
    callback `C1` that is `entry + C1 + cost + 0.1 * C1`; a ratio callback `r` gives
    `(entry + cost + small profit) / (1 - r)`. Shorts mirror it. Rounded away from the entry.
  - Stage 2 size: half the filled quantity, rounded down to the size step.

The 1.1, the 10% and the 50% are constants in the first version, not settings.

## Behaviour

- **Decision.** With the setting on, the reply may carry `trailingStages`:
  `{kind, wide, middle, tight, target}`, one `kind` (RATIO or SPREAD) for all three. LONG and SHORT
  must have it. With the setting off, the prompt stays byte for byte as it is now and a reply that
  carries the key is refused.
- **Risk checks for a new position**, each shown like the current ones:
  - each callback is within today's trailing limits, and `wide > middle > tight`;
  - the target is beyond the stage 2 start, seen from the entry;
  - `stopLoss`, `takeProfit` and `trailingStop` are absent or null;
  - the exchange can hold stages.

  The fixed stop is worked out before the existing checks run. "Require a stop loss", the
  liquidation check and position sizing then apply to it unchanged. Because it sits 10% outside
  stage 1, sizing is slightly conservative.
- **After the fill.** Stage 2's start is worked out again from the real average entry price. The
  fixed stop keeps the price sent with the entry. If slippage puts stage 1's first trigger outside
  the fixed stop, the fixed stop simply fires first.
- **Order of sending.** Fixed stop with the entry, then stage 1, 2 and 3. A stage that is refused
  is shown with its reason and is not sent again; the others are still sent. An unknown answer is
  resolved by lookup, never by resending.
- **A position too small to halve.** If half rounds below the minimum size, stage 2 is left out and
  the decision record says so. Stages 1 and 3 still apply.
- **When stage 2 fills**, stages 1 and 3 stay as they are. Replacing one would restart its tracking
  and could loosen it. They are reduce-only, so they should close only what is left (see "Check on
  OKX Demo").
- **When the position is closed**, the remaining stages and the fixed stop are cancelled by the
  existing cleanup, and new positions on that pair wait for it as they do today.
- **While the position is open**, the agent sees each stage's state: waiting, tracking with its
  trigger, filled, or refused. It may HOLD, CLOSE, or PROTECT with a tighter fixed stop. It cannot
  change or remove a stage in the first version.
- **By hand.** The position shows the three stages. The dialog can replace the whole set with an
  ordinary stop, target or single trailing stop, new protection first as today. Closing works as
  today.

## What changes in the code

- **`mochi-domain`:** a `TrailingStages` type, an optional field on `Protection`, `OrderRequest`,
  `PositionView` and the AI decision, and `stagedTrailingExit` in `RiskSettings`. New fields are
  left out of the JSON when unset, so existing golden fixtures stay valid and are not regenerated.
- **`mochi-store`:** a migration adding a nullable `trailing_stage` (1, 2 or 3) and
  `attached_trailing_stages` to `orders`. Existing rows read as before.
- **`mochi-core`:** one module for the derived prices, used by the risk engine, the paper engine and
  the exchange engine, so they cannot disagree. The paper engine tracks each stage's best price and
  closes `min(stage size, position)`; today every protection order closes the whole position.
- **`mochi-exchange`:** the main risk. `SymbolProtection` has one `trail` slot, and sync groups rows
  by leg: when the newest row covers the position, it cancels the older ones as replaced. Three
  stages would therefore cancel each other. Grouping has to use the leg and the stage, and only an
  older row of the same stage may be replaced. The dialog's removal and the cleanup must still find
  every stage.
- **`mochi-plugin-protocol`:** a capability, `native_protection.trailing_stages`, default `false`.
  The algo requests themselves already carry a size, a callback and an activation price.
- **`mochi-ai`:** the reply key, its rules and the stage state, only when the setting is on.
- **Web:** the switch in the agent form and templates, the stages on the position and in the
  decision details, all locale files.

## Check on OKX Demo before real money

Until the owner has seen these on a Demo account, an account trading real money refuses the setting
with a clear reason. The owner enters the Demo keys.

1. OKX accepts three trailing stops plus a fixed stop on one position, 350% of its size in total.
2. After stage 2 closes half, stages 1 and 3 and the fixed stop close only the rest and never open
   a position the other way.
3. OKX does not cancel or resize the remaining orders when the position shrinks, or if it does,
   MochiPrep shows it and the position keeps a stop.
4. A stage with an activation price starts tracking there, not from submission.
5. When two stages trigger at almost the same time, the total closed is the position and no more.

If check 1 or 2 fails, OKX support stops there and comes back to the owner with a new proposal.

## Delivery

1. **Paper:** types, derived prices, risk checks, paper engine, prompt and web. Usable on paper and
   replay accounts, so it can run beside the fixed-target and single-trailing templates.
2. **OKX:** the exchange engine against the fake exchange, then the Demo checks, then real money.

Each is its own PR to `dev`. Phase 2 starts only if the owner still wants it after seeing phase 1.

## Tests

- Derived prices for long and short, RATIO and SPREAD, with tick rounding; stage 1's trigger at the
  stage 2 start is never below entry plus costs.
- Each risk check, refused and passed; both exit settings on; the setting off leaves the prompt
  and existing decisions unchanged.
- Paper: every row of the example table; a gap through several stages on one quote; a restart keeps
  each stage's best price; an odd size step; a position too small to halve.
- OKX, fake exchange: the three stages do not replace each other on sync; one refused or unanswered
  stage; stage 2 filled and then stage 1 or 3; a partly filled entry; a restart between stages;
  closing by hand; replacing the set from the dialog; cleanup after the close.
- An exchange without the capability refuses the setting.

## Risks

- **More orders on real money.** Every stage can fail on its own. The fixed stop is the backstop,
  so a change that weakens it is not acceptable in this work.
- **It does not create an edge.** In the owner's 130 agent trades, results before fees were about
  zero. Staging changes how wins and losses are spread; whether it helps has to be seen on paper.
- **Wide first callback.** For the same risk per trade a wider stop means a smaller position.

## Calls made here, for the owner to correct

- The model picks the callbacks and target; the owner does not set them as ATR multiples.
- "Small profit" is costs plus 10% of the wide callback.
- Stage 2 is always 50%.
- Agents only. Setting the stages by hand would be a later addition.
