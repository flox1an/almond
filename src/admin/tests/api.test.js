import { beforeEach, describe, it } from 'node:test';
import assert from 'node:assert/strict';

function createStorage() {
  const map = new Map();
  return {
    getItem: (k) => (map.has(k) ? map.get(k) : null),
    setItem: (k, v) => map.set(k, String(v)),
    removeItem: (k) => map.delete(k),
  };
}

function jsonResponse(body, status = 200) {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json' },
  });
}

globalThis.sessionStorage = createStorage();
globalThis.location = { origin: 'https://almond.example' };

const {
  ApiError,
  api,
  challenge,
  clearSigner,
  endSession,
  getSession,
  getSigner,
  invalidate,
  keepSession,
  latest,
  setOnSessionExpired,
  setPubkey,
  setSigner,
  storedSession,
} = await import('../lib/api.js');

const future = () => Math.floor(Date.now() / 1000) + 3600;

beforeEach(() => {
  globalThis.sessionStorage = createStorage();
  keepSession(null);
  clearSigner();
  setPubkey('');
  setOnSessionExpired(async () => {});
});

describe('session persistence', () => {
  it('stores and retrieves valid session', () => {
    const s = { token: 'tok-1', expires_at: future(), via: 'extension' };
    keepSession(s);
    assert.deepEqual(getSession(), s);
    assert.deepEqual(storedSession(), s);
    keepSession(null);
    assert.equal(getSession(), null);
    assert.equal(storedSession(), null);
  });

  it('rejects expired or corrupt stored sessions', () => {
    sessionStorage.setItem('almond-session', JSON.stringify({ token: 'old', expires_at: 100 }));
    assert.equal(storedSession(), null);
    sessionStorage.setItem('almond-session', '{not-json');
    assert.equal(storedSession(), null);
  });
});

describe('api() requests and NIP-98 signing', () => {
  it('sends Bearer token on normal GET requests', async () => {
    keepSession({ token: 'secret-tok', expires_at: future() });
    let seenAuth = '';
    globalThis.fetch = async (url, init) => {
      assert.equal(url, '/admin/api/status');
      seenAuth = init.headers.Authorization;
      return jsonResponse({ blob_count: 3 });
    };
    const data = await api('/admin/api/status');
    assert.equal(seenAuth, 'Bearer secret-tok');
    assert.deepEqual(data, { blob_count: 3 });
  });

  it('parses JSON errors and plain text errors into ApiError', async () => {
    keepSession({ token: 'tok', expires_at: future() });
    globalThis.fetch = async () => jsonResponse({ error: 'denied' }, 403);
    await assert.rejects(() => api('/admin/api/status'), (e) => e instanceof ApiError && e.status === 403 && e.message === 'denied');

    globalThis.fetch = async () => new Response('boom', { status: 500, headers: { 'content-type': 'text/plain' } });
    await assert.rejects(() => api('/admin/api/status'), (e) => e instanceof ApiError && e.status === 500 && e.message === 'boom');
  });

  it('clears session and calls onExpired on 401 without signer', async () => {
    keepSession({ token: 'expired', expires_at: future() });
    let expiredCalled = false;
    setOnSessionExpired(async () => { expiredCalled = true; });
    globalThis.fetch = async () => jsonResponse({ error: 'unauthorized' }, 401);

    await assert.rejects(() => api('/admin/api/status'), /session has ended/);
    assert.equal(expiredCalled, true);
    assert.equal(getSession(), null);
  });

  it('renews session once on 401 when signer is connected', async () => {
    keepSession({ token: 'old', expires_at: future(), via: 'bunker' });
    const fakeSigner = { signEvent: async (ev) => ({ ...ev, id: '1', sig: '2', pubkey: 'a'.repeat(64) }), close() {} };
    setSigner(fakeSigner);
    const calls = [];
    globalThis.fetch = async (url, init) => {
      calls.push([url, init.method || 'GET', init.headers?.Authorization]);
      if (url === '/admin/api/challenge') return jsonResponse({ challenge: 'chal-1' });
      if (url === 'https://almond.example/admin/api/session') return jsonResponse({ token: 'renewed', expires_at: future() });
      if (init.headers?.Authorization === 'Bearer old') return jsonResponse({ error: 'expired' }, 401);
      return jsonResponse({ ok: true });
    };

    const data = await api('/admin/api/status');
    assert.deepEqual(data, { ok: true });
    assert.equal(getSession().token, 'renewed');
    assert.equal(calls.filter(([u]) => u.endsWith('/session')).length, 1);
  });

  it('signs mutating requests with NIP-98 payload hash and challenge', async () => {
    let signedEvent = null;
    const fakeSigner = {
      signEvent: async (ev) => {
        signedEvent = ev;
        return { ...ev, id: 'id', sig: 'sig', pubkey: 'a'.repeat(64) };
      },
      close() {},
    };
    globalThis.fetch = async (url, init) => {
      if (url === '/admin/api/challenge') return jsonResponse({ challenge: 'ch-xyz' });
      assert.equal(url, 'https://almond.example/admin/api/actions');
      assert.equal(init.method, 'POST');
      assert.equal(init.headers['Content-Type'], 'application/json');
      assert.ok(init.headers.Authorization.startsWith('Nostr '));
      return jsonResponse({ results: [{ ok: true }] });
    };

    const res = await api('/admin/api/actions', 'POST', { action: 'quarantine' }, fakeSigner);
    assert.deepEqual(res, { results: [{ ok: true }] });
    assert.equal(signedEvent.kind, 27235);
    const tags = Object.fromEntries(signedEvent.tags.map(([k, v]) => [k, v]));
    assert.equal(tags.u, 'https://almond.example/admin/api/actions');
    assert.equal(tags.method, 'POST');
    assert.equal(tags.challenge, 'ch-xyz');
    assert.match(tags.payload, /^[0-9a-f]{64}$/);
  });

  it('uses NIP-98 for /admin/withdraw GET requests', async () => {
    let signed = false;
    const fakeSigner = {
      signEvent: async (ev) => { signed = true; return { ...ev, id: '1', sig: '2', pubkey: 'a'.repeat(64) }; },
      close() {},
    };
    globalThis.fetch = async () => jsonResponse({ status: 'paid' });
    await api('/admin/withdraw/req-1', 'GET', undefined, fakeSigner);
    assert.equal(signed, true);
  });

  it('throws when challenge endpoint fails', async () => {
    globalThis.fetch = async () => new Response('fail', { status: 503 });
    await assert.rejects(() => challenge(), /authorization challenge/);
  });

  it('swallows network errors in endSession', async () => {
    globalThis.fetch = async () => { throw new Error('offline'); };
    await assert.doesNotReject(() => endSession({ token: 'tok' }));
  });
});

describe('latest() race guard and clearSigner()', () => {
  it('returns only newest response and respects invalidate()', async () => {
    keepSession({ token: 'tok', expires_at: future() });
    let resolveFirst;
    let resolveSecond;
    const p1 = latest('blobs', new Promise((r) => { resolveFirst = r; }));
    const p2 = latest('blobs', new Promise((r) => { resolveSecond = r; }));
    resolveSecond('second');
    resolveFirst('first');
    assert.equal(await p2, 'second');
    assert.equal(await p1, null);

    let resolveThird;
    const p3 = latest('blobs', new Promise((r) => { resolveThird = r; }));
    invalidate('blobs');
    resolveThird('third');
    assert.equal(await p3, null);
  });

  it('closes and clears active signer', () => {
    let closed = false;
    setSigner({ close: () => { closed = true; } });
    clearSigner();
    assert.equal(closed, true);
    assert.equal(getSigner(), null);
  });
});
