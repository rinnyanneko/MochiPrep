import { describe, expect, it } from 'vitest';
import { DEFAULT_RISK_SETTINGS, type AgentTemplate } from '@mochiprep/shared';
import { missesItsStages, riskLevelLabel, withStagedExit, withTrailInstead, copyName, duplicateTemplate, exportTemplates, importNames, importReport, IMPORT_MAX_TEMPLATES, intervalOptions, parseTemplateFile, settingsFromTemplate, templateBody, TEMPLATE_FILE_FORMAT } from '../src/lib/templates';

const template: AgentTemplate = {
  id: 'builtin_balanced',
  name: 'Balanced',
  description: 'Pullbacks',
  builtIn: true,
  strategy: 'Trade pullbacks',
  timeframe: '15m',
  intervalSec: 900,
  executionMode: 'SIGNAL',
  risk: { ...DEFAULT_RISK_SETTINGS, maxLeverage: 2 },
  useNews: false,
  allowTrailingStop: true,
  learnFromTrades: true,
  riskLevel: 'MEDIUM',
  createdAt: null,
  updatedAt: null,
};

describe('agent templates', () => {
  it('pre-fills only the agent settings, with a copy of the risk limits', () => {
    const settings = settingsFromTemplate(template);
    expect(settings).toEqual({
      strategy: 'Trade pullbacks',
      timeframe: '15m',
      intervalSec: 900,
      executionMode: 'SIGNAL',
      risk: template.risk,
      useNews: false,
      allowTrailingStop: true,
      learnFromTrades: true,
    });
    expect(settings.risk).not.toBe(template.risk);
    expect(settings).not.toHaveProperty('name');
    // It describes the template: the strict agent schema has no such field.
    expect(settings).not.toHaveProperty('riskLevel');
  });

  it('sends only the fields the strict schema accepts', () => {
    expect(Object.keys(templateBody(template)).sort()).toEqual(
      ['allowTrailingStop', 'description', 'executionMode', 'intervalSec', 'learnFromTrades', 'name', 'risk', 'riskLevel', 'strategy', 'timeframe', 'useNews'],
    );
  });

  it('reads a template saved before the past-trades switch as off', () => {
    const { learnFromTrades: _, ...older } = template;
    expect(settingsFromTemplate(older as AgentTemplate).learnFromTrades).toBe(false);
  });

  it('keeps the risk level through a copy, an export and an import', () => {
    const high = { ...template, riskLevel: 'HIGH' as const };
    expect(duplicateTemplate(high, [high]).riskLevel).toBe('HIGH');
    expect(parseTemplateFile(exportTemplates([high]))[0]!.riskLevel).toBe('HIGH');
    // A file exported before the field existed says nothing about it, so neither does the import.
    const older = JSON.parse(exportTemplates([high]));
    delete older.templates[0].riskLevel;
    expect(parseTemplateFile(JSON.stringify(older))[0]!.riskLevel).toBeNull();
  });

  it('names a risk level, and has no name for one that is not set', () => {
    expect((['LOW', 'MEDIUM', 'HIGH'] as const).map(riskLevelLabel)).toEqual(['Low risk', 'Medium risk', 'High risk']);
    expect(riskLevelLabel(null)).toBeNull();
  });

  it('keeps the staged exit through an export and import', () => {
    const staged = { ...template, risk: { ...template.risk, stagedTrailingExit: { count: 4, exact: false } } };
    expect(settingsFromTemplate(staged).risk.stagedTrailingExit).toEqual({ count: 4, exact: false });
    const [read] = parseTemplateFile(exportTemplates([staged]));
    expect(read!.risk.stagedTrailingExit).toEqual({ count: 4, exact: false });
  });

  it('notices instructions written for stages on an agent that has them off', () => {
    const staged = { ...template, risk: { ...template.risk, stagedTrailingExit: { count: 3, exact: true } } };
    const on = settingsFromTemplate(staged);
    const off = { ...on, ...withStagedExit(on, false) };
    expect(missesItsStages(staged, on)).toBe(false);
    expect(missesItsStages(staged, off)).toBe(true);
    // Once the owner has rewritten them, they are no longer the template's.
    expect(missesItsStages(staged, { ...off, strategy: 'Buy dips' })).toBe(false);
    expect(missesItsStages(template, settingsFromTemplate(template))).toBe(false);
    expect(missesItsStages(undefined, off)).toBe(false);
  });

  it('turns either exit on only by turning the other off', () => {
    const settings = settingsFromTemplate({ ...template, risk: { ...template.risk, trailInsteadOfTakeProfit: true } });
    const staged = { ...settings, ...withStagedExit(settings, true) };
    expect(staged.risk).toMatchObject({ stagedTrailingExit: { count: 3, exact: true }, trailInsteadOfTakeProfit: false });
    const trails = { ...staged, ...withTrailInstead(staged, true) };
    expect(trails.risk.trailInsteadOfTakeProfit).toBe(true);
    expect(trails.risk).not.toHaveProperty('stagedTrailingExit');
    expect(trails.allowTrailingStop).toBe(true);
    // Off is absent, as for an agent that never had it.
    expect(withStagedExit(staged, false).risk).not.toHaveProperty('stagedTrailingExit');
  });

  it('names copies uniquely within the length limit', () => {
    expect(copyName('Balanced', ['Balanced'])).toBe('Balanced (copy)');
    expect(copyName('Balanced', ['Balanced (copy)'])).toBe('Balanced (copy 2)');
    const long = 'x'.repeat(60);
    expect(copyName(long, []).length).toBeLessThanOrEqual(60);
    // The server counts code points, and a cut must never leave half of a surrogate pair.
    const emoji = `${'x'.repeat(52)}😀😀`;
    const copied = copyName(emoji, []);
    expect(copied).toBe(`${'x'.repeat(52)}😀 (copy)`);
    expect([...copied].length).toBeLessThanOrEqual(60);
    expect(copied).not.toMatch(/[\uD800-\uDBFF](?![\uDC00-\uDFFF])|(?<![\uD800-\uDBFF])[\uDC00-\uDFFF]/);
    expect(duplicateTemplate(template, [template]).name).toBe('Balanced (copy)');
  });

  it('keeps an unusual schedule selectable', () => {
    expect(intervalOptions(900).some((i) => i.value === 900)).toBe(true);
    const options = intervalOptions(120);
    expect(options.find((i) => i.value === 120)?.label).toBe('Every 2 minutes');
    expect(options.map((o) => o.value)).toEqual([...options.map((o) => o.value)].sort((a, b) => a - b));
  });
});

describe('template export and import', () => {
  const mine: AgentTemplate = { ...template, id: 'tpl_1', name: 'Mine', builtIn: false, createdAt: 1, updatedAt: 2 };

  it('round-trips settings without ids or timestamps', () => {
    const text = exportTemplates([template, mine]);
    expect(text).not.toContain('tpl_1');
    expect(text).not.toContain('builtIn');
    const parsed = parseTemplateFile(text);
    expect(parsed).toEqual([templateBody(template), templateBody(mine)]);
  });

  it('refuses files that are not template exports', () => {
    expect(() => parseTemplateFile('nope')).toThrow('not valid JSON');
    expect(() => parseTemplateFile('{"templates":[]}')).toThrow('not a MochiPrep template export');
    expect(() => parseTemplateFile(JSON.stringify({ format: TEMPLATE_FILE_FORMAT, version: 9, templates: [] }))).toThrow('Unsupported');
    expect(() => parseTemplateFile(JSON.stringify({ format: TEMPLATE_FILE_FORMAT, version: 1, templates: [] }))).toThrow('no templates');
    expect(() => parseTemplateFile(JSON.stringify({ format: TEMPLATE_FILE_FORMAT, version: 1, templates: [{ name: 1 }] }))).toThrow('Template 1 is damaged');
    const many = Array.from({ length: IMPORT_MAX_TEMPLATES + 1 }, () => templateBody(mine));
    expect(() => parseTemplateFile(JSON.stringify({ format: TEMPLATE_FILE_FORMAT, version: 1, templates: many }))).toThrow('At most');
    // Export refuses the same count, so anything it produces imports.
    expect(() => exportTemplates(many)).toThrow('At most');
    expect(parseTemplateFile(exportTemplates(many.slice(1)))).toHaveLength(IMPORT_MAX_TEMPLATES);
  });

  it('drops unknown keys so the strict schema sees only template fields', () => {
    const text = JSON.stringify({ format: TEMPLATE_FILE_FORMAT, version: 1, templates: [{ ...templateBody(mine), providerId: 'mock', id: 'x', description: undefined }] });
    const [parsed] = parseTemplateFile(text);
    expect(parsed).not.toHaveProperty('providerId');
    expect(parsed).not.toHaveProperty('id');
    expect(parsed?.description).toBe('');
  });

  it('renames clashing imports', () => {
    const incoming = [templateBody(mine), templateBody(mine), { ...templateBody(mine), name: 'Fresh' }];
    expect(importNames(incoming, [mine]).map((t) => t.name)).toEqual(['Mine (copy)', 'Mine (copy 2)', 'Fresh']);
  });

  it('compares names as the server saves them, trimmed', () => {
    const text = JSON.stringify({ format: TEMPLATE_FILE_FORMAT, version: 1, templates: [{ ...templateBody(mine), name: '  Mine  ' }] });
    expect(importNames(parseTemplateFile(text), [mine]).map((t) => t.name)).toEqual(['Mine (copy)']);
  });

  it('keeps the failure report short', () => {
    expect(importReport(['a: bad'])).toBe('Not imported: a: bad');
    const many = Array.from({ length: 40 }, (_, i) => `t${i}: bad`);
    const report = importReport(many);
    expect(report).toContain('t0: bad; t1: bad; t2: bad');
    expect(report).not.toContain('t3: bad');
    expect(report).toContain('and 37 more');
  });
});
