// In-process dashboard. Only the interactive consent step is fixture-driven.
import assert from 'node:assert/strict';
import { randomBytes } from 'node:crypto';
import { spawnSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { createInterface } from 'node:readline';
import { createDashboard } from '../../web/src/lib/server/dashboard.js';

const random = () => randomBytes(32).toString('hex');
const origin = 'https://dashboard.example';
const host = '127.0.0.1:' + Number(process.env.TT_PORT);
const secret = random();
const issuer = 'https://' + host + '/application/o/tidetable/';
const redirect_uri = origin + '/api/auth/callback/authentik';
function issue(logins) {
  const input = 'params = ' + JSON.stringify({ logins, secret, redirect_uri }) + '\n' +
    readFileSync(new URL('./issue.py', import.meta.url), 'utf8');
  const result = spawnSync('docker', ['exec', '-i', process.env.TT_SERVER, 'ak', 'shell', '-c',
    'import sys; exec(sys.stdin.read())'], { input, encoding: 'utf8', timeout: 90000 });
  if (result.status !== 0) throw Error(result.stderr.slice(-900).replaceAll(secret, '[secret]'));
}
issue([]);
const send = globalThis.fetch;
let core;
// Simulate TLS termination on loopback, preserving discovery URLs and signatures.
globalThis.fetch = async (input, init) => {
  const req = new Request(input, init);
  const url = new URL(req.url);
  assert.ok([host, 'hub.invalid'].includes(url.host));
  const headers = new Headers(req.headers);
  headers.set('x-forwarded-proto', 'https');
  const target = url.host === host ? 'http://' + host : core;
  return send(target + url.pathname + url.search, { method: req.method, headers,
    body: req.body ? await req.text() : undefined, redirect: 'error' });
};
const dashboard = await createDashboard({
  ORIGIN: origin, AUTHENTIK_ISSUER: issuer, AUTHENTIK_CLIENT_ID: 'dashboard',
  AUTHENTIK_CLIENT_SECRET: secret, BETTER_AUTH_SECRET: random(), TK_AUTH_DB: ':memory:',
  TK_CORE_URL: 'https://hub.invalid', TK_DASHBOARD_KEY: process.env.TT_KEY
});
async function login(name) {
  const jar = new Map();
  async function request(path, body) {
    const url = new URL(path, origin);
    const cookie = [...jar].map(pair => pair.join('=')).join('; ');
    const request = new Request(url, { method: body ? 'POST' : 'GET', body: JSON.stringify(body),
      headers: { origin, cookie, 'content-type': 'application/json' } });
    const result = await dashboard({ event: { url, request, locals: {} },
      resolve: event => Response.json(event.locals.viewer) });
    for (const entry of result.headers.getSetCookie()) {
      const [key, value] = entry.split(';')[0].split('=');
      if (value) jar.set(key, value);
      else jar.delete(key);
    }
    return result;
  }
  const start = await request('/login', {});
  assert.equal(start.status, 303);
  const qs = new URL(start.headers.get('location')).searchParams;
  assert.equal(qs.get('redirect_uri'), redirect_uri);
  const code = random();
  return { request, grant: { name, code, challenge: qs.get('code_challenge'), nonce: qs.get('nonce') },
    async finish() {
      await request(redirect_uri + '?code=' + code + '&state=' + encodeURIComponent(qs.get('state')));
      const viewer = await request('/');
      assert.equal(viewer.status, 200);
      return (await viewer.json()).id;
    } };
}
const a = await login('Alice'), b = await login('Bob');
issue([a.grant, b.grant]);
const ids = [await a.finish(), await b.finish()];
assert.notEqual(...ids);
console.log(JSON.stringify(ids));
for await (const line of createInterface({ input: process.stdin })) {
  core = 'http://127.0.0.1:' + Number(line);
  const roles = async (user, body) => assert.equal((await user.request('/api/admin/access', body)).status, 200);
  await roles(a, { action: 'bootstrap', name: 'Alice' });
  await roles(a, { action: 'invite', name: 'Bob', target: ids[1] });
  await roles(b, { action: 'accept' });
  for (const [target, project] of [[ids[0], 'beta'], [ids[1], 'alpha']])
    await roles(a, { action: 'grant', role: 'Developer', project, target });
  assert.equal((await b.request('/api/alpha/list')).status, 200);
  assert.equal((await b.request('/api/beta/list')).status, 403);
  await roles(a, { action: 'revoke', target: ids[1], project: 'alpha' });
  assert.equal((await b.request('/api/alpha/list')).status, 403);
  break;
}
