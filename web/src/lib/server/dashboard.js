import { createHash, createHmac, randomUUID } from 'node:crypto';
import { tidepoolConnector } from './tidepool.js';
import { DatabaseSync } from 'node:sqlite';
import { betterAuth } from 'better-auth';
import { getMigrations } from 'better-auth/db/migration';
import { genericOAuth } from 'better-auth/plugins/generic-oauth';

export async function createDashboard(env) {
  const { ORIGIN: origin, AUTHENTIK_ISSUER: issuer, AUTHENTIK_CLIENT_ID: clientId,
    AUTHENTIK_CLIENT_SECRET: clientSecret, BETTER_AUTH_SECRET: secret,
    TK_DASHBOARD_KEY: key, TK_CORE_URL: core, TK_AUTH_DB: filename } = env;
  const poolUrl = env.TK_TIDEPOOL_URL;
  const oidc = Boolean(clientId && clientSecret && issuer);
  if (!origin || (!oidc && !poolUrl) || !core || !filename ||
      !(secret?.length >= 32) || !(key?.length >= 32) || key === secret ||
      new URL(origin).origin !== origin || !origin.startsWith('https://') ||
      (oidc && (!issuer.startsWith('https://') || !issuer.endsWith('/')))) {
    throw new Error('Invalid dashboard configuration');
  }
  const database = new DatabaseSync(filename);
  const pool = poolUrl && tidepoolConnector(poolUrl, database, secret);
  const options = {
    baseURL: origin, database, secret,
    account: { accountLinking: { enabled: false }, encryptOAuthTokens: true },
    session: { expiresIn: 28800, updateAge: 1800 },
    plugins: [pool?.plugin, oidc && genericOAuth({ config: [{
      providerId: 'authentik', clientId, clientSecret,
      discoveryUrl: issuer + '.well-known/openid-configuration',
      requireIdTokenVerification: true, pkce: true,
      scopes: ['openid', 'profile', 'email'],
      // Better Auth verifies the signature, audience and nonce before this hook.
      // Pin the configured issuer as well as the discovery document's issuer.
      async getUserInfo({ idToken }) {
        if (!idToken) return null;
        const { iss, sub, name, exp, aud, azp } = JSON.parse(
          Buffer.from(idToken.split('.')[1], 'base64url').toString());
        if (iss !== issuer || typeof sub !== 'string' || !sub.trim() ||
            !Number.isFinite(exp) || exp <= Date.now() / 1000 ||
            (Array.isArray(aud) && aud.length > 1 && !azp) || (azp && azp !== clientId)) return null;
        const id = JSON.stringify([iss, sub]);
        // Better Auth requires a unique email. Keep mutable contact information
        // out of account matching, even when an address gets reassigned.
        return { id, sub: id, name: name || 'TideTable user', email: principalId(id) + '@identity.invalid' };
      }
    }] })].filter(Boolean)
  };
  await (await getMigrations(options)).runMigrations();
  if (pool) database.exec(`
    PRAGMA foreign_keys=ON;
    CREATE TABLE IF NOT EXISTS pool_session (
      id TEXT PRIMARY KEY REFERENCES session(id) ON DELETE CASCADE, token TEXT NOT NULL
    )`);
  const account = database.prepare(
    "SELECT accountId, providerId FROM account WHERE userId = ?"
  );
  const auth = betterAuth(options);
  await auth.$context;

  return async function handle({ event, resolve }) {
    const { url, request } = event;
    const path = url.pathname;
    if (url.origin !== origin) return new Response(null, { status: 403 });
    const headers = new Headers({ cookie: request.headers.get('cookie') || '' });
    const signedPost = request.method === 'POST' &&
      (path === '/api/admin/access' || path === '/api/credentials');
    if (request.method === 'POST' && request.headers.get('origin') !== origin)
      return new Response(null, { status: 403 });
    if (request.method === 'POST' && !signedPost) {
      const tide = path === '/login/tidepool' && pool;
      const login = path === '/login' && oidc;
      if (!login && !tide && path !== '/logout') return new Response(null, { status: 405 });
      if (pool && path === '/logout') {
        const current = await auth.api.getSession({ headers });
        const row = current && account.get(current.user.id);
        if (row?.providerId === 'tidepool') await pool.verify(current.session, row.accountId, true);
      }
      let body = {};
      if (tide) {
        if (!request.headers.get('content-type')?.startsWith('application/x-www-form-urlencoded'))
          return new Response(null, { status: 415 });
        const fields = await request.formData();
        body = { email: fields.get('email'), password: fields.get('password') };
      }
      headers.set('origin', origin);
      headers.set('content-type', 'application/json');
      const response = await auth.handler(new Request(origin + '/api/auth/' +
        (login ? 'sign-in/social' : tide ? 'sign-in/tidepool' : 'sign-out'), {
        method: 'POST', headers,
        body: JSON.stringify(login ? { provider: 'authentik', callbackURL: origin + '/',
          errorCallbackURL: origin + '/login?error=1' } : body)
      }));
      if (tide) {
        const accepted = response.ok && (await response.json()).ok === true;
        return redirect(accepted ? '/' : '/login?error=1', response.headers);
      }
      if (!response.ok) return new Response('Authentication failed', { status: 401 });
      const location = login ? (await response.json()).url : '/login';
      return redirect(location, response.headers);
    }
    if (!signedPost && request.method !== 'GET') return new Response(null, { status: 405 });
    if (oidc && path === '/api/auth/callback/authentik') {
      const response = await auth.handler(new Request(origin + path + url.search, { headers }));
      return redirect(response.headers.get('location') || '/login?error=1', response.headers);
    }
    if (path === '/login') {
      event.locals.providers = { oidc, poolUrl };
      return resolve(event);
    }
    const session = await auth.handler(new Request(origin + '/api/auth/get-session', { headers }));
    const data = session.ok && await session.json();
    const proxy = path.startsWith('/api/');
    const row = data?.user && account.get(data.user.id);
    const identity = row?.accountId;
    const source = identity && JSON.parse(identity)[0];
    const valid = row?.providerId === 'tidepool'
      ? pool && await pool.verify(data.session, identity)
      : oidc && row?.providerId === 'authentik' && source === issuer;
    if (!valid) {
      return proxy ? new Response(null, { status: 401 }) : redirect('/login', session.headers);
    }
    let response;
    if (proxy) {
      if (!signedPost && path !== '/api/admin/access' && !/^\/api\/(projects|stream|[\w.-]+\/(list|sessions|ready|history))$/.test(path))
        return new Response(null, { status: 404 });
      const target = path + url.search;
      let body;
      if (signedPost) {
        if (request.headers.get('content-type') !== 'application/json')
          return new Response(null, { status: 415 });
        body = await request.text();
        if (Buffer.byteLength(body) > 8192) return new Response(null, { status: 413 });
      }
      const exp = Math.floor(Math.min(Date.now() + 30000, Date.parse(data.session.expiresAt)) / 1000);
      const payload = Buffer.from(JSON.stringify({
        iss: source, sub: principalId(identity), aud: 'tidetable-hub', exp,
        ...(signedPost ? { nonce: randomUUID() } : {})
      })).toString('base64url');
      const message = [request.method, target, payload];
      if (signedPost) message.push(createHash('sha256').update(body).digest('hex'));
      const mac = createHmac('sha256', key).update(message.join('\n')).digest('hex');
      const upstream = new Headers({ 'X-TideTable-Proof': payload + '.' + mac });
      const cursor = request.headers.get('last-event-id');
      if (cursor) upstream.set('Last-Event-ID', cursor);
      const result = await fetch(new URL(target, core), {
        method: request.method, body, headers: upstream, redirect: 'error', signal: request.signal
      });
      response = new Response(result.body, { status: result.status, headers: {
        'content-type': result.headers.get('content-type') || 'application/json',
        'x-accel-buffering': 'no'
      } });
    } else {
      event.locals.viewer = { name: data.user.name, id: principalId(identity) };
      response = await resolve(event);
    }
    response.headers.set('cache-control', 'private, no-store');
    for (const cookie of session.headers.getSetCookie()) response.headers.append('set-cookie', cookie);
    return response;
  };
}

function redirect(location, cookies) {
  const headers = new Headers({ location, 'cache-control': 'no-store' });
  for (const cookie of cookies.getSetCookie()) headers.append('set-cookie', cookie);
  return new Response(null, { status: 303, headers });
}

function principalId(identity) {
  return createHash('sha256').update(identity).digest('hex');
}
