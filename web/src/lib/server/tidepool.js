import { createHash } from 'node:crypto';
import { createAuthEndpoint } from 'better-auth/api';
import { setSessionCookie } from 'better-auth/cookies';
import { symmetricDecrypt, symmetricEncrypt } from 'better-auth/crypto';

export function tidepoolConnector(origin, database, secret) {
  if (!origin.startsWith('https://') || new URL(origin).origin !== origin)
    throw new Error('TK_TIDEPOOL_URL must be an HTTPS origin');
  const issuer = 'tidepool:' + origin;
  const key = { key: secret };

  async function call(route, token, credentials) {
    const response = await fetch(origin + '/v1/pool/' + route, {
      method: route === 'me' ? 'GET' : 'POST',
      headers: token ? { authorization: 'Bearer ' + token } : { 'content-type': 'application/json' },
      body: credentials && JSON.stringify(credentials),
      signal: AbortSignal.timeout(6000), redirect: 'error'
    });
    if (!response.ok) throw new Error('Tidepool rejected request');
    return route === 'logout' ? null : response.json();
  }

  async function operator(token) {
    const { user, organization } = await call('me', token);
    if (!user?.id || !organization?.id || typeof user.id !== 'string' ||
        typeof organization.id !== 'string' || user.password_change_required !== false)
      throw new Error('Operator unavailable');
    return { accountId: JSON.stringify([issuer, organization.id, user.id]),
      name: user.display_name || 'Tidepool operator', id: user.id };
  }

  const plugin = {
    id: 'tidepool',
    endpoints: {
      signInTidepool: createAuthEndpoint('/sign-in/tidepool', { method: 'POST' }, async ctx => {
        const { email, password } = ctx.body;
        if (typeof email !== 'string' || !email || email.length > 320 ||
            typeof password !== 'string' || !password || password.length > 1024)
          return ctx.json({ error: 'Invalid credentials' }, { status: 400 });
        let token;
        try {
          const login = await call('login', null, { email, password });
          token = login.token;
          if (typeof token !== 'string' || !token || login.must_change_password !== false)
            throw new Error('Invalid login');
          const { accountId, name, id } = await operator(token);
          if (id !== login.user?.id) throw new Error('Operator mismatch');
          const adapter = ctx.context.internalAdapter;
          const account = { providerId: 'tidepool', accountId };
          const owner = await adapter.findAccountOwnerByKey(account);
          const { user } = owner ?? await adapter.createOAuthUser({
            name, emailVerified: false,
            email: createHash('sha256').update(accountId).digest('hex') + '@identity.invalid'
          }, account);
          const session = await adapter.createSession(user.id);
          const encrypted = await symmetricEncrypt({ ...key, data: token });
          database.prepare('INSERT INTO pool_session VALUES (?,?)').run(session.id, encrypted);
          await setSessionCookie(ctx, { session, user });
          return ctx.json({ ok: true });
        } catch {
          if (token) await call('logout', token).catch(() => {});
          return ctx.json({ error: 'Operator sign-in failed' }, { status: 401 });
        }
      })
    }
  };

  async function verify(session, identity, logout = false) {
    if (JSON.parse(identity)[0] !== issuer) return false;
    const entry = database.prepare('SELECT token FROM pool_session WHERE id=?').get(session.id);
    if (!entry) return false;
    try {
      const token = await symmetricDecrypt({ ...key, data: entry.token });
      if (logout) {
        await call('logout', token);
        return false;
      }
      return (await operator(token)).accountId === identity;
    } catch {
      return false;
    }
  }

  return { plugin, verify };
}
