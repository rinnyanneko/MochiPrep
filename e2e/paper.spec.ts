import { expect, test } from '@playwright/test';
import { freshAccount, freshAgent, removeAccount, removeAgent, stopAll, TRADING_NAV } from './seed';

const usdt = (text: string | null) => Number((text ?? '').replace(/[^\d.-]/g, ''));

test('a replay paper account trades end to end: order, trailing stop, close, ledger audit', async ({ page }) => {
  await page.goto('/');
  await expect(page.getByTestId('replay-time')).toBeVisible();
  await page.getByRole('button', { name: TRADING_NAV }).click();

  await page.getByRole('button', { name: 'New account' }).click();
  const create = page.getByRole('dialog');
  await create.getByPlaceholder('My paper account').fill('E2E paper');
  await create.getByRole('button', { name: 'Create' }).click();
  await expect(create).toHaveCount(0);
  await expect(page.getByLabel('Paper account')).toContainText('E2E paper');

  // Step the tape so there is an observed quote to fill against.
  const before = await page.getByTestId('replay-time').textContent();
  await page.getByRole('button', { name: 'Step 15 minutes' }).click();
  await expect(page.getByTestId('replay-time')).not.toHaveText(before ?? '');

  await page.getByRole('button', { name: 'Review LONG' }).click();
  await page.getByRole('button', { name: 'Place order' }).click();
  await expect(page.getByTestId('position-row')).toHaveCount(1);
  await expect(page.getByTestId('trailing-trigger')).toHaveCount(0);

  // An order against the position says it closes it, before it is placed.
  const ticket = page.getByTestId('order-ticket');
  await ticket.getByRole('button', { name: 'SHORT', exact: true }).click();
  await ticket.getByLabel('Order size').fill('100');
  await ticket.getByRole('button', { name: 'Review CLOSE LONG', exact: true }).click();
  await expect(page.getByRole('dialog', { name: 'Confirm CLOSE LONG BTCUSDT' })).toBeVisible();
  await page.getByRole('dialog').getByRole('button', { name: 'Cancel' }).click();
  await ticket.getByLabel('Order size').fill('5000');
  await expect(ticket.getByRole('button', { name: 'Review CLOSE LONG → OPEN SHORT', exact: true })).toBeVisible();

  await page.getByRole('button', { name: /^Edit stop and target for/ }).click();
  const dialog = page.getByRole('dialog');
  // A new row closes everything, starts at once and trails by percent: an ordinary trailing stop.
  await dialog.getByRole('button', { name: 'Add trailing stop' }).click();
  await dialog.getByLabel('Callback (%)').fill('1');
  await dialog.getByRole('button', { name: 'Save' }).click();
  await expect(dialog).toHaveCount(0);

  const trigger = page.getByTestId('trailing-trigger');
  await expect(trigger).toContainText(/Trail [\d,]+\.\d+/);
  // A 1% callback trails the long's best mark, so the trigger sits near mark x 0.99. The replay
  // may move between the two reads (and the peak can sit above the mark), so allow 0.2% of the
  // mark and re-read both until they agree.
  await expect(async () => {
    const mark = usdt(await page.getByTestId('position-row').locator('td').nth(4).textContent());
    const triggerPrice = usdt(await trigger.textContent());
    expect(triggerPrice).toBeLessThan(mark);
    expect(Math.abs(triggerPrice - mark * 0.99)).toBeLessThanOrEqual(mark * 0.002);
  }).toPass({ timeout: 10_000 });

  await page.getByRole('button', { name: 'Close', exact: true }).click();
  await expect(page.getByTestId('position-row')).toHaveCount(0);

  await page.getByRole('button', { name: 'History', exact: true }).click();
  await expect(page.getByTestId('ledger-audit')).toHaveText('Ledger balances match');

  // Account changes must remount the ticket and load only that account's preferences.
  await page.getByRole('button', { name: TRADING_NAV }).click();
  await page.getByTestId('order-ticket').getByRole('button', { name: 'SHORT', exact: true }).click();
  await page.getByLabel('Leverage', { exact: true }).fill('20');
  await page.getByRole('button', { name: 'New account' }).click();
  await page.getByRole('dialog').getByPlaceholder('My paper account').fill('Other paper');
  await page.getByRole('dialog').getByRole('button', { name: 'Create' }).click();
  await expect(page.getByTestId('order-ticket').getByRole('button', { name: 'LONG', exact: true })).toHaveAttribute('aria-pressed', 'true');
  await expect(page.getByLabel('Leverage', { exact: true })).toHaveValue('3');
  await page.getByLabel('Paper account').selectOption({ label: 'E2E paper' });
  await expect(page.getByTestId('order-ticket').getByRole('button', { name: 'SHORT', exact: true })).toHaveAttribute('aria-pressed', 'true');
  await expect(page.getByLabel('Leverage', { exact: true })).toHaveValue('20');
});

test('a paper account is deleted after a confirmation, but not while an agent trades it', async ({ page, request }) => {
  await freshAccount(request, 'Spare paper');
  const gone = await freshAccount(request, 'Gone paper');
  await freshAgent(request, 'Kept Mochi', 'momentum');
  await stopAll(request);
  await page.goto('/');
  await page.getByRole('button', { name: TRADING_NAV }).click();
  const picker = page.getByLabel('Paper account');
  const dialog = page.getByRole('dialog');
  // A confirmation open while another window deletes its account closes, instead of moving to the next account.
  await picker.selectOption({ label: 'Gone paper' });
  await page.getByRole('button', { name: 'Delete', exact: true }).click();
  await expect(dialog).toContainText('Delete Gone paper?');
  await removeAccount(request, gone);
  await expect(picker.locator('option', { hasText: 'Gone paper' })).toHaveCount(0);
  await expect(dialog).toHaveCount(0);

  await picker.selectOption({ label: 'Spare paper' });
  await page.getByRole('button', { name: 'Delete', exact: true }).click();
  await expect(dialog).toContainText('Delete Spare paper?');
  await dialog.getByRole('button', { name: 'Cancel' }).click();
  await expect(dialog).toHaveCount(0);
  await expect(picker.locator('option', { hasText: 'Spare paper' })).toHaveCount(1);

  await page.getByRole('button', { name: 'Delete', exact: true }).click();
  await dialog.getByRole('button', { name: 'Delete account' }).click();
  await expect(dialog).toHaveCount(0);
  await expect(picker.locator('option', { hasText: 'Spare paper' })).toHaveCount(0);
  await expect(picker).not.toHaveValue('');

  await picker.selectOption({ label: 'Kept Mochi account' });
  await page.getByRole('button', { name: 'Delete', exact: true }).click();
  await dialog.getByRole('button', { name: 'Delete account' }).click();
  await expect(page.getByText('Delete the agents using this account first')).toBeVisible();
  await expect(dialog).toBeVisible();
  await expect(picker.locator('option', { hasText: 'Kept Mochi account' })).toHaveCount(1);

  // Without its agent, the same account goes.
  await removeAgent(request, 'Kept Mochi');
  await dialog.getByRole('button', { name: 'Delete account' }).click();
  await expect(dialog).toHaveCount(0);
  await expect(picker.locator('option', { hasText: 'Kept Mochi account' })).toHaveCount(0);
});
