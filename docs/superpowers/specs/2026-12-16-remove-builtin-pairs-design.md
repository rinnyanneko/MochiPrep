# Removing built-in pairs

> Changed on 2026-12-17: the replay now plays the pairs the owner ticks, so the last built-in pair
> can be removed too. See `2026-12-17-replay-pairs-design.md`.

The owner wants to remove any trading pair, the ten built-in ones too, and chose (2026-12-16) to
turn them off in the backend instead of hiding them in the web UI.

## Approaches

- **Hide them in the web UI.** Smallest, but the backend would still accept orders and follow quotes.
- **Delete their contract specifications.** A position the owner opened on the exchange itself could
  then not be shown, sized or closed. Rejected.
- **Chosen: keep the specifications and store which built-in pairs are off.** Everything that
  offers, opens or follows a pair asks that list; everything that closes one ignores it.

## Rules

- A removed pair is left out of the pair lists and quotes of every exchange and of the replay. New
  orders and agents on it are refused, and every live feed stops following it.
- Removing is refused while an agent, an open position or an open order uses the pair, as for an
  added pair. The last built-in pair cannot be removed: the replay has no others.
- A removed pair comes back when the owner adds it again (no exchange is asked, so this works
  offline), or by **Restore built-in pairs**.
- It also comes back by itself, with a message, when an account turns out to hold a position on it
  or an open order MochiPrep placed: an account that was disconnected during the removal, or a
  position opened in the exchange's own app. A held position needs quotes for its exit and
  protection. An unfilled order placed in that app is seen only once it fills: the exchange
  plugins do not list plain orders.
- An order is checked again in the step that records it, so one already on its way when the pair is
  removed is refused unsent.
- Reduce-only orders on a removed pair are always allowed.
- The list is the setting `instruments.removedBuiltin`. An older version ignores it.

Not changed: the replay still downloads and plays the bars of all ten pairs, so a pair that comes
back needs no new download; the plugin protocol, which already has `untrack`.
