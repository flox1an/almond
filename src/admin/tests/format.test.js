import { describe, it } from 'node:test';
import assert from 'node:assert/strict';
import { npubEncode, nprofileEncode } from 'nostr-tools/nip19';
import {
  ITEMS,
  SIZE_UNITS,
  TIME_UNITS,
  about,
  age,
  amount,
  bytes,
  choice,
  dateTime,
  duration,
  isHash,
  lines,
  measure,
  mediaExample,
  npub,
  originOf,
  plural,
  query,
  reportState,
  shortHash,
  shortKey,
  split,
  text,
  truthy,
  webAddress,
} from '../lib/format.js';

const HEX_A = 'a'.repeat(64);
const NPUB_A = npubEncode(HEX_A);

describe('bytes / plural / duration', () => {
  it('formats byte sizes cleanly', () => {
    assert.equal(bytes(0), '0 B');
    assert.equal(bytes(512), '512 B');
    assert.equal(bytes(1024), '1.0 KB');
    assert.equal(bytes(1536), '1.5 KB');
    assert.equal(bytes(150 * 1024 ** 2), '150 MB');
    assert.equal(bytes(2 * 1024 ** 3), '2.0 GB');
  });

  it('pluralizes counts', () => {
    assert.equal(plural(0, 'file'), '0 files');
    assert.equal(plural(1, 'file'), '1 file');
    assert.equal(plural(1000, 'blob'), '1,000 blobs');
  });

  it('formats durations, timestamps, and relative ages', () => {
    assert.equal(duration(45), '45s');
    assert.equal(duration(125), '2m');
    assert.equal(duration(3600 * 2 + 60 * 15), '2h 15m');
    assert.equal(duration(86400 * 3 + 3600 * 4), '3d 4h');
    assert.ok(dateTime(1700000000).length > 0);
    assert.match(age(Date.now() / 1000 - 120), /ago$/);
  });
});

describe('hashes, keys, lines, text, truthy, choice', () => {
  it('validates and shortens SHA-256 hashes and Nostr keys', () => {
    assert.equal(isHash(HEX_A), true);
    assert.equal(isHash(HEX_A.toUpperCase()), false);
    assert.equal(isHash('abc'), false);
    assert.equal(shortHash(HEX_A), 'aaaaaaaaaa…aaaaaa');
    assert.equal(npub(HEX_A), NPUB_A);
    assert.equal(npub('not-hex'), 'not-hex');
    assert.equal(shortKey(HEX_A), `${NPUB_A.slice(0, 11)}…${NPUB_A.slice(-5)}`);
  });

  it('splits comma/whitespace lists', () => {
    assert.deepEqual(lines('a, b\nc  d'), ['a', 'b', 'c', 'd']);
    assert.deepEqual(lines('   '), []);
  });

  it('normalizes text, booleans, and enum choices', () => {
    assert.equal(text(null), '');
    assert.equal(text(['a', 'b']), 'a,b');
    assert.equal(text(42), '42');
    assert.equal(truthy('true'), true);
    assert.equal(truthy('YES'), true);
    assert.equal(truthy('1'), true);
    assert.equal(truthy('false'), false);
    assert.equal(choice('redirect_and_cache'), 'redirect-and-cache');
    assert.equal(choice('Public'), 'public');
  });
});

describe('units, measure, split, mediaExample', () => {
  it('measures sizes and durations', () => {
    assert.equal(measure('10MiB', SIZE_UNITS), 10 * 1024 ** 2);
    assert.equal(measure('0', SIZE_UNITS), 0);
    assert.equal(measure('2d', TIME_UNITS), 2 * 86400);
    assert.ok(Number.isNaN(measure('10xyz', SIZE_UNITS)));
    assert.equal(amount('number', '42'), 42);
  });

  it('splits amounts into largest exact unit', () => {
    assert.deepEqual(split('size', '1024MiB'), [1, 'GiB']);
    assert.deepEqual(split('duration', '86400s'), [1, 'd']);
    assert.deepEqual(split('duration', '120s'), [2, 'm']);
  });

  it('rounds examples to two significant digits', () => {
    assert.equal(about(0.4), 1);
    assert.equal(about(123), 120);
    assert.match(mediaExample(10 * 1024 ** 2, true), /seconds/);
    assert.match(mediaExample(60 * 1024 ** 2, true), /1 minute/);
    assert.match(mediaExample(120 * 60 * 1024 ** 2, true), /2 hours/);
    assert.match(mediaExample(300 * 1024 ** 2, false), /photos or/);
  });
});

describe('urls, query, and ITEMS parsers', () => {
  it('builds query strings omitting empty values', () => {
    assert.equal(query('/admin/api/blobs', { sort: 'newest', origin: '', limit: 50 }), '/admin/api/blobs?sort=newest&limit=50');
    assert.equal(query('/admin/api/blobs', { origin: '' }), '/admin/api/blobs');
  });

  it('extracts origins and validates web addresses', () => {
    assert.equal(originOf('https://media.example.com/foo'), 'https://media.example.com');
    assert.equal(originOf('not a url'), null);
    assert.equal(webAddress('media.example.com').origin, 'https://media.example.com');
    assert.equal(webAddress('wss://relay.example.com/', ['wss', 'ws']).href, 'wss://relay.example.com/');
    assert.throws(() => webAddress('ftp://example.com'));
    assert.throws(() => webAddress('justaword'));
    assert.throws(() => webAddress('http://[::1'), /not a valid address/);
  });

  it('parses and formats person, server, website, relay, and kind items', () => {
    const nprofile = nprofileEncode({ pubkey: HEX_A, relays: [] });
    assert.equal(ITEMS.person.parse(NPUB_A), NPUB_A);
    assert.equal(ITEMS.person.parse(HEX_A), NPUB_A);
    assert.equal(ITEMS.person.parse(nprofile), NPUB_A);
    assert.equal(ITEMS.person.parse(`nostr:${NPUB_A}`), NPUB_A);
    assert.match(ITEMS.person.show(NPUB_A, HEX_A), /\(you\)$/);
    assert.doesNotMatch(ITEMS.person.show(NPUB_A), /\(you\)$/);
    assert.throws(() => ITEMS.person.parse('nsec1something'), /secret key/);
    assert.throws(() => ITEMS.person.parse('invalid'), /not a valid Nostr public key/);
    assert.equal(ITEMS.server.parse('blossom.example.com/path'), 'https://blossom.example.com');
    assert.equal(ITEMS.website.parse('app.example.com/x'), 'https://app.example.com');
    assert.equal(ITEMS.relay.parse('wss://relay.example.com/'), 'wss://relay.example.com');
    assert.equal(ITEMS.kind.parse('5207'), '5207');
    assert.throws(() => ITEMS.kind.parse('70000'));
    assert.throws(() => ITEMS.kind.parse('abc'));
  });
});

describe('reportState', () => {
  it('returns open when unreviewed for hash', () => {
    assert.deepEqual(reportState({ reviews: [] }, HEX_A), ['open', 'amber']);
    assert.deepEqual(reportState({ reviews: [{ hash: 'b'.repeat(64), time: 10, action: 'dismiss' }] }, HEX_A), ['open', 'amber']);
  });

  it('uses latest review matching hash', () => {
    const report = {
      reviews: [
        { hash: HEX_A, time: 10, action: 'dismiss' },
        { hash: HEX_A, time: 20, action: 'quarantine' },
      ],
    };
    assert.deepEqual(reportState(report, HEX_A), ['quarantine', 'mint']);
    assert.deepEqual(reportState({ reviews: [{ hash: HEX_A, time: 30, action: 'dismiss' }] }, HEX_A), ['dismissed', '']);
  });
});
