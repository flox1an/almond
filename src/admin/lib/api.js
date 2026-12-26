import { ExtensionSigner, NostrConnectSigner } from 'applesauce-signers';
import { RelayPool } from 'applesauce-relay';
import { $, ask, h, notice } from './dom.js';
import { originOf } from './format.js';

NostrConnectSigner.pool = new RelayPool();

// Signing in opens a session that can only read. Every change is signed on its
// own. The token lives in this tab only: uploaded pages share this origin, and a
// cookie would let them read the console.
const SESSION_KEY = 'almond-session';

let session = null;
let signer = null;
let mePubkey = '';
let renewal = null;
let onExpired = async () => {};
const generations = {};

export class ApiError extends Error {
  constructor(status, message) {
    super(message);
    this.status = status;
  }
}

export const getSession = () => session;
export const getSigner = () => signer;
export const setSigner = (next) => { signer = next; };
export const getPubkey = () => mePubkey;
export const setPubkey = (next) => { mePubkey = next; };
export const setOnSessionExpired = (fn) => { onExpired = fn; };

export function keepSession(next) {
  session = next;
  if (next) sessionStorage.setItem(SESSION_KEY, JSON.stringify(next));
  else sessionStorage.removeItem(SESSION_KEY);
}

export function storedSession() {
  try {
    const stored = JSON.parse(sessionStorage.getItem(SESSION_KEY));
    return stored?.token && stored.expires_at > Date.now() / 1000 ? stored : null;
  } catch {
    return null;
  }
}

export function clearSigner() {
  signer?.close?.();
  signer = null;
}

export const bunker = (uri) =>
  NostrConnectSigner.fromBunkerURI(uri.trim(), {
    permissions: NostrConnectSigner.buildSigningPermissions([27235, 24242]),
    onAuth: async (url) => {
      notice('Your signer asks for approval: ');
      const safe = originOf(url)?.startsWith('https://');
      $('notice').append(safe ? h('a', { href: url, target: '_blank', rel: 'noopener noreferrer' }, url) : url);
    },
  });

/** The signer for a change. After a page reload it has to be connected again. */
export async function needSigner() {
  if (signer) return signer;
  let candidate;
  if (session?.via === 'extension' && window.nostr) candidate = new ExtensionSigner();
  else {
    const uri = await ask({
      title: 'Connect your signer again',
      body: 'You are still signed in, but changes need a signature. Paste the bunker address of your remote signer.',
      label: 'Bunker address',
      confirm: 'Connect',
    });
    if (!uri) throw new Error('Nothing was changed: no signer is connected.');
    candidate = await bunker(uri);
  }
  if ((await candidate.getPublicKey()) !== mePubkey) {
    candidate.close?.();
    throw new Error('Your signer now uses a different key than the one you signed in with. Switch back, or disconnect and sign in again.');
  }
  signer = candidate;
  return signer;
}

export const endSession = ({ token }) =>
  fetch('/admin/api/session', { method: 'DELETE', headers: { Authorization: `Bearer ${token}` } }).catch(() => {});

/** Sign in again once when the session has ended, however many requests notice. */
function renewSession() {
  renewal ||= (async () => {
    const [as, via] = [signer, session?.via];
    try {
      const next = await api('/admin/api/session', 'POST', undefined, as);
      if (signer === as) keepSession({ ...next, via });
      else {
        // Disconnected while the signer was asking.
        await endSession(next);
        throw new Error('You disconnected before the sign-in was finished.');
      }
    } finally {
      renewal = null;
    }
  })();
  return renewal;
}

export async function challenge() {
  const response = await fetch('/admin/api/challenge', { cache: 'no-store' });
  if (!response.ok) throw new Error('Could not obtain an authorization challenge.');
  return (await response.json()).challenge;
}

async function parseResponse(response) {
  if (!response.ok) {
    let message = await response.text();
    try {
      message = JSON.parse(message).error || message;
    } catch {
      // Plain-text error body.
    }
    throw new ApiError(response.status, message || response.statusText || `HTTP ${response.status}`);
  }
  const type = response.headers.get('content-type') || '';
  return type.includes('json') ? response.json() : response.blob();
}

/** Reads use the session; changes and ecash lookups carry their own NIP-98 signature. */
export async function api(path, method = 'GET', body, as) {
  if (method === 'GET' && !path.startsWith('/admin/withdraw')) {
    const read = () => fetch(path, { headers: { Authorization: `Bearer ${session?.token}` }, cache: 'no-store' });
    const used = session;
    let response = await read();
    if (response.status === 401) {
      if (session !== used) return parseResponse(await read()); // Another request renewed it.
      if (!signer) {
        keepSession(null);
        await onExpired();
        throw new Error('Your session has ended. Sign in again.');
      }
      await renewSession();
      response = await read();
    }
    return parseResponse(response);
  }
  as ||= await needSigner();
  const url = new URL(path, location.origin).href;
  const payload = body === undefined ? undefined : JSON.stringify(body);
  const tags = [['u', url], ['method', method]];
  if (payload !== undefined) {
    if (!crypto.subtle) throw new Error('This browser only signs requests over HTTPS or on 127.0.0.1.');
    const digest = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(payload));
    tags.push(['payload', Array.from(new Uint8Array(digest), (v) => v.toString(16).padStart(2, '0')).join('')]);
  }
  if (method !== 'GET') tags.push(['challenge', await challenge()]);
  const event = await as.signEvent({ kind: 27235, created_at: Math.floor(Date.now() / 1000), tags, content: '' });
  const headers = { Authorization: `Nostr ${btoa(JSON.stringify(event))}` };
  if (payload !== undefined) headers['Content-Type'] = 'application/json';
  return parseResponse(await fetch(url, { method, headers, body: payload, cache: 'no-store' }));
}

/** Only the newest request per view may render. */
export async function latest(view, request) {
  const mine = (generations[view] = (generations[view] || 0) + 1);
  const data = await request;
  return mine === generations[view] && session ? data : null;
}

export function invalidate(view) {
  generations[view] = (generations[view] || 0) + 1;
}
