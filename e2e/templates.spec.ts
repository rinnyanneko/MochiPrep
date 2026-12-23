import { expect, test } from '@playwright/test';

// Sorts after agents.spec, since creating an agent here also creates a paper account.
test('a duplicated template pre-fills a new agent, which keeps its own limits', async ({ page }) => {
  await page.goto('/');
  await expect(page.getByTestId('replay-time')).toBeVisible();
  await page.getByRole('button', { name: 'AI', exact: true }).click();

  await page.getByRole('button', { name: 'Templates' }).click();
  const manager = page.getByRole('dialog');
  await expect(manager.getByTestId('template-row').filter({ hasText: 'Balanced' })).toBeVisible();
  // Built-ins are read-only: duplicate is offered, edit is not.
  await expect(manager.getByRole('button', { name: 'Edit Balanced' })).toHaveCount(0);
  await manager.getByRole('button', { name: 'Duplicate Balanced' }).click();

  const editor = page.getByRole('dialog');
  await editor.getByLabel('Template name').fill('E2E careful');
  await editor.getByLabel('Strategy instructions').fill('Only trade the E2E setup.');
  await editor.getByLabel('Max leverage (x)').fill('2');
  // The copy starts with the level of the template it was made from.
  await expect(editor.getByLabel('Risk level')).toHaveValue('LOW');
  await editor.getByLabel('Risk level').selectOption('HIGH');
  await editor.getByRole('button', { name: 'Create template' }).click();

  const list = page.getByRole('dialog');
  const row = list.getByTestId('template-row').filter({ hasText: 'E2E careful' });
  await expect(row).toBeVisible();
  await expect(row).toContainText('max 2x');
  await expect(row).toContainText('High risk');
  await page.keyboard.press('Escape');
  await expect(page.getByRole('dialog')).toHaveCount(0);

  await page.getByRole('button', { name: 'New agent' }).click();
  const form = page.getByRole('dialog');
  await form.getByLabel('Start from template').selectOption({ label: 'E2E careful (High risk)' });
  await expect(form.getByLabel('Strategy instructions')).toHaveValue('Only trade the E2E setup.');
  await expect(form.getByLabel('Max leverage (x)')).toHaveValue('2');
  await expect(form.getByLabel('Timeframe')).toHaveValue('15m');
  await form.getByLabel('Name').fill('Template Tofu');
  await form.getByRole('button', { name: 'Create agent' }).click();
  await expect(page.getByRole('dialog')).toHaveCount(0);

  const card = page.getByTestId('agent-card').filter({ hasText: 'Template Tofu' });
  await expect(card).toBeVisible();
  await expect(card.getByTestId('agent-mode')).toHaveText('Suggest');

  // Export it, delete it, and import it back from the exported text.
  await page.getByRole('button', { name: 'Templates' }).click();
  await page.getByRole('dialog').getByRole('button', { name: 'Export E2E careful' }).click();
  const exported = await page.getByRole('dialog').getByLabel('Template export').inputValue();
  expect(JSON.parse(exported)).toMatchObject({ format: 'mochiprep.agent-templates', templates: [{ name: 'E2E careful', riskLevel: 'HIGH' }] });
  await page.getByRole('dialog').getByRole('button', { name: 'Back' }).click();

  // Deleting the template leaves the agent as it was.
  const rows = page.getByRole('dialog').getByTestId('template-row').filter({ hasText: 'E2E careful' });
  await page.getByRole('dialog').getByRole('button', { name: 'Delete E2E careful' }).click();
  await expect(rows).toHaveCount(0);

  await page.getByRole('dialog').getByRole('button', { name: 'Import', exact: true }).click();
  await page.getByRole('dialog').getByLabel('Template export text').fill(exported);
  await page.getByRole('dialog').getByRole('button', { name: 'Import', exact: true }).click();
  await expect(rows).toHaveCount(1);
  await expect(rows).toContainText('max 2x');
  await page.keyboard.press('Escape');
  await card.getByRole('button', { name: 'Edit Template Tofu' }).click();
  const saved = page.getByRole('dialog');
  await expect(saved.getByLabel('Strategy instructions')).toHaveValue('Only trade the E2E setup.');
  await expect(saved.getByLabel('Max leverage (x)')).toHaveValue('2');
});

test('the staged template turns stages on, and says so when they are taken off again', async ({ page, request }) => {
  await page.goto('/');
  await expect(page.getByTestId('replay-time')).toBeVisible();
  await page.getByRole('button', { name: 'AI', exact: true }).click();
  // Without an agent yet, the empty list offers the button too.
  await page.getByRole('button', { name: 'New agent' }).first().click();
  const form = page.getByRole('dialog');
  await form.getByLabel('Start from template').selectOption({ label: 'Staged pullback (Medium risk, built-in)' });
  await expect(form.getByTestId('staged-exit')).toBeChecked();
  await expect(form.getByTestId('staged-count')).toHaveValue('3');
  await expect(form.getByTestId('trail-instead')).not.toBeChecked();
  await expect(form.getByTestId('stages-missing')).toHaveCount(0);

  await form.getByTestId('staged-exit').uncheck();
  await expect(form.getByTestId('stages-missing')).toBeVisible();

  // Removed in another tab: the form still holds its instructions, so the note stays.
  const { token } = (await (await request.get('/api/session')).json()) as { token: string };
  const headers = { authorization: `Bearer ${token}` };
  expect((await request.delete('/api/agent-templates/builtin_staged_pullback', { headers })).ok()).toBe(true);
  await expect(form.getByRole('option', { name: 'Staged pullback (Medium risk, built-in)', exact: true })).toHaveCount(0);
  await expect(form.getByTestId('stages-missing')).toBeVisible();
  expect((await request.post('/api/agent-templates/restore-builtins', { headers })).ok()).toBe(true);

  await form.getByLabel('Strategy instructions').fill('My own setup.');
  await expect(form.getByTestId('stages-missing')).toHaveCount(0);
});

test('a template shows its name and badges beside its buttons on a phone', async ({ page }) => {
  await page.setViewportSize({ width: 375, height: 800 });
  await page.goto('/');
  await page.getByRole('button', { name: 'AI', exact: true }).first().click();
  await page.getByRole('button', { name: 'Templates' }).click();
  const row = page.getByTestId('template-row').filter({ hasText: 'High risk' }).filter({ hasText: 'Staged breakout' });
  const name = row.getByText('Staged breakout', { exact: true });
  await expect(name).toBeVisible();
  expect(await name.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(true);
  const buttons = (await row.getByRole('button', { name: 'Duplicate Staged breakout' }).boundingBox())!;
  for (const badge of ['High risk', 'Built-in', 'Suggest']) {
    const box = (await row.getByText(badge, { exact: true }).boundingBox())!;
    expect(box.x + box.width, badge).toBeLessThanOrEqual(buttons.x);
  }
});

test('a failed template load says so and retries, instead of showing an empty list', async ({ page }) => {
  let fail = true;
  await page.route('**/api/agent-templates', async (route) => {
    if (fail && route.request().method() === 'GET') {
      await route.fulfill({ status: 500, contentType: 'application/json', body: JSON.stringify({ error: 'Store unavailable' }) });
    } else {
      await route.fallback();
    }
  });
  await page.goto('/');
  await expect(page.getByTestId('replay-time')).toBeVisible();
  await page.getByRole('button', { name: 'AI', exact: true }).click();
  await page.getByRole('button', { name: 'Templates' }).click();

  const manager = page.getByRole('dialog');
  await expect(manager.getByRole('alert')).toContainText('Templates could not be loaded');
  await expect(manager.getByText('No templates.')).toHaveCount(0);

  fail = false;
  await manager.getByRole('button', { name: 'Retry' }).click();
  await expect(manager.getByTestId('template-row').filter({ hasText: 'Balanced' })).toBeVisible();
  await expect(manager.getByRole('alert')).toHaveCount(0);

  // A refresh that fails after a good load keeps the list but still says it may be stale.
  fail = true;
  await manager.getByRole('button', { name: 'Restore built-ins' }).click();
  await expect(manager.getByRole('alert')).toContainText('Templates could not be loaded');
  await expect(manager.getByTestId('template-row').filter({ hasText: 'Balanced' })).toBeVisible();
  fail = false;
  await manager.getByRole('button', { name: 'Retry' }).click();
  await expect(manager.getByRole('alert')).toHaveCount(0);
});

test('cancelling an import starts no further template saves', async ({ page }) => {
  let posts = 0;
  let release!: () => void;
  const held = new Promise<void>((resolve) => (release = resolve));
  await page.route('**/api/agent-templates', async (route) => {
    if (route.request().method() !== 'POST') return route.fallback();
    posts++;
    // Hold the first save so the dialog can be cancelled while it is in flight.
    if (posts === 1) await held;
    await route.fallback();
  });
  await page.goto('/');
  await expect(page.getByTestId('replay-time')).toBeVisible();
  await page.getByRole('button', { name: 'AI', exact: true }).click();
  await page.getByRole('button', { name: 'Templates' }).click();
  const dialog = page.getByRole('dialog');
  await expect(dialog.getByTestId('template-row').first()).toBeVisible();

  const template = (name: string) => ({ name, description: '', strategy: 'Cancel test', timeframe: '15m', intervalSec: 900, executionMode: 'SIGNAL', risk: { maxLeverage: 2, maxRiskPerTradePct: 0.25, maxDailyLossPct: 1, maxOpenPositions: 1, requireStopLoss: true, maxQuoteAgeSec: 30, maxNotional: 1000 }, useNews: false, allowTrailingStop: false });
  const file = { format: 'mochiprep.agent-templates', version: 1, templates: [template('Cancel A'), template('Cancel B'), template('Cancel C')] };
  await dialog.getByRole('button', { name: 'Import', exact: true }).click();
  await dialog.getByLabel('Template export text').fill(JSON.stringify(file));
  await dialog.getByRole('button', { name: 'Import', exact: true }).click();
  await expect.poll(() => posts).toBe(1);
  await dialog.getByRole('button', { name: 'Cancel' }).click();
  release();

  await expect(page.getByText('Import cancelled: 2 templates not imported')).toBeVisible();
  await expect(dialog.getByTestId('template-row').filter({ hasText: 'Cancel A' })).toHaveCount(1);
  await expect(dialog.getByTestId('template-row').filter({ hasText: /Cancel [BC]/ })).toHaveCount(0);
  expect(posts).toBe(1);
});
