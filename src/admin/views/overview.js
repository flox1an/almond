import { api, latest } from '../lib/api.js';
import { $, empty, h, kv, metric, run } from '../lib/dom.js';
import { bytes, count, duration, plural } from '../lib/format.js';

const CATEGORIES = {
  image: ['Images', 'var(--accent)', 'image/'],
  video: ['Video', 'var(--sky)', 'video/'],
  audio: ['Audio', 'var(--mint)', 'audio/'],
  application: ['Application', 'var(--violet)', 'application/'],
  text: ['Text', 'var(--amber)', 'text/'],
  other: ['Other', 'var(--dim)', null],
};

let bootedAt = null;
let onBrowseMime = async () => {};

export const setBrowseMimeHandler = (fn) => { onBrowseMime = fn; };

export function showUptime(isSignedIn) {
  $('status-uptime').textContent = isSignedIn && bootedAt ? `up ${duration((Date.now() - bootedAt) / 1000)}` : '';
}

export async function refreshStatus() {
  const data = await latest('status', api('/admin/api/status'));
  if (!data) return null;
  bootedAt = Date.now() - data.uptime_secs * 1000;
  showUptime(true);
  $('nav-blob-count').textContent = count(data.blob_count);
  $('nav-report-count').textContent = data.outstanding_reports ? count(data.outstanding_reports) : '';
  return data;
}

export async function overview() {
  const data = await refreshStatus();
  if (!data) return;
  const { blob_count: blobCount, total_bytes: totalBytes, max_total_files: maxFiles, max_total_size: maxSize } = data;
  $('overview-metrics').replaceChildren(
    metric('Stored data', bytes(totalBytes), maxSize ? `of ${bytes(maxSize)}` : 'no size limit', totalBytes, maxSize),
    metric('Blobs', count(blobCount), maxFiles ? `of ${count(maxFiles)}` : 'no count limit', blobCount, maxFiles),
    metric('Open reports', count(data.outstanding_reports), `${count(data.quarantined_count)} files in quarantine`),
    metric('Blocked hashes', count(data.blocked_count), 'refused on upload and mirror'),
    metric('Uptime', duration(data.uptime_secs), 'since start or last reload'),
  );

  const categories = Object.entries(CATEGORIES)
    .map(([key, [label, color, prefix]]) => ({ label, color, prefix, ...(data.by_category[key] || { count: 0, bytes: 0 }) }))
    .filter((c) => c.count);
  $('category-bar').replaceChildren(...categories.map((c) => {
    const title = `${c.label}: ${bytes(c.bytes)}, ${plural(c.count, 'blob')}`;
    const segment = h('button', { type: 'button', class: 'stacked-seg', title, 'aria-label': title, disabled: !c.prefix, onclick: () => run(() => onBrowseMime(c.prefix)) });
    segment.style.background = c.color;
    segment.style.flexGrow = totalBytes ? c.bytes / totalBytes : 1;
    return segment;
  }));
  $('category-legend').replaceChildren(...categories.map((c) => {
    const swatch = h('span', { class: 'swatch' });
    swatch.style.background = c.color;
    return h('button', { type: 'button', class: 'legend-item', disabled: !c.prefix, onclick: () => run(() => onBrowseMime(c.prefix)) },
      swatch, c.label, h('span', { class: 'mono muted' }, `${bytes(c.bytes)} · ${count(c.count)}`));
  }));
  if (!categories.length) $('category-legend').replaceChildren(h('span', { class: 'muted' }, 'Nothing stored yet. Uploaded and cached blobs appear here.'));

  const largest = Math.max(1, ...data.by_mime_type.map((m) => m.bytes));
  $('mime-table').replaceChildren(data.by_mime_type.length
    ? h('table', {},
      h('thead', {}, h('tr', {}, h('th', {}, 'Type'), h('th', {}, 'Blobs'), h('th', {}, 'Size'))),
      h('tbody', {}, data.by_mime_type.map((m) => {
        const fill = h('div', { class: 'mini-bar-fill' });
        fill.style.width = `${(m.bytes / largest) * 100}%`;
        return h('tr', {},
          h('td', {}, h('button', { type: 'button', class: 'hash-btn', onclick: () => run(() => onBrowseMime(m.mime_type)) }, m.mime_type)),
          h('td', { class: 'mono' }, count(m.count)),
          h('td', {}, h('div', { class: 'bar-cell' }, h('span', { class: 'mono' }, bytes(m.bytes)), h('div', { class: 'mini-bar' }, fill))));
      })))
    : empty('No blobs yet.'));

  const share = ({ count: n, bytes: size }) => `${count(n)} · ${bytes(size)}`;
  $('distribution-list').replaceChildren(kv([
    ['Uploads', share(data.by_origin.upload)],
    ['Upstream cache', share(data.by_origin.upstream_cache)],
    ['Local disk', share(data.by_backend.local)],
    ['S3', data.s3 ? `${share(data.by_backend.s3)} · ${data.s3}` : 'not configured'],
    ['Expiring', plural(data.expiring_count, 'blob')],
    ['Web of trust', plural(data.wot_trusted_count, 'trusted key')],
    ['DVM', plural(data.dvm_pubkey_count, 'admitted key')],
  ]));
}
