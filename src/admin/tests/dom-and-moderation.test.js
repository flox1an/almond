import { beforeEach, describe, it } from 'node:test';
import assert from 'node:assert/strict';

class FakeElement {
  constructor(tag) {
    this.tagName = tag.toUpperCase();
    this.className = '';
    this.textContent = '';
    this.style = {};
    this.attributes = {};
    this.listeners = {};
    this.children = [];
    this.hidden = false;
    this.value = '';
    this.required = false;
    this.returnValue = '';
    this.scrolled = false;
  }
  setAttribute(k, v) { this.attributes[k] = v; }
  addEventListener(type, fn, opts) {
    (this.listeners[type] ||= []).push({ fn, once: Boolean(opts?.once) });
  }
  dispatch(type) {
    const list = this.listeners[type] || [];
    this.listeners[type] = list.filter((l) => !l.once);
    for (const l of list) l.fn();
  }
  append(...nodes) { this.children.push(...nodes); }
  replaceChildren(...nodes) { this.children = [...nodes]; }
  scrollIntoView() { this.scrolled = true; }
  showModal() { this.dispatch('show'); }
  close(val) { this.returnValue = val; this.dispatch('close'); }
}

const elements = new Map();
const getEl = (id) => {
  if (!elements.has(id)) elements.set(id, new FakeElement('div'));
  return elements.get(id);
};

globalThis.document = {
  getElementById: getEl,
  createElement: (tag) => new FakeElement(tag),
};
globalThis.location = { origin: 'https://almond.example' };
globalThis.sessionStorage = {
  getItem: () => null,
  setItem() {},
  removeItem() {},
};

const {
  ask,
  button,
  code,
  empty,
  errorMessage,
  h,
  initDialog,
  kv,
  metric,
  notice,
  pager,
  pill,
  raw,
  run,
} = await import('../lib/dom.js');
const { setSigner } = await import('../lib/api.js');
const { ACTIONS, actionButton, moderate, setModerationStatusRefresher } = await import('../components/moderation.js');

const HASH = 'b'.repeat(64);

beforeEach(() => {
  elements.clear();
  initDialog();
  setSigner({ signEvent: async (ev) => ({ ...ev, id: '1', sig: '2', pubkey: 'a'.repeat(64) }), close() {} });
  setModerationStatusRefresher(async () => {});
});

describe('dom helpers', () => {
  it('formats error messages and creates elements safely', () => {
    assert.equal(errorMessage(new Error('nope')), 'nope');
    assert.equal(errorMessage('raw'), 'raw');

    const el = h('button', { class: 'btn', 'data-id': 'x', disabled: true, ignored: null, skip: false }, 'Hi', [null, ' there']);
    assert.equal(el.tagName, 'BUTTON');
    assert.equal(el.className, 'btn');
    assert.equal(el.attributes['data-id'], 'x');
    assert.equal(el.attributes.disabled, '');
    assert.deepEqual(el.children, ['Hi', ' there']);
  });

  it('builds notice, pill, empty, code, raw, kv, metric, pager, and button', async () => {
    notice('Saved', 'ok');
    assert.equal(getEl('notice').className, 'notice ok');
    assert.equal(getEl('notice').textContent, 'Saved');
    assert.equal(getEl('notice').scrolled, true);

    await run(async () => { throw new Error('kaboom'); });
    assert.equal(getEl('notice').className, 'notice error');
    assert.equal(getEl('notice').textContent, 'kaboom');

    assert.equal(pill('open', 'amber').className, 'pill amber');
    assert.equal(empty('Nothing').className, 'empty-state');
    assert.equal(code({ a: 1 }).children[0], '{\n  "a": 1\n}');
    assert.equal(raw('Raw', 'x').tagName, 'DETAILS');
    assert.equal(kv([['Key', 'Val']]).tagName, 'DL');

    const m = metric('Disk', '5 GB', 'of 10 GB', 5, 10);
    assert.equal(m.children.length, 4);
    assert.equal(m.children[3].children[0].style.width, '50%');

    const target = new FakeElement('div');
    let loaded = 'unset';
    pager(target, 'cur1', 'cur2', (c) => { loaded = c; });
    assert.equal(target.children.length, 2);
    target.children[0].dispatch('click');
    assert.equal(loaded, null);
    target.children[1].dispatch('click');
    assert.equal(loaded, 'cur2');

    let clicked = false;
    button('Go', () => { clicked = true; }).dispatch('click');
    assert.equal(clicked, true);
  });

  it('resolves ask() to text on confirm and null on cancel', async () => {
    const p1 = ask({ title: 'T', body: 'B', label: 'Reason', confirm: 'OK', danger: true });
    assert.equal(getEl('dialog-confirm').className, 'btn small danger');
    getEl('dialog-input').value = '  spam  ';
    getEl('dialog').close('ok');
    assert.equal(await p1, 'spam');

    const p2 = ask({ title: 'T', confirm: 'OK' });
    getEl('dialog-cancel').dispatch('click');
    assert.equal(await p2, null);
  });
});

describe('moderation component', () => {
  it('exposes metadata for all moderation actions', () => {
    assert.deepEqual(Object.keys(ACTIONS), ['quarantine', 'restore', 'delete', 'block', 'unblock', 'dismiss']);
    const btn = actionButton('quarantine', HASH, async () => {});
    assert.equal(btn.children[0], 'Quarantine');
  });

  it('cancels cleanly and rejects empty reason', async () => {
    const pCancel = moderate('quarantine', HASH, async () => {});
    getEl('dialog').close('');
    await pCancel;

    const pEmpty = moderate('quarantine', HASH, async () => {});
    getEl('dialog-input').value = '   ';
    getEl('dialog').close('ok');
    await assert.rejects(() => pEmpty, /reason is required/);
  });

  it('handles ok, failed, uncertain, and 5xx moderation outcomes', async () => {
    let refreshed = false;
    let doneCalled = false;
    setModerationStatusRefresher(async () => { refreshed = true; });
    globalThis.fetch = async (url) => {
      if (url === '/admin/api/challenge') return new Response(JSON.stringify({ challenge: 'c1' }), { headers: { 'content-type': 'application/json' } });
      return new Response(JSON.stringify({ results: [{ ok: true, message: 'Quarantined' }] }), { headers: { 'content-type': 'application/json' } });
    };

    const pOk = moderate('quarantine', HASH, async () => { doneCalled = true; });
    getEl('dialog-input').value = 'policy';
    getEl('dialog').close('ok');
    await pOk;
    assert.equal(doneCalled, true);
    assert.equal(refreshed, true);
    assert.equal(getEl('notice').className, 'notice ok');

    globalThis.fetch = async (url) => {
      if (url === '/admin/api/challenge') return new Response(JSON.stringify({ challenge: 'c2' }), { headers: { 'content-type': 'application/json' } });
      return new Response(JSON.stringify({ results: [{ ok: false, status: 'uncertain', message: 'timeout' }] }), { headers: { 'content-type': 'application/json' } });
    };
    const pUnc = moderate('delete', HASH, async () => {});
    getEl('dialog-input').value = 'policy';
    getEl('dialog').close('ok');
    await pUnc;
    assert.match(getEl('notice').textContent, /uncertain outcome/);

    globalThis.fetch = async (url) => {
      if (url === '/admin/api/challenge') return new Response(JSON.stringify({ challenge: 'c3' }), { headers: { 'content-type': 'application/json' } });
      return new Response(JSON.stringify({ error: 'internal boom' }), { status: 500, headers: { 'content-type': 'application/json' } });
    };
    const p500 = moderate('block', HASH, async () => {});
    getEl('dialog-input').value = 'illegal';
    getEl('dialog').close('ok');
    await assert.rejects(() => p500, /Check the activity log/);
  });
});
