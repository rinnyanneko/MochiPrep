import type { ArenaRow } from '@mochiprep/shared';

const HEADER = [
  'Rank', 'Agent', 'Venue', 'Pairs', 'Provider', 'Model', 'Status', 'Starting capital', 'Equity', 'Return %', 'P&L',
  'Realized', 'Max drawdown %', 'Win rate %', 'Trades', 'Decisions', 'AI cost (USD)',
];

/**
 * One CSV field. Agent names and models are typed by people, so a leading `=`, `+`, `-`, `@`, tab
 * or carriage return is escaped with `'`: spreadsheets would otherwise run the text as a formula.
 */
function field(value: string | number | null): string {
  if (value === null) return '';
  let text = String(value);
  if (typeof value === 'string' && /^[=+\-@\t\r]/.test(text)) text = `'${text}`;
  return /[",\r\n]/.test(text) ? `"${text.replace(/"/g, '""')}"` : text;
}

/** The leaderboard as CSV, in the order given. Numbers stay unformatted so a spreadsheet reads them as numbers. */
export function arenaCsv(ranked: readonly ArenaRow[]): string {
  const lines = [HEADER.map(field).join(',')];
  ranked.forEach((r, i) => {
    lines.push(
      [
        i + 1, r.agentName, r.venue, r.symbols.join(' '), r.providerName, r.model, r.status, r.initialBalance, r.equity,
        r.returnPct, r.pnl, r.realizedPnl, r.maxDrawdownPct, r.winRatePct, r.tradeCount, r.decisionCount, r.estimatedAiCost,
      ].map(field).join(','),
    );
  });
  // CRLF and a final line break, as RFC 4180 writes it.
  return `${lines.join('\r\n')}\r\n`;
}
