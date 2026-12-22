# Choosing the replay's pairs

The owner expected the replay to download only what they chose. It let them pick dates, but always
downloaded the ten built-in pairs. They chose (2026-12-17) to tick pairs in the replay data dialog,
and to drop the rule that one built-in pair must stay.

## Approaches

- **Follow the pair list:** download the built-in pairs that were not removed. Small, but pairs the
  owner added still could not be replayed.
- **Chosen: tick pairs in the dialog,** from every pair in the list, added ones included.

## Rules

- The choice is the setting `replay.pairs`, beside the dates. Without one, the built-in pairs still
  in the list are ticked, or the first listed pairs when no built-in is left.
- A pair that a replay account holds, has an open order on, or has an agent for is always included,
  and its tick cannot be cleared: without bars it could not be closed.
- Only missing minutes of the ticked pairs are fetched, and the estimate counts only those.
- Changing only the pairs keeps the replay at its bar. Changing the dates starts them over, as before.
- At most 20 pairs: every pair's bars are held in memory while the replay plays.
- A pair that is not on the loaded replay is not offered there, and orders on it are refused.
- Any pair can be removed as long as one pair of any kind stays in the list.
- A pair removed while the loaded replay has it is skipped until other bars are loaded.

Offline nothing changes: the synthetic tape has the ten built-in pairs only.
