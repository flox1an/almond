import { decode, npubEncode } from 'nostr-tools/nip19';

/** Units are binary but labelled the way phones and computers label them. */
export const SIZE_UNITS = {
  MiB: ['MB', 1024 ** 2],
  GiB: ['GB', 1024 ** 3],
  TiB: ['TB', 1024 ** 4],
  KiB: ['KB', 1024],
  B: ['bytes', 1],
};
export const TIME_UNITS = {
  s: ['seconds', 1],
  m: ['minutes', 60],
  h: ['hours', 3600],
  d: ['days', 86400],
};

export function bytes(value) {
  const units = ['B', 'KB', 'MB', 'GB', 'TB'];
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  return `${unit && value < 100 ? value.toFixed(1) : Math.round(value)} ${units[unit]}`;
}

export const count = (value) => Number(value).toLocaleString('en-US');
export const plural = (n, word) => `${count(n)} ${word}${n === 1 ? '' : 's'}`;

export function duration(seconds) {
  const d = Math.floor(seconds / 86400);
  const hours = Math.floor((seconds % 86400) / 3600);
  const minutes = Math.floor((seconds % 3600) / 60);
  if (d) return `${d}d ${hours}h`;
  if (hours) return `${hours}h ${minutes}m`;
  return minutes ? `${minutes}m` : `${Math.floor(seconds)}s`;
}

export const dateTime = (seconds) => new Date(seconds * 1000).toLocaleString();
export const age = (seconds) => `${duration(Math.max(0, Date.now() / 1000 - seconds))} ago`;
export const shortHash = (hash) => `${hash.slice(0, 10)}…${hash.slice(-6)}`;
export const isHash = (value) => /^[0-9a-f]{64}$/.test(value);

export function npub(hex) {
  try {
    return npubEncode(hex);
  } catch {
    return hex;
  }
}

export const shortKey = (hex) => {
  const key = npub(hex);
  return `${key.slice(0, 11)}…${key.slice(-5)}`;
};

export const lines = (value) => value.split(/[\s,]+/).filter(Boolean);

export function originOf(url) {
  try {
    return new URL(url).origin;
  } catch {
    return null;
  }
}

export function query(path, params) {
  const search = new URLSearchParams();
  for (const [key, value] of Object.entries(params)) if (value) search.set(key, value);
  return search.size ? `${path}?${search}` : path;
}

export function text(value) {
  if (value == null) return '';
  return Array.isArray(value) ? value.join(',') : String(value);
}

export const truthy = (value) => ['true', 'yes', 'y', 't', 'on', '1'].includes(text(value).toLowerCase());

/** Enum spellings vary: `redirect_and_cache` and `Public` are accepted too. */
export const choice = (value) => text(value).toLowerCase().replaceAll('_', '-');

export function measure(value, units) {
  const [, digits, unit] = /^(\d+)\s*([a-z]*)$/i.exec(text(value).trim()) || [];
  if (digits === undefined) return NaN;
  const known = Object.keys(units).find((u) => u.toLowerCase() === unit.toLowerCase());
  return known ? digits * units[known][1] : Number(digits) === 0 ? 0 : NaN;
}

export const unitsOf = (kind) => ({ size: SIZE_UNITS, duration: TIME_UNITS })[kind];
export const amount = (kind, value) => (unitsOf(kind) ? measure(value, unitsOf(kind)) : Number(value));

/** Split an amount into the largest unit that divides it. */
export function split(kind, value) {
  const units = unitsOf(kind);
  const total = amount(kind, value) || 0;
  const best = Object.entries(units)
    .sort((a, b) => b[1][1] - a[1][1])
    .find(([, [, factor]]) => total >= factor && total % factor === 0);
  const unit = best ? best[0] : kind === 'size' ? 'MiB' : 'd';
  return [total / units[unit][1], unit];
}

/** Two significant digits: these are examples, not promises. */
export function about(n) {
  if (n < 1) return 1;
  const step = 10 ** Math.max(0, Math.floor(Math.log10(n)) - 1);
  return Math.round(n / step) * step;
}

/** A phone photo is about 3 MB, a minute of 1080p phone video about 60 MB. */
export function mediaExample(size, single = false) {
  const minutes = size / (60 * 1024 ** 2);
  const video = minutes < 1
    ? plural(about(minutes * 60), 'second')
    : minutes < 120
      ? plural(about(minutes), 'minute')
      : plural(about(minutes / 60), 'hour');
  return single
    ? `a phone video of about ${video}`
    : `about ${count(about(size / (3 * 1024 ** 2)))} photos or ${video} of phone video`;
}

/** Complete what people usually leave out. Throws a readable error. */
export function webAddress(value, schemes = ['https', 'http']) {
  const full = /^[a-z]+:\/\//i.test(value) ? value : `${schemes[0]}://${value}`;
  let url;
  try {
    url = new URL(full);
  } catch {
    throw new Error(`"${value}" is not a valid address.`);
  }
  // A bare word is usually a typo; with a scheme it is a host in a local network.
  if (!schemes.includes(url.protocol.slice(0, -1)) || !(full === value || /[.:]|^localhost$/.test(url.hostname))) {
    throw new Error(`"${value}" is not a valid address. It should look like ${schemes[0]}://example.com.`);
  }
  return url;
}

/** Parsers and display formatters for list-based setting values. */
export const ITEMS = {
  person: {
    placeholder: 'npub1…',
    parse(value) {
      const key = value.replace(/^nostr:/, '');
      if (isHash(key.toLowerCase())) return npubEncode(key.toLowerCase());
      try {
        const { type, data } = decode(key);
        if (type === 'npub') return key;
        if (type === 'nprofile') return npubEncode(data.pubkey);
      } catch {
        // Reported below.
      }
      if (key.startsWith('nsec')) throw new Error('That is a secret key. Never share it. Enter the public key, which starts with npub1.');
      throw new Error("That is not a valid Nostr public key. It starts with npub1 and can be copied from the person's profile.");
    },
    show: (key, mePubkey = '') => (mePubkey && key === npub(mePubkey)
      ? `${key.slice(0, 16)}…${key.slice(-6)} (you)`
      : `${key.slice(0, 16)}…${key.slice(-6)}`),
  },
  server: { placeholder: 'https://blossom.example.com', parse: (value) => webAddress(value).origin },
  website: { placeholder: 'https://app.example.com', parse: (value) => webAddress(value).origin },
  relay: { placeholder: 'wss://relay.example.com', parse: (value) => webAddress(value, ['wss', 'ws']).href.replace(/\/$/, '') },
  kind: {
    placeholder: '5207',
    parse(value) {
      if (!/^\d+$/.test(value) || Number(value) > 65535) throw new Error('A job number is a whole number up to 65535.');
      return String(Number(value));
    },
  },
};

/** Latest review of one report for one hash decides its state. */
export function reportState(report, hash) {
  const reviews = (report.reviews || []).filter((r) => r.hash === hash);
  if (!reviews.length) return ['open', 'amber'];
  const last = reviews.reduce((a, b) => (b.time > a.time ? b : a));
  return last.action === 'dismiss' ? ['dismissed', ''] : [last.action, 'mint'];
}
