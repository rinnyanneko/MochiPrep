import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { api, forgetToken } from '../src/lib/api';

let answer: () => Response;
beforeEach(() => {
  forgetToken();
  vi.stubGlobal('fetch', async (url: string) => (url === '/api/session' ? Response.json({ token: 'x' }) : answer()));
});
afterEach(() => vi.unstubAllGlobals());

it('fails a read whose answer was cut short, instead of passing on an empty object', async () => {
  answer = () => new Response('[{"id":"a1","na');
  await expect(api.get('/accounts')).rejects.toThrow('could not be read');
});

it('takes an answer without a body from a write', async () => {
  answer = () => new Response(null, { status: 204 });
  await expect(api.put('/settings')).resolves.toEqual({});
});

it('still reports a failure that has no JSON body', async () => {
  answer = () => new Response('Bad gateway', { status: 502 });
  await expect(api.get('/accounts')).rejects.toThrow('Request failed (502)');
});
