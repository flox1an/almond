import { api, latest } from '../lib/api.js';
import { $, empty, h, pager, pill, raw, run } from '../lib/dom.js';
import { dateTime, npub, query, reportState, shortKey } from '../lib/format.js';
import { actionButton } from '../components/moderation.js';

let reportCursor = null;
let onFindBlob = async () => {};

export const setReportFindBlobHandler = (fn) => { onFindBlob = fn; };

export async function reports() {
  const data = await latest('reports', api(query('/admin/api/reports', { cursor: reportCursor })));
  if (!data) return;
  const load = (cursor) => { reportCursor = cursor; return reports(); };
  $('report-data').replaceChildren(...data.items.map(({ hash, reports: filed }) => {
    const open = filed.filter((r) => reportState(r, hash)[0] === 'open').map((r) => r.event?.id).filter(Boolean);
    return h('article', { class: 'item-card' },
      h('div', { class: 'item-card-head' },
        h('button', { type: 'button', class: 'hash-btn', title: 'Find in blob browser', onclick: () => run(() => onFindBlob(hash)) }, hash),
        open.length ? pill(`${open.length} open`, 'amber') : pill('reviewed', 'mint')),
      filed.map((report) => {
        const event = report.event || {};
        const type = (event.tags || []).find((t) => (t[0] === 'x' || t[0] === 'p') && t[2])?.[2];
        const [state, kind] = reportState(report, hash);
        return h('div', {},
          h('div', { class: 'row' },
            pill(state, kind),
            type ? pill(type) : null,
            h('span', { class: 'mono muted small', title: event.pubkey ? npub(event.pubkey) : '' }, event.pubkey ? shortKey(event.pubkey) : 'unknown reporter'),
            h('span', { class: 'muted small' }, event.created_at ? dateTime(event.created_at) : '')),
          event.content ? h('p', {}, event.content) : null,
          raw('Report record', report));
      }),
      h('div', { class: 'row mt' },
        ['quarantine', 'restore', 'delete', 'block'].map((a) => actionButton(a, hash, reports, open)),
        open.length ? actionButton('dismiss', hash, reports, open) : null));
  }));
  if (!data.items.length) $('report-data').replaceChildren(empty('No reports.'));
  pager($('report-pages'), reportCursor, data.next_cursor, load);
}
