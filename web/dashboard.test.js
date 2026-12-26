import test from 'node:test';
import { createServer } from 'node:http';
import assert from 'node:assert/strict';
import { generateKeyPairSync, sign, randomBytes, createHash, createHmac } from 'node:crypto';
import { createDashboard } from './src/lib/server/dashboard.js';

const issuer = 'https://id.example/application/o/tidetable/';
const origin = 'https://dashboard.example';
const random = () => randomBytes(32).toString('hex');
const env = {
  TK_TIDEPOOL_URL: 'https://pool.example', ORIGIN: origin, AUTHENTIK_ISSUER: issuer, AUTHENTIK_CLIENT_ID: 'dashboard',
  AUTHENTIK_CLIENT_SECRET: random(), BETTER_AUTH_SECRET: random(),
  TK_CORE_URL: 'https://core.example', TK_DASHBOARD_KEY: random(), TK_AUTH_DB: ':memory:'
};

test('OIDC callback, session, proxy and logout', async t => {
  const { publicKey, privateKey } = generateKeyPairSync('rsa', { modulusLength: 2048 });
  const encode = obj => Buffer.from(JSON.stringify(obj)).toString('base64url');
  let nonce, claims, principal, revoked = false, logouts = 0;
  const operator = { id: 'op-1', display_name: 'Sam', password_change_required: false, role: 'owner' };
  const poolToken = random();
  const password = random();
  const browserFetch = globalThis.fetch;
  t.mock.method(globalThis, 'fetch', async (input, init) => {
    const req = new Request(input, init);
    const url = req.url;
    if (url === issuer + '.well-known/openid-configuration') return Response.json({
      issuer, authorization_endpoint: issuer + 'authorize', token_endpoint: issuer + 'token',
      jwks_uri: issuer + 'keys', id_token_signing_alg_values_supported: ['RS256']
    });
    if (url === issuer + 'keys') return Response.json({
      keys: [{ ...publicKey.export({ format: 'jwk' }), kid: 'test', alg: 'RS256' }]
    });
    if (url === issuer + 'token') {
      const now = Math.floor(Date.now() / 1000);
      const content = encode({ alg: 'RS256', kid: 'test' }) + '.' + encode({
        iss: issuer, aud: 'dashboard', sub: 'sam', iat: now, exp: now + 600, nonce, ...claims
      });
      const signature = sign('sha256', Buffer.from(content), privateKey).toString('base64url');
      return Response.json({ access_token: 'access', token_type: 'Bearer', id_token: content + '.' + signature });
    }
    if (url.startsWith(env.TK_TIDEPOOL_URL + '/v1/pool/')) {
      if (url.endsWith('/login')) {
        const credentials = await req.json();
        if (credentials.password !== password) return new Response(null, { status: 401 });
        return Response.json({ token: poolToken, user: operator, must_change_password: false });
      }
      assert.equal(req.headers.get('authorization'), 'Bearer ' + poolToken);
      if (url.endsWith('/logout')) { logouts++; return new Response(null, { status: 204 }); }
      assert.ok(url.endsWith('/me'));
      if (revoked) return new Response(null, { status: 401 });
      return Response.json({ user: operator, organization: { id: 'org-1' } });
    }
    assert.ok(url.startsWith(env.TK_CORE_URL + '/api/'));
    assert.equal(req.headers.get('authorization'), null);
    assert.equal(req.headers.get('cookie'), null);
    const [payload, proof] = req.headers.get('x-tidetable-proof').split('.');
    const message = [req.method, url.slice(env.TK_CORE_URL.length), payload];
    if (req.method === 'POST') {
      assert.ok(['/api/admin/access', '/api/credentials'].includes(new URL(url).pathname));
      assert.ok(JSON.parse(Buffer.from(payload, 'base64url')).nonce);
      message.push(createHash('sha256').update(await req.text()).digest('hex'));
    }
    assert.equal(proof, createHmac('sha256', env.TK_DASHBOARD_KEY)
      .update(message.join('\n')).digest('hex'));
    principal = JSON.parse(Buffer.from(payload, 'base64url')).sub;
    return Response.json({ projects: [] });
  });
  let handle;
  if (process.env.TEST_DASHBOARD_BUILD === '1') {
    Object.assign(process.env, env);
    const { handler } = await import('./build/handler.js');
    const server = createServer(handler);
    await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
    t.after(() => server.close());
    handle = async ({ event: { url, request } }) => browserFetch(
      'http://127.0.0.1:' + server.address().port + url.pathname + url.search,
      { method: request.method, headers: request.headers, redirect: 'manual',
        body: request.body ? await request.text() : undefined }
    );
  } else {
    handle = await createDashboard(env);
  }
  const jar = new Map();
  async function send(path, method = 'GET', from = origin, body) {
    const url = new URL(path, origin);
    const cookie = [...jar].map(([k, v]) => k + '=' + v).join('; ');
    const request = new Request(url, { method, body, headers: { origin: from, cookie,
      ...(typeof body === 'string' ? { 'content-type': 'application/json' } : {}),
      'X-TideTable-Proof': 'forged', Authorization: 'Bearer bogus' } });
    const res = await handle({ event: { url, request, locals: {} }, resolve: () => new Response('page') });
    for (const item of res.headers.getSetCookie()) {
      const [k, v] = item.split(';')[0].split('=');
      if (v) jar.set(k, v);
      else jar.delete(k);
    }
    for (const secret of [password, poolToken, env.AUTHENTIK_CLIENT_SECRET])
      assert.ok(!JSON.stringify([...res.headers]).includes(secret));
    return res;
  }
  async function login(overrides) {
    claims = overrides;
    const start = await send('/login', 'POST');
    assert.equal(start.status, 303);
    const auth = new URL(start.headers.get('location'));
    nonce = auth.searchParams.get('nonce');
    assert.ok(nonce && auth.searchParams.get('code_challenge'));
    assert.equal(auth.searchParams.get('redirect_uri'), origin + '/api/auth/callback/authentik');
    await send('/api/auth/callback/authentik?code=abc&state=' + auth.searchParams.get('state'));
    return (await send('/api/projects')).status;
  }
  assert.equal((await send('/api/projects')).status, 401);
  assert.equal((await send('/login', 'POST', 'https://other.example')).status, 403);
  assert.equal((await send('/api/auth/callback/authentik?code=test&state=invalid')).status, 303);
  assert.equal((await send('/api/projects')).status, 401);
  assert.equal(await login({ email: 'sam@example.org' }), 200);
  assert.equal(principal, createHash('sha256').update(JSON.stringify([issuer, 'sam'])).digest('hex'));
  const first = principal;
  assert.equal((await send('/api/credentials', 'POST', 'https://foreign.example', '{}')).status, 403);
  const inventory = await send('/api/credentials', 'POST', origin, '{"action":"list"}');
  assert.equal(inventory.status, 200);
  assert.equal(inventory.headers.get('cache-control'), 'private, no-store');
  assert.equal((await send('/api/credentials')).status, 404);
  if (process.env.TEST_DASHBOARD_BUILD === '1') {
    const signin = await (await send('/login')).text();
    assert.ok(signin.includes('Sign in with Tidepool') && signin.includes('Sign in with Authentik'));
    const html = await (await send('/')).text();
    assert.ok(html.includes(first) && html.includes('Sign out'));
    for (const secret of [env.TK_DASHBOARD_KEY, env.BETTER_AUTH_SECRET, env.AUTHENTIK_CLIENT_SECRET])
      assert.ok(!html.includes(secret));
  }
  assert.equal((await send('/logout', 'POST', 'https://other.example')).status, 403);
  assert.equal((await send('/api/stream?slugs=a')).status, 200);
  assert.equal((await send('/api/a/start', 'POST')).status, 405);
  const previous = new Map(jar);
  assert.equal((await send('/logout', 'POST')).status, 303);
  for (const [k, v] of previous) jar.set(k, v);
  assert.equal((await send('/api/projects')).status, 401);
  const tideLogin = pass => send('/login/tidepool', 'POST', origin,
    new URLSearchParams({ email: 'sam@example.org', password: pass }));
  assert.equal((await tideLogin('bad')).headers.get('location'), '/login?error=1');
  assert.equal((await tideLogin(password)).headers.get('location'), '/');
  assert.equal((await send('/api/projects')).status, 200);
  assert.equal(principal, createHash('sha256').update(JSON.stringify([
    'tidepool:' + env.TK_TIDEPOOL_URL, 'org-1', 'op-1'
  ])).digest('hex'));
  assert.notEqual(principal, first);
  assert.equal((await send('/api/admin/access', 'POST', 'https://other.example', '{}')).status, 403);
  assert.equal((await send('/api/admin/access', 'POST', origin, '{"action":"accept"}')).status, 200);
  assert.equal((await send('/logout', 'POST')).status, 303);
  assert.equal(logouts, 1);
  assert.equal((await send('/api/projects')).status, 401);
  assert.equal((await tideLogin(password)).headers.get('location'), '/');
  revoked = true;
  assert.equal((await send('/api/projects')).status, 401);
  await send('/logout', 'POST');
  assert.equal(await login({ iss: 'https://wrong.example/' }), 401);
  assert.equal(await login({ aud: 'wrong-client' }), 401);
  assert.equal(await login({ nonce: 'wrong' }), 401);
  assert.equal(await login({ exp: 1 }), 401);
  assert.equal(await login({ email: 'changed@example.org' }), 200);
  assert.equal(principal, first);
  assert.equal((await send('/logout', 'POST')).status, 303);
  assert.equal(await login({ sub: 'another', email: 'changed@example.org' }), 200);
  assert.notEqual(principal, first);
  const now = Date.now();
  t.mock.timers.enable({ apis: ['Date'], now: now + 3600000 });
  const renewed = await send('/api/projects');
  assert.equal(renewed.status, 200);
  assert.ok(renewed.headers.getSetCookie().length);
  t.mock.timers.tick(9 * 3600000);
  assert.equal((await send('/api/projects')).status, 401);
});

test('Tidepool can run independently and is absent when disabled', async t => {
  const config = { ...env, AUTHENTIK_ISSUER: '', AUTHENTIK_CLIENT_ID: '', AUTHENTIK_CLIENT_SECRET: '' };
  const handle = await createDashboard(config);
  const url = new URL('/login', origin);
  const event = { url, request: new Request(url), locals: {} };
  await handle({ event, resolve: () => new Response(null) });
  assert.deepEqual(event.locals.providers, { oidc: false, poolUrl: env.TK_TIDEPOOL_URL });
  await assert.rejects(createDashboard({ ...config, TK_TIDEPOOL_URL: 'http://pool.example' }));
  t.mock.method(globalThis, 'fetch', async () => Response.json({
    issuer, authorization_endpoint: issuer + 'authorize', token_endpoint: issuer + 'token',
    jwks_uri: issuer + 'keys', id_token_signing_alg_values_supported: ['RS256']
  }));
  const disabled = await createDashboard({ ...env, TK_TIDEPOOL_URL: '' });
  event.url = new URL('/login/tidepool', origin);
  event.request = new Request(event.url, { method: 'POST', headers: { origin } });
  assert.equal((await disabled({ event })).status, 405);
});
