# Web UI phase 2: layout

**Goal:** Five pages instead of seven, with positions visible on the trading page.

**Spec:** `docs/superpowers/specs/2026-12-15-ui-language-terms-layout-design.md`, section "PR 2: layout".

Stacked on phase 1. Every new text goes through the phase 1 helpers and all three catalogs.

- [x] `lib/route.ts`: `parseRoute(hash) -> {page, tab}` and `routeHash`. The tab is part of the address (`#ai/arena`), so back, reload and links work. Old addresses map to the new place; an unknown one opens the Dashboard. Test: `route.test.ts`.
- [x] Shell: five entries, a remembered collapse button with tooltips, at most two top bar rows on a phone.
- [x] `pages/Ai.tsx`: agents, decisions (from History) and arena. History: closed positions, orders, fills, ledger. Settings: general, AI, exchanges, notifications, security.
- [x] Trading: one chart with indicators and trades switches, market facts in one line, height from the window, tabs positions / pending orders / news. Below 1024px the ticket opens from a button. The chart stays without an account. Markets is removed.
- [x] Tables: short time with the full ISO time on hover, figures right-aligned under their heading.
- [x] e2e `layout.spec.ts`: at 1440x900 the first position's close button is in view; at 390px nothing scrolls sideways, five entries fit and an order can be placed; old addresses open the new place; the sidebar stays collapsed after a reload.
