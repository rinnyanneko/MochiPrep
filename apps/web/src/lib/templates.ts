import type { AgentTemplate, AgentTemplateFields, RiskLevel, RiskSettings } from '@mochiprep/shared';
import { msg, t } from './i18n';

/** The agent settings a template carries: everything in the template except what describes the template itself. */
export type AgentSettings = Omit<AgentTemplateFields, 'name' | 'description' | 'riskLevel'>;

const RISK_LEVEL_LABELS: Record<RiskLevel, string> = { LOW: msg('Low risk'), MEDIUM: msg('Medium risk'), HIGH: msg('High risk') };
export const RISK_LEVELS = Object.keys(RISK_LEVEL_LABELS) as RiskLevel[];

/** Null when the template has no level. */
export const riskLevelLabel = (level: RiskLevel | null): string | null => (level ? t(RISK_LEVEL_LABELS[level]) : null);

/** The template as a choice in a list: its name, then its risk level and whether it is built in. */
export function templateOption({ name, riskLevel, builtIn }: AgentTemplate): string {
  const about = [riskLevelLabel(riskLevel), builtIn ? t('built-in') : null].filter(Boolean).join(', ');
  return about ? `${name} (${about})` : name;
}

export const INTERVALS = [
  { value: 30, label: msg('Every 30 seconds') },
  { value: 60, label: msg('Every minute') },
  { value: 300, label: msg('Every 5 minutes') },
  { value: 900, label: msg('Every 15 minutes (default)') },
  { value: 3600, label: msg('Every hour') },
];

/** The schedule choices, plus the current value when it is not one of them (a template can hold any). */
export function intervalOptions(current: number) {
  const listed = INTERVALS.map((i) => ({ value: i.value, label: t(i.label) }));
  if (listed.some((i) => i.value === current)) return listed;
  const label = current % 60 === 0 ? t('Every {count} minutes', { count: current / 60 }) : t('Every {count} seconds', { count: current });
  return [...listed, { value: current, label }].sort((a, b) => a.value - b.value);
}

/** The template's settings, as a patch for the agent form. Copies risk so form edits never touch the template. */
export function settingsFromTemplate(template: AgentTemplate): AgentSettings {
  return {
    strategy: template.strategy,
    timeframe: template.timeframe,
    intervalSec: template.intervalSec,
    executionMode: template.executionMode,
    risk: { ...template.risk },
    useNews: template.useNews,
    allowTrailingStop: template.allowTrailingStop,
    // Absent in a file exported before the switch existed.
    learnFromTrades: template.learnFromTrades === true,
  };
}

/** The staged exit off is absent, as for an agent that never had it. */
export function withoutStagedExit({ stagedTrailingExit: _, ...risk }: RiskSettings): RiskSettings {
  return risk;
}

/** Turning the staged exit on turns "Trail instead of take profit" off: an agent has one or the other. */
export const withStagedExit = ({ risk }: Pick<AgentSettings, 'risk'>, on: boolean): Pick<AgentSettings, 'risk'> => ({
  risk: on ? { ...risk, trailInsteadOfTakeProfit: false, stagedTrailingExit: { count: 3, exact: true } } : withoutStagedExit(risk),
});

/**
 * Whether the form still has a staged template's instructions with the stages themselves off, as on
 * an account that cannot hold them: the model would then be told to give stages the risk engine refuses.
 */
export const missesItsStages = (template: AgentTemplate | undefined, { strategy, risk }: Pick<AgentSettings, 'strategy' | 'risk'>): boolean =>
  !!template?.risk.stagedTrailingExit && !risk.stagedTrailingExit && strategy === template.strategy;

/** Turning it on also turns trailing stops on, so the saved agent reads the same without it. */
export const withTrailInstead = ({ risk, allowTrailingStop }: Pick<AgentSettings, 'risk' | 'allowTrailingStop'>, on: boolean): Pick<AgentSettings, 'risk' | 'allowTrailingStop'> => ({
  allowTrailingStop: allowTrailingStop || on,
  risk: { ...(on ? withoutStagedExit(risk) : risk), trailInsteadOfTakeProfit: on },
});

/** Exactly the fields the template routes accept, so no agent-only key reaches the strict schema. */
export function templateBody(fields: AgentTemplateFields): AgentTemplateFields {
  return {
    name: fields.name,
    description: fields.description,
    // Absent in a file exported before the field existed.
    riskLevel: fields.riskLevel ?? null,
    ...settingsFromTemplate({ ...fields, id: '', builtIn: false, createdAt: null, updatedAt: null }),
  };
}

const NAME_MAX = 60;

/** "Balanced (copy)", then "Balanced (copy 2)" and so on, kept within the 60-character name limit. */
export function copyName(name: string, taken: readonly string[]): string {
  const used = new Set(taken);
  // Code points, as the server counts the limit: a UTF-16 slice could split a surrogate pair.
  const chars = Array.from(name);
  for (let n = 1; ; n++) {
    const suffix = n === 1 ? ' (copy)' : ` (copy ${n})`;
    const candidate = chars.slice(0, NAME_MAX - suffix.length).join('').trimEnd() + suffix;
    if (!used.has(candidate)) return candidate;
  }
}

/** An editable copy of any template, built-in or not. */
export function duplicateTemplate(template: AgentTemplate, all: readonly AgentTemplate[]): AgentTemplateFields {
  return {
    ...templateBody(template),
    name: copyName(template.name, all.map((other) => other.name)),
  };
}

/** Identifies an exported template file, so an unrelated JSON file is refused with a clear message. */
export const TEMPLATE_FILE_FORMAT = 'mochiprep.agent-templates';
export const TEMPLATE_FILE_VERSION = 1;
/** Keeps a pasted or picked file from flooding the backend with requests. Export refuses more, so every export imports. */
export const IMPORT_MAX_TEMPLATES = 1000;

export interface TemplateFile {
  format: typeof TEMPLATE_FILE_FORMAT;
  version: typeof TEMPLATE_FILE_VERSION;
  templates: AgentTemplateFields[];
}

/** The export document: only the saved settings, never ids, timestamps or the built-in flag. */
export function exportTemplates(templates: readonly AgentTemplateFields[]): string {
  if (templates.length > IMPORT_MAX_TEMPLATES) throw new Error(t('At most {max} templates can be exported at once.', { max: IMPORT_MAX_TEMPLATES }));
  const file: TemplateFile = { format: TEMPLATE_FILE_FORMAT, version: TEMPLATE_FILE_VERSION, templates: templates.map(templateBody) };
  return `${JSON.stringify(file, null, 2)}\n`;
}

const isRecord = (value: unknown): value is Record<string, unknown> => typeof value === 'object' && value !== null && !Array.isArray(value);

/**
 * Reads an export document. The checks here only catch a wrong or damaged file early: the file is
 * untrusted, and the backend's strict template schema still validates every field of every template.
 * Unknown top-level keys are dropped, and a missing description becomes empty, so a file from a
 * newer version that adds template fields still imports. Risk limits pass through whole: a limit
 * this version does not know is refused by the strict schema rather than silently dropped.
 */
export function parseTemplateFile(text: string): AgentTemplateFields[] {
  let data: unknown;
  try {
    data = JSON.parse(text);
  } catch {
    throw new Error(t('This is not valid JSON.'));
  }
  if (!isRecord(data) || data.format !== TEMPLATE_FILE_FORMAT) throw new Error(t('This is not a MochiPrep template export.'));
  if (data.version !== TEMPLATE_FILE_VERSION) throw new Error(t('Unsupported template export version: {version}.', { version: String(data.version) }));
  if (!Array.isArray(data.templates)) throw new Error(t('The export has no templates list.'));
  if (data.templates.length === 0) throw new Error(t('The export contains no templates.'));
  if (data.templates.length > IMPORT_MAX_TEMPLATES) throw new Error(t('At most {max} templates can be imported at once.', { max: IMPORT_MAX_TEMPLATES }));
  return data.templates.map((item, index) => {
    if (!isRecord(item) || typeof item.name !== 'string' || !isRecord(item.risk)) throw new Error(t('Template {position} is damaged.', { position: index + 1 }));
    // Trimmed as the server saves it, so name clashes are found before the copy suffix is chosen.
    const fields = { ...item, name: item.name.trim(), description: typeof item.description === 'string' ? item.description : '' } as unknown as AgentTemplateFields;
    return templateBody(fields);
  });
}

/** Imported names get a copy suffix when they clash with an existing template or an earlier one in the file. */
export function importNames(incoming: readonly AgentTemplateFields[], existing: readonly AgentTemplate[]): AgentTemplateFields[] {
  const taken = existing.map((other) => other.name);
  return incoming.map((fields) => {
    const name = taken.includes(fields.name) ? copyName(fields.name, taken) : fields.name;
    taken.push(name);
    return { ...fields, name };
  });
}

const REPORT_MAX = 3;

/** The import failure toast: the first few refusals by name, then a count, so a bad file cannot flood the screen. */
export function importReport(failures: readonly string[]): string {
  const shown = failures.slice(0, REPORT_MAX).join('; ');
  const rest = failures.length - REPORT_MAX;
  return rest > 0 ? t('Not imported: {shown}; and {count} more', { shown, count: rest }) : t('Not imported: {shown}', { shown });
}
