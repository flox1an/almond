export const $ = (id) => document.getElementById(id);

/** Build an element. Text always goes through text nodes, never through HTML. */
export function h(tag, props = {}, ...children) {
  const node = document.createElement(tag);
  for (const [key, value] of Object.entries(props)) {
    if (value == null || value === false) continue;
    if (key === 'class') node.className = value;
    else if (key.startsWith('on')) node.addEventListener(key.slice(2), value);
    else if (key in node) node[key] = value;
    else node.setAttribute(key, value === true ? '' : value);
  }
  node.append(...children.flat(Infinity).filter((child) => child != null));
  return node;
}

export function notice(text = '', kind = '') {
  $('notice').className = `notice ${kind}`;
  $('notice').textContent = text;
  if (text) $('notice').scrollIntoView({ block: 'nearest' });
}

export const errorMessage = (e) => (e instanceof Error ? e.message : String(e));

/** Run a user action: clear the old notice, report a failure. */
export async function run(action) {
  try {
    notice();
    await action();
  } catch (e) {
    notice(errorMessage(e), 'error');
  }
}

export const button = (text, action, kind = 'secondary') =>
  h('button', { type: 'button', class: `btn small ${kind}`, onclick: () => run(action) }, text);

export const pill = (text, kind = '') => h('span', { class: `pill ${kind}` }, text);

export const empty = (text) => h('div', { class: 'empty-state' }, text);

export const code = (value) =>
  h('pre', { class: 'code-block' }, typeof value === 'string' ? value : JSON.stringify(value, null, 2));

export const raw = (label, value) =>
  h('details', {}, h('summary', { class: 'muted small' }, label), code(value));

export const kv = (rows) =>
  h('dl', { class: 'kv-list' }, rows.map(([name, value]) => [h('dt', {}, name), h('dd', { class: 'mono' }, value)]));

export function metric(label, value, sub, used, limit) {
  const cell = h('div', { class: 'metric-cell' },
    h('span', { class: 'metric-label' }, label),
    h('span', { class: 'metric-value' }, value),
    h('span', { class: 'metric-sub' }, sub));
  if (limit) {
    const fill = h('div', { class: 'capacity-fill' });
    fill.style.width = `${Math.min(100, (used / limit) * 100)}%`;
    cell.append(h('div', { class: 'capacity-track' }, fill));
  }
  return cell;
}

export function pager(target, cursor, next, load) {
  target.replaceChildren(
    cursor ? button('First page', () => load(null)) : h('span'),
    next ? button('Next page', () => load(next)) : h('span'));
}

/**
 * Confirmation dialog. Resolves to null when cancelled, otherwise to the text
 * entered (an empty string when no `label` asks for text).
 */
export function ask({ title, body = '', label, confirm, danger = false }) {
  const dialog = $('dialog');
  $('dialog-title').textContent = title;
  $('dialog-body').textContent = body;
  $('dialog-field').hidden = !label;
  $('dialog-label').textContent = label || '';
  $('dialog-input').required = Boolean(label);
  $('dialog-input').value = '';
  $('dialog-confirm').textContent = confirm;
  $('dialog-confirm').className = `btn small ${danger ? 'danger' : 'primary'}`;
  dialog.returnValue = '';
  dialog.showModal();
  return new Promise((resolve) => {
    dialog.addEventListener(
      'close',
      () => resolve(dialog.returnValue === 'ok' ? $('dialog-input').value.trim() : null),
      { once: true },
    );
  });
}

export function initDialog() {
  $('dialog-confirm').value = 'ok';
  $('dialog-cancel').addEventListener('click', () => $('dialog').close(''));
}
