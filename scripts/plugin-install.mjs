// Installs a third-party plugin package into a running mochi-server through its API, as the owner
// would in Settings: upload it, then approve its key with the typed `TRUST <KEYID>`. Used by the
// memory gate and by `pnpm dev`, each with a key of its own; neither key is ever official.
//
// An upload under a key approved before installs at once, with no approval asked.

/** The JSON answer to one API call, or an error naming the route and the server's own error. */
async function call(port, token, path, { body, type }) {
  const response = await fetch(`http://127.0.0.1:${port}${path}`, {
    method: 'POST',
    // No Origin header: Node's fetch sends none, so the guard checks only the host and the token.
    headers: { authorization: `Bearer ${token}`, 'content-type': type },
    body,
    signal: AbortSignal.timeout(120_000),
  });
  const text = await response.text();
  let answer;
  try {
    answer = JSON.parse(text);
  } catch {
    answer = { error: text.slice(0, 200) };
  }
  if (!response.ok) throw new Error(`${path} answered ${response.status}: ${answer.error ?? text.slice(0, 200)}`);
  return answer;
}

/** The session token of the server on `port`. */
export async function sessionToken(port) {
  const response = await fetch(`http://127.0.0.1:${port}/api/session`, { signal: AbortSignal.timeout(30_000) });
  if (!response.ok) throw new Error(`/api/session answered ${response.status}`);
  return (await response.json()).token;
}

/** Uploads `packageText` and approves it if the server holds it; resolves to the installed plugin. */
export async function installThirdParty(port, packageText) {
  const token = await sessionToken(port);
  const upload = await call(port, token, '/api/exchange-plugins/upload', {
    body: packageText,
    type: 'application/octet-stream',
  });
  if (upload.installed) return upload.installed;
  const { pending } = upload;
  if (!pending?.token || !pending?.keyId) throw new Error('the upload was neither installed nor held for approval');
  const approved = await call(port, token, '/api/exchange-plugins/approve', {
    body: JSON.stringify({ token: pending.token, confirmation: `TRUST ${pending.keyId}` }),
    type: 'application/json',
  });
  return approved.installed;
}
