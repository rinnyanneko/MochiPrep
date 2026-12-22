import { expect, test, type Page } from '@playwright/test';

// Without an error boundary React removes the whole interface when one component throws, which
// leaves only the dark background until a reload.

const HISTORY_CHUNK = /\/src\/pages\/History\.tsx/;
const open = async (page: Page) => {
  await page.goto('/#dashboard');
  await expect(page.getByTestId('app-version')).toBeVisible();
};
const history = (page: Page) => page.getByRole('button', { name: 'History', exact: true });

test('a page whose file an update replaced loads after one reload', async ({ page }) => {
  await open(page);
  let loads = 0;
  page.on('load', () => loads++);
  // The open page asks for the old build's file; the reloaded one asks for a file that exists.
  await page.route(HISTORY_CHUNK, (route) => route.fulfill({ status: 404, json: { error: 'Not found' } }), { times: 1 });
  await history(page).click();
  await expect(page.getByRole('heading', { name: 'History', exact: true })).toBeVisible();
  expect(loads).toBe(1);
});

test('a page that still cannot load says so, keeps the shell and does not reload forever', async ({ page }) => {
  await open(page);
  let loads = 0;
  page.on('load', () => loads++);
  await page.route(HISTORY_CHUNK, (route) => route.fulfill({ status: 404, json: { error: 'Not found' } }));
  await history(page).click();
  await expect(page.getByTestId('page-error')).toBeVisible();
  await expect(page.getByRole('button', { name: /^Stop all agents/ }).first()).toBeVisible();
  expect(loads).toBe(1);

  await page.getByRole('button', { name: 'Settings', exact: true }).click();
  await expect(page.getByTestId('time-zone')).toBeVisible();
});

test('a part of a page that still cannot load does not reload forever either', async ({ page }) => {
  await open(page);
  let loads = 0;
  page.on('load', () => loads++);
  // The AI page around the arena loads each time, which must not count as the arena's success.
  await page.route(/\/src\/pages\/Arena\.tsx/, (route) => route.fulfill({ status: 404, json: { error: 'Not found' } }));
  await page.evaluate(() => { location.hash = 'ai/arena'; });
  await expect(page.getByTestId('page-error')).toBeVisible();
  expect(loads).toBe(1);
});

test('a page that could not load does not reload another one opened meanwhile', async ({ page }) => {
  await open(page);
  let loads = 0;
  page.on('load', () => loads++);
  let answer = () => {};
  const held = new Promise<void>((resolve) => { answer = resolve; });
  await page.route(HISTORY_CHUNK, (route) => route.fulfill({ status: 404, json: { error: 'Not found' } }));
  const asked = page.waitForRequest((request) => new URL(request.url()).pathname === '/');
  await page.route((url) => url.pathname === '/', async (route) => {
    await held;
    await route.fulfill({ body: 'ok' });
  }, { times: 1 });
  await history(page).click();
  await asked;
  await page.getByRole('button', { name: 'Settings', exact: true }).click();
  await expect(page.getByTestId('time-zone')).toBeVisible();
  const answered = page.waitForResponse((response) => new URL(response.url()).pathname === '/');
  answer();
  await answered;
  // A later answer reaches the page after the held one, so the decision not to reload is made by then.
  await page.evaluate(async () => { await (await fetch('/')).text(); });
  await expect(page.getByTestId('time-zone')).toBeVisible();
  // History kept its error, which a reload would have cleared.
  await history(page).click();
  await expect(page.getByTestId('page-error')).toBeVisible();
  expect(loads).toBe(0);
});

test('a page that throws while rendering leaves the shell and the other pages working', async ({ page }) => {
  // An account without its balance: any data a page did not expect.
  await page.route('**/api/accounts', (route) => route.fulfill({ json: [{ id: 'x', name: 'X', source: 'REPLAY', venue: 'PAPER' }] }));
  await page.goto('/#dashboard');
  await expect(page.getByTestId('page-error')).toBeVisible();
  await expect(page.getByRole('button', { name: /^Stop all agents/ }).first()).toBeVisible();

  await page.getByRole('button', { name: 'Settings', exact: true }).click();
  await expect(page.getByTestId('time-zone')).toBeVisible();
});
