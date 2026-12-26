import { api, latest } from '../lib/api.js';
import { $, ask, button, empty, h, notice, pager, pill, run } from '../lib/dom.js';
import { dateTime, query, shortKey } from '../lib/format.js';

let activityCursor = null;
let onFindBlob = async () => {};

export const setActivityFindBlobHandler = (fn) => { onFindBlob = fn; };

async function reconcile(item) {
  const reason = await ask({
    title: 'Record what happened',
    body: `The server stopped before it could note the result of "${item.action}" for ${item.hash}. Check the blob first. This only adds a note; it does not repeat the action.`,
    label: 'What did you find?',
    confirm: 'Save note',
  });
  if (reason === null) return;
  if (!reason) throw new Error('Describe what you found.');
  await api(`/admin/api/activity/${encodeURIComponent(item.id)}/reconcile`, 'POST', { reason });
  await activity();
  notice('Note saved.', 'ok');
}

export async function activity() {
  const data = await latest('activity', api(query('/admin/api/activity', { cursor: activityCursor, limit: 100 })));
  if (!data) return;
  const load = (cursor) => { activityCursor = cursor; return activity(); };
  const kinds = { completed: 'mint', failed: 'danger', uncertain: 'amber' };
  // The server pages by record id, so only the page itself is in time order.
  const items = data.items.toSorted((a, b) => b.time - a.time);
  $('activity-data').replaceChildren(...items.map((item) => h('article', { class: 'item-card' },
    h('div', { class: 'item-card-head' },
      h('div', { class: 'row' }, h('strong', {}, item.action), pill(item.outcome.status, kinds[item.outcome.status])),
      h('span', { class: 'muted small' }, dateTime(item.time))),
    h('button', { type: 'button', class: 'hash-btn', title: 'Find in blob browser', onclick: () => run(() => onFindBlob(item.hash)) }, item.hash),
    h('p', {}, item.reason),
    h('p', { class: 'muted small' }, `By ${shortKey(item.actor)}${item.outcome.message ? `. ${item.outcome.message}` : ''}${item.outcome.reason ? `. Observed: ${item.outcome.reason}` : ''}`),
    item.outcome.status === 'uncertain' ? button('Record what happened', () => reconcile(item)) : null)));
  if (!items.length) $('activity-data').replaceChildren(empty('No administrative actions yet.'));
  pager($('activity-pages'), activityCursor, data.next_cursor, load);
}
