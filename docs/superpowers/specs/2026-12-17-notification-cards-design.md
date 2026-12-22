# Notification cards

**Why:** a Discord alert was one English line ("MochiPrep: Main (OKX): opened LONG BTCUSDT, size
0.5"). The owner called it ugly and approved cards on 2026-12-17.

**Approach:** each event becomes a `Message` (colour, title, fields, note) in
`runtime/notify_message.rs`. Discord gets it as an embed, Telegram as HTML.

- Not chosen: prettier plain text (no colour or columns on Discord), and a rendered image (slow to
  read on a phone, no text to copy).
- Language, position words and up/down colours live in the browser, so the web app sends the
  backend the finished phrases ("開多") after each choice. A page that is only opened fills them in
  when none are kept, and never replaces them. The backend does not repeat the rules for terms.
- A closed position shows its size and no PnL or exit price: a sync sees only that the position is
  gone, and a guessed number would be wrong.
- Reasons stay in the exchange's or provider's own words, redacted as before.
- Unchanged: which events are sent, the host checks, sealing, no `@everyone`.
