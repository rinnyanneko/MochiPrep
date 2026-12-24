# Agents that choose their own pairs

Status: approved by the owner on 2026-12-24. The plugin request (phase 1) and the scan in the core
(phase 2) are built. AUTO is not in the app yet: its form, card and list entry are phase 3, so for now
only the API can turn it on. On Binance a scan chooses only among the pairs whose leverage limits a
connect has read, which are those on the owner's pair list or in use.

**Why:** the owner saw a post about agents that find their own coins, and wants that part in
MochiPrep. Today the owner picks up to ten pairs per agent and the model only decides whether to
trade those.

**Goal:** an agent set to **AUTO** looks over its exchange every few hours, picks the pairs that
suit its own strategy, and drops the ones that no longer do.

**Not goals:** trading anything the exchange plugin does not list; on-chain tokens; choosing the
strategy, the leverage or any risk limit; claiming that chosen pairs do better.

**Would make it a failure:** a position nobody manages after its pair is dropped; two agents on one
account in the same pair; an agent that trades weak pairs only to fill its slots.

## What the owner decided

1. The agent changes its pairs by itself. It does not only show a list to pick from.
2. Each agent scans for itself, by its own strategy (approach A below).
3. When a pick conflicts with another agent, take the next one.
4. When nothing suits, do not enter anything.
5. It is an **AUTO** option among the pairs in the agent form.

Everything else is a proposal. The ones worth checking are marked **(proposal)**.

## Approaches

- **A. Each agent scans for itself. Chosen by the owner.** Code filters the exchange down to a short
  list and the agent's own model picks from it by the agent's strategy. Costs one more model call
  per agent per scan.
- B. One shared scan per exchange. Cheaper with many agents, but one list for every strategy, and
  agents collide more often.
- C. Rules only, no model. Cheapest and predictable, but it cannot read the strategy text.

## A scan, step by step

A scan runs at the start of a scheduled cycle, or of **Run once**, when one is due. **Scan now**, in
a scan's detail, only scans: it runs steps 1 to 9 at once and sets the next scan from then. A position change,
an owner's message and **Analyze now** never scan. (A message uses the same trigger as **Run once**
today, so the code has to tell them apart.)

Only one scan or cycle runs per agent at a time, and an edit is refused meanwhile, as during a cycle.
Stopping or pausing the agent, or Stop All, during a scan throws its result away: the pairs stay.

1. **Cancel the agent's unfilled entries**, as every cycle already does. A pair whose entry cannot
   be cancelled counts as held in this scan.
2. **Count the free slots:** the agent's maximum minus the pairs it holds, which are those with a
   position and those with an entry order still open, whoever placed it. With none free, skip the
   scan until the next one is due.
3. **Read the whole market** in one request (see [The plugins](#the-plugins)).
4. **Filter in code.** A pair stays only if all of these hold:
   - it is crypto, live, and tradable on this account now (on Binance, its leverage limits are known);
   - it traded at least 10 million USDT in 24 hours **(proposal)**;
   - its bid/ask spread is at most 0.05% **(proposal)**;
   - it was listed at least 30 days ago; an unknown date counts as too new **(proposal)**;
   - it is not on the agent's exclusion list, nor a built-in OKX pair the owner removed. On the other
     exchanges a removed pair looks the same as one never added, so only the exclusion list counts;
   - it does not conflict (see [Conflicts](#conflicts)).
5. **Shorten to at most 25:** the 15 most traded, then the 10 of the rest with the widest 24-hour
   range **(proposal)**. The agent's current pairs that pass the filter are added if missing, so the
   model can keep them.
6. **Read candles** for each, in the agent's timeframe, and compute the indicators agents already
   get. A pair with fewer than 30 closed candles, or whose candles cannot be read, is left out. The
   scan fails when one of the agent's own pairs cannot be read, three pairs in a row cannot, or no
   pair has enough candles: that says something about the connection, not about the pairs.
7. **Ask the agent's model once.** It gets the strategy, the list as numbers, which pairs it trades
   and holds now, and the free slots. It answers with a ranked list, best first, up to the maximum
   plus five spares, and a short reason for each. It is told that an empty list is a correct answer,
   that it must not fill slots with weak pairs, and to keep a current pair unless another is clearly
   better.
8. **Parse strictly.** Anything but the one expected shape fails the scan. A symbol that was not on
   the list, or appears twice, is skipped and recorded.
9. **Apply.** Held pairs stay. Then walk the ranked list, checking each pair for conflicts again,
   since another agent may have taken it during the call. Checking and saving are one step of the
   runtime, so two scans cannot take the same pair. Take the next one on a conflict, and stop
   at the maximum. If the list runs out, the agent has fewer pairs.
10. **Go on with the normal cycle** on the pairs it has now.

The scan never places an order. Entries still come only from the agent cycle, through the strict
parser and the risk engine.

On 2026-12-24 the filter in step 4 left 33 pairs on OKX, 28 on Bybit and 77 on Binance, measured
from their public data before conflicts and exclusions. A pre-holiday day may be quieter than usual.

## Nothing suitable

The model may return an empty list, or no pair may pass the filter (then no model call is made). The
agent drops every pair it does not hold. With no pairs left it makes no model calls, opens nothing,
and waits for the next scan. The scan's entry says **No suitable pairs**, and the card's usual
"next" time is the next scan. It is not an error and does not count toward the three failed cycles that pause an agent. **Run once**, **Analyze
now** and a message, from the web or a chat, answer that the agent has no pairs now, and a message is
not kept for later.

## Dropped while still held

A held pair that was not picked is **leaving**. The agent keeps managing it: it may hold, protect or
close, and code refuses anything that opens or adds. The refusal is in code, not only in the prompt.
Once the position is gone and no entry order on it is still open, the pair leaves at the start of the
next cycle. If a later scan picks it
again, it is a normal pair again. A leaving pair uses a slot, so there are never more than the
maximum.

A pending suggestion on a dropped pair is retired. One on a leaving pair is too, if it would open or
add.

## Conflicts

A pair conflicts when, on the same account:

- another agent has it, running or not, since a stopped agent may still hold a position and can be
  started again **(proposal)**; or
- it is not one of this agent's pairs now, and the account has a position or an open order on it.

A position on a pair the agent already has counts as held by the agent, whoever opened it. That is how
agents treat positions today.

Agents on different accounts may trade the same pair, as today. The owner may still give a manual
agent a pair that an automatic one has. The automatic one then drops it at its next scan, or leaves
it once flat.

## When a scan fails

No market data (an answer with no rows at all included, and candles as in step 6), a refused reply or a model error: keep the pairs the agent had and go on with the
normal cycle. The card shows why. The scan is tried again at the next scheduled cycle, and after
three failures in a row it waits a full scan interval, so a broken scan cannot cost a model call
every cycle. A critical provider error, such as a missing key, pauses the agent as it does in a cycle.

## Where it works

- **Live paper accounts only, for now (proposal).** Saving it on a Demo or real account is refused
  with the reason. Two things come first: order-book-aware limits (planned item 1 of the roadmap),
  since small pairs are where a fixed slippage estimate is most wrong; and Arena results over every
  pair an agent has traded. `exchange_result` reads only the current pairs, so a dropped pair's
  profit or loss would vanish from an exchange agent's row. Paper rows use the account's equity and
  are not affected.
- **Not in the replay.** It holds only pairs the owner picked beforehand, so a scan over them would
  look better than it is.
- **Not with `MOCHIPREP_OFFLINE=1`**, where there is no market data.

## Settings

**AUTO** is the first button in the agent form's pair picker, before the pairs. It is off by default,
and existing agents do not change.

```
Pairs (2 of up to 10)
[ AUTO ] [✓ BTC] [✓ ETH] [ SOL ] [ XRP ] ...

Pairs (chosen by the agent)
[✓ AUTO ]
At most [5 v] pairs   Look again every [4 hours v]   Never choose [+ add]
```

- Pressing **AUTO** replaces the pair buttons with its three settings: **At most** 1 to 10 pairs, 5 to
  start with; **Look again every** 1, 4, 12 or 24 hours, 4 to start with; and **Never choose**, a list
  of pairs. A manual choice and AUTO are never mixed.
- A new agent starts with no pairs and scans in its first cycle. One switched to AUTO keeps its pairs
  until its next cycle, which scans.
- Pressing **AUTO** again brings the buttons back with the agent's current pairs picked. With none, the
  form asks for at least one, as it does now.
- Where it cannot be used (see [Where it works](#where-it-works)), the button is shown disabled, with
  the reason. Moving the agent to such an account turns AUTO off and says so.
- The replay data dialog uses the same picker and does not get the button.
- Templates do not store it, as they do not store pairs.

**The card shows only `AUTO` where the pairs are now**, never the pairs themselves (the owner's call).
They are in its tooltip, as today. AUTO gets no badge, since the **Auto** badge already means that the
agent places orders by itself. The form needs no note about the difference: the two settings are far
apart there (the owner's call).

```
Trend agent   [Waiting] [Suggest]
AUTO · 15m · every 15m
```

**Each scan is an entry in the agent's Decisions list**, among its decisions, and its detail says what
was picked and why, with the **Scan now** button:

```
Pairs chosen 12:00 · next scan 16:00                [Scan now]
288 pairs → 24 looked at → 2 picked
  + SUIUSDT    1h breakout with rising volume
  = AVAXUSDT   trend intact, pullback holding
  → SOLUSDT    not picked, open position: leaves once closed
  - DOGEUSDT   not picked
```

The agent's limits on open positions, risk per trade and daily loss apply unchanged, so five pairs do
not mean five positions.

## The plugins

A new optional request, `market_summary`, answers with one row per USDT perpetual: symbol, last,
bid, ask, 24-hour open, high, low and turnover in USDT, and the listing time in ms. Prices and
turnover are decimal strings. A manifest declares it with `feed.market_summary` (default `false`), so
the protocol stays at version 1. With a plugin that lacks it, the form says to update the plugin.

| | Prices and turnover | Listing time |
| --- | --- | --- |
| OKX | `/api/v5/market/tickers?instType=SWAP`; turnover is `volCcy24h` × `last`, an estimate, since OKX counts it only in coins | `listTime` |
| Bybit | `/v5/market/tickers?category=linear`; `turnover24h` | `launchTime` |
| Binance | `/fapi/v1/ticker/24hr`, `/fapi/v1/ticker/bookTicker`; `quoteVolume` | `onboardDate` |

These fields were seen in the public answers on 2026-12-24. The plan must check each request's rate
cost in the exchange's documentation. The answer is cached for a minute, so agents that scan together
share it.

## In the core

- **Storage.** A migration adds the settings and the scan state (next scan, failures, leaving pairs)
  to `agents`, and a `pair_scans` table with one record per scan: counts, picks and reasons, what was
  kept, dropped or skipped and why, the reply with secrets removed, tokens, cost and time. Deleting
  the agent deletes its scans. The Arena's AI cost includes them; its decision count does not.
- **No pairs is a new state.** Today an empty `symbols` means "just `symbol`" in `rows.rs`,
  `ai.rs`, `position_watch.rs` and `validate/ai.rs`. For an agent on AUTO it must mean
  none, everywhere, chat commands and the Arena included.
- **Pair lists.** Quotes, contract rules and entries work only for pairs on an exchange's list. A
  chosen pair missing from it is added the same way the owner adds one, marked as added by an agent,
  and shown so in Settings. It is removed again once no agent, position or order uses it, but not while
  an account on that exchange is disconnected, since it may hold the pair. If the owner adds it too, it
  stays.
- **A pair just added has no quote for a moment.** Its first cycle may record "No quote available
  yet", as for any new pair.
- **Chat confirmations** name the agent's pairs (`Terms`), so one asked before a scan changed them is
  asked again, as after any edit.
- **Reply length.** The Anthropic request caps a reply at 2,048 tokens; 15 picks with reasons must fit.
- **Untrusted text.** The model's reasons are stored cleaned and cut to 200 characters, shown as plain
  text, and never put in a later prompt.

## Tests

- Filter: each rule alone, a missing listing time, the shortlist's order.
- Parser: wrong shape, unknown and repeated symbols, an empty list, more picks than allowed.
- Conflicts: another agent, stopped agents, the owner's own position, a different account, a pair taken
  during the call (next pick used), every spare taken (fewer pairs).
- Nothing suitable: no model call, no order, no pause; pairs come back at a later scan.
- Leaving: entry refused, close and protect allowed, gone once flat, picked again.
- Failures: pairs kept, the three-failure wait, a missing key pauses, stopped during a scan.
- Triggers: a message, a position change and **Analyze now** never scan, even when one is due.
- Refused on Demo, real and replay accounts, and with an older plugin.
- Pair lists: added, marked, removed when unused, kept when the owner added it.
- With AUTO off, prompts and stored agents are as they are now.
- Each plugin against its fake exchange; the form (AUTO on, off, disabled, account
  changed) and card; every new text in all four languages.

## Order of work

Three phases, each its own pull request to `dev`: the plugin request in all three plugins; the scan in
the core; the form, card and documents (README, plugin protocol, roadmap).

## Left to the builder

Field, table and module names, the exact prompt wording, how a scan's detail is laid out, and the
wording in each language.
