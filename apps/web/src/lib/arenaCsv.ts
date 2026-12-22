import type { ArenaRow } from '@mochiprep/shared';

const HEADER = [
  'Rank', 'Agent', 'Venue', 'Market', 'Pairs', 'Provider', 'Model', 'Status', 'Starting capital', 'Equity', 'Return %', 'P&L',
  'Realized', 'Max drawdown %', 'Win rate %', 'Trades', 'Decisions', 'AI cost (USD)', 'P&L basis',
];

/** A plain decimal, as the server writes money: written as is, so a spreadsheet reads a number. */
const DECIMAL = /^-?\d+(\.\d+)?$/;

/**
 * One text field. Agent names and models are typed by people, so a leading `=`, `+`, `-`, `@`, tab
 * or carriage return is escaped with `'`: spreadsheets would otherwise run the text as a formula.
 */
function text(value: string | null): string {
  if (value === null) return '';
  const guarded = /^[=+\-@\t\r]/.test(value) ? `'${value}` : value;
  return /[",\r\n]/.test(guarded) ? `"${guarded.replace(/"/g, '""')}"` : guarded;
}

/** One number field. A decimal string stays a number, a negative one included; anything else is text. */
function num(value: string | number | null): string {
  if (value === null) return '';
  if (typeof value === 'number') return Number.isFinite(value) ? String(value) : '';
  return DECIMAL.test(value) ? value : text(value);
}

/**
 * The leaderboard as CSV, in the order given. Numbers stay unformatted so a spreadsheet reads them
 * as numbers. An exchange row has no starting capital: its first-seen equity is not one.
 */
export function arenaCsv(ranked: readonly ArenaRow[]): string {
  const lines = [HEADER.map(text).join(',')];
  ranked.forEach((r, i) => {
    const paper = r.venue === 'PAPER';
    lines.push(
      [
        num(i + 1), text(r.agentName), text(r.venue), text(r.marketExchange), text(r.symbols.join(' ')), text(r.providerName), text(r.model),
        text(r.status), num(paper ? r.initialBalance : null), num(r.equity), num(r.returnPct), num(r.pnl),
        num(r.realizedPnl), num(r.maxDrawdownPct), num(r.winRatePct), num(r.tradeCount), num(r.decisionCount),
        num(r.estimatedAiCost), text(r.attribution),
      ].join(','),
    );
  });
  // CRLF and a final line break, as RFC 4180 writes it.
  return `${lines.join('\r\n')}\r\n`;
}
