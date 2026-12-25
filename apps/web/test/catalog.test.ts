import { readdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import ts from 'typescript';
import { describe, expect, it } from 'vitest';
import ja from '../src/locales/ja.json';
import zhHans from '../src/locales/zh-Hans.json';
import zhHant from '../src/locales/zh-Hant.json';

const SRC = join(import.meta.dirname, '../src');
const CATALOGS: Record<string, Record<string, string>> = { 'zh-Hant': zhHant, 'zh-Hans': zhHans, ja };

/** Which argument of each helper in `lib/i18n.ts` is the text. */
const TEXT_ARGUMENT: Record<string, number> = { t: 0, msg: 0, rich: 0, tn: 1, tc: 1 };
const TEXT_ATTRIBUTES = new Set(['title', 'label', 'placeholder', 'aria-label', 'description', 'hint', 'emptyText', 'alt', 'copied', 'detail', 'sub']);
/** Names, codes and examples, which read the same in every language. */
const SAME_EVERYWHERE = [
  /^https?:\/\//, /^HTTP-Referer: /, /^123456:ABC/, /^(Mochi:?|Prep|Discord|Telegram|USDT|UTC|ADA|AUTO|SL|TP|OKX|Bybit|Binance)$/, /^EMA \d+$/, /^RSI · EMA20 · EMA50$/, /^24h$/, /^ms$/,
];

const files = readdirSync(SRC, { recursive: true, encoding: 'utf8' }).filter((f) => /\.tsx?$/.test(f));
const keys = new Set<string>();
const unwrapped: string[] = [];
const computed: string[] = [];

for (const file of files) {
  const tree = ts.createSourceFile(file, readFileSync(join(SRC, file), 'utf8'), ts.ScriptTarget.Latest, true);
  const where = (node: ts.Node) => `${file}:${tree.getLineAndCharacterOfPosition(node.getStart(tree)).line + 1}`;
  const flag = (node: ts.Node, text: string) => {
    const shown = text.trim();
    if (/[A-Za-z]{2,}/.test(shown) && !SAME_EVERYWHERE.some((known) => known.test(shown))) unwrapped.push(`${where(node)} ${shown}`);
  };
  /** The texts an expression can show. A call is a helper's own business. */
  const leaves = (e: ts.Expression): void => {
    if (ts.isParenthesizedExpression(e)) leaves(e.expression);
    else if (ts.isConditionalExpression(e)) [e.whenTrue, e.whenFalse].forEach(leaves);
    else if (ts.isBinaryExpression(e) && e.operatorToken.kind !== ts.SyntaxKind.EqualsEqualsEqualsToken) leaves(e.right);
    else if (ts.isStringLiteralLike(e)) flag(e, e.text);
    else if (ts.isTemplateExpression(e)) flag(e, [e.head, ...e.templateSpans.map((s) => s.literal)].map((part) => part.text).join(' '));
  };
  const visit = (node: ts.Node) => {
    if (ts.isCallExpression(node) && ts.isIdentifier(node.expression) && Object.hasOwn(TEXT_ARGUMENT, node.expression.text)) {
      const helper = node.expression.text;
      const argument = node.arguments[TEXT_ARGUMENT[helper]!];
      if (argument && ts.isStringLiteralLike(argument)) {
        const context = node.arguments[0]!;
        keys.add(helper === 'tc' && ts.isStringLiteralLike(context) ? `${context.text}|${argument.text}` : argument.text);
      } else if (argument && (ts.isTemplateExpression(argument) || ts.isBinaryExpression(argument)) && !file.endsWith('i18n.ts')) {
        // Built text can never match a key. A variable is fine: its values are marked with `msg`.
        if (ts.isTemplateExpression(argument) || argument.operatorToken.kind === ts.SyntaxKind.PlusToken) computed.push(where(node));
      }
    }
    if (ts.isJsxText(node)) flag(node, node.text);
    if (ts.isJsxExpression(node) && node.expression && !ts.isJsxAttribute(node.parent)) leaves(node.expression);
    if (ts.isJsxAttribute(node) && TEXT_ATTRIBUTES.has(node.name.getText(tree)) && node.initializer) {
      if (ts.isStringLiteral(node.initializer)) flag(node, node.initializer.text);
      const value = ts.isJsxExpression(node.initializer) ? node.initializer.expression : undefined;
      if (value) leaves(value);
    }
    ts.forEachChild(node, visit);
  };
  visit(tree);
}

const names = (text: string) => [...text.matchAll(/\{(\w+)\}/g)].map((m) => m[1]!);
/** The terms are filled in everywhere, so a translation may name them where English says "long and short". */
const TERMS = new Set(['long', 'short', 'pnl']);
const required = (text: string) => [...new Set(names(text))].filter((name) => !TERMS.has(name)).sort();

describe('interface texts', () => {
  it('leaves no visible text outside the translation helpers', () => {
    expect(unwrapped).toEqual([]);
    expect(computed).toEqual([]);
  });

  it.each(Object.entries(CATALOGS))('%s has every text, and nothing that is no longer used', (_locale, catalog) => {
    expect([...keys].filter((key) => !catalog[key]?.trim())).toEqual([]);
    expect(Object.keys(catalog).filter((key) => !keys.has(key))).toEqual([]);
  });

  it.each(Object.entries(CATALOGS))('%s keeps the placeholders', (_locale, catalog) => {
    const wrong = Object.entries(catalog).filter(([key, text]) => required(text).join() !== required(key).join());
    expect(wrong).toEqual([]);
  });

  it.each(Object.entries(CATALOGS))('%s never spells out a trading term the user can change', (_locale, catalog) => {
    expect(Object.entries(catalog).filter(([, text]) => /P&L|PnL|損益|做多|做空|多單|空單|ロング|ショート/.test(text))).toEqual([]);
  });
});
