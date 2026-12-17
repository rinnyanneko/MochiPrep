# Agent track record

**Why:** the owner's agent kept losing, and asked for it to learn from its mistakes, optionally.
Every cycle starts from nothing: the prompt holds no past result and no trading cost. In the 52
closed OKX positions whose fills could be matched in full (2026-12-17), the result before fees was
-0.14 USDT, fees were 2.34 and the net was -2.48. The median stop was 0.31% away, against about
0.10% in round-trip fees.

**Goal:** an agent can see what its own trades made after costs, and what the next one will cost.

**Not goals:** promising profit, changing the strategy or any risk limit, training a model.

## Approaches

- **Chosen by the owner: a record computed by code, plus costs.** Checkable numbers, no extra
  model call.
- Not chosen: the model also writes lessons after each close. It costs more calls, and a lesson
  drawn from luck would be repeated in every later prompt.

## Behaviour

- A switch per agent, "Learn from past trades", **off by default**, also kept in templates. Off
  leaves every prompt byte for byte as it is now.
- On, each pair's market data gains:
  - `costs`: the taker fee rate, the round-trip fee and the round-trip fee plus slippage, as
    percentages of the price. They are the values the risk engine already uses, so they are an
    estimate on an exchange account.
  - `trackRecord`: over the agent's last 30 closed positions in that pair, the count, win rate,
    net result, average win, average loss and the median holding time, split into long and short;
    then the last 5 with side, minutes held and net result. All results are after fees.
- Under 10 closed positions the summary is left out and only the recent ones are sent, marked as
  too few to judge.
- The system prompt gains rules: the record is evidence and not a forecast, a few trades prove
  nothing; do not trade to win losses back; HOLD when the expected move does not clearly exceed
  the round-trip cost; a trailing stop locks in a profit only when its activation distance exceeds
  its callback plus that cost.
- The decision record keeps what was sent, so History can show what the agent saw.

## Where results come from

- **OKX:** the closed positions the Arena attributes to the agent. That logic moves out of
  `routes/later.rs` so both use one rule: opened by this agent, since it was made, with no other
  agent's fill inside.
- **Paper, replay included:** the account's closed positions that only this agent's orders opened,
  net of fees and funding. In a replay, nothing that closed after the replay's current time.
- **Bybit and Binance:** no usable closed-position history, so `costs` only, and the form says so.
- A pair another agent trades on the same account has no record: the result cannot be told apart.
- A record that cannot be read is left out and the cycle goes on.

## Constraints

- Sums use `Dec`; win rate and times may use `f64`. Only numbers and fixed words are sent, never
  a past model reply, an account id or exchange text.
- The risk engine does not change and still checks every decision.
- The form text says it does not promise better results.

## Tests

Off leaves the prompt unchanged; attribution against the Arena's cases; net of fees; too few
trades; a shared pair; no record on Bybit and Binance; no future trade in a replay; several pairs
in one prompt; the switch through the API, migration, templates and form.

## Left to the builder

Field names, where the shared attribution lives, and the wording in each language.
