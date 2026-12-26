import { ApiError, api, getSigner, invalidate, latest, needSigner } from '../lib/api.js';
import { $, button, empty, errorMessage, h, kv, notice, pill, run } from '../lib/dom.js';
import { age, bytes, count, dateTime, isHash, plural, query, shortHash } from '../lib/format.js';
import { actionButton } from '../components/moderation.js';

const PAGE_SIZE = 50;
let blobOffset = 0;
let previewUrl = null;
let onGo = async () => {};
let onRefreshStatus = async () => {};
let getCurrentSection = () => 'overview';

export function configureBlobs({ go, refreshStatus, currentSection }) {
  onGo = go;
  onRefreshStatus = refreshStatus;
  getCurrentSection = currentSection;
}

const mib = (id) => ($(id).value === '' ? '' : String(Math.round(Number($(id).value) * 1024 ** 2)));

function blobFilters() {
  return {
    search: $('blob-query').value.trim().toLowerCase(),
    sort: $('blob-sort').value,
    origin: $('blob-origin').value,
    moderation: $('blob-moderation').value,
    mime_type: $('blob-type').value.trim().toLowerCase(),
    backend: $('blob-backend').value,
    min_size: mib('blob-min'),
    max_size: mib('blob-max'),
  };
}

function dropPreview() {
  if (previewUrl) URL.revokeObjectURL(previewUrl);
  previewUrl = null;
}

export function closeDetail() {
  dropPreview();
  invalidate('detail');
  $('blob-detail').hidden = true;
  $('blob-detail').replaceChildren();
}

export async function filterBlobs(open = false) {
  blobOffset = 0;
  closeDetail();
  if (open) await onGo('blobs');
  else await blobs();
}

export async function browseMime(prefix) {
  $('blob-search').reset();
  $('blob-type').value = prefix;
  await filterBlobs(true);
}

export async function findBlob(hash) {
  $('blob-search').reset();
  $('blob-query').value = hash;
  await filterBlobs(true);
}

export async function blobs() {
  const filters = blobFilters();
  for (const chip of $('mime-chips').children) {
    const active = chip.dataset.mime === filters.mime_type;
    chip.classList.toggle('active', active);
    chip.setAttribute('aria-pressed', active);
  }
  const data = await latest('blobs', api(query('/admin/api/blobs', { ...filters, offset: String(blobOffset), limit: PAGE_SIZE })));
  if (!data) return;
  // The last page can vanish after a deletion.
  if (!data.items.length && blobOffset) {
    blobOffset = Math.max(0, blobOffset - PAGE_SIZE);
    return blobs();
  }
  $('blob-summary').textContent = `${plural(data.total_matched, 'matching blob')}.`;
  if (data.items.length) {
    $('blob-data').replaceChildren(h('table', { class: 'blobs-table' },
      h('thead', {}, h('tr', {}, ['Hash', 'Type', 'Size', 'Stored', 'Origin', 'Backend', ''].map((t) => h('th', {}, t)))),
      h('tbody', {}, data.items.map(({ hash, metadata }) => h('tr', {},
        h('td', { 'data-label': 'Hash' }, h('button', { type: 'button', class: 'hash-btn', title: hash, onclick: () => run(() => openDetail(hash)) }, shortHash(hash))),
        h('td', { class: 'mono', 'data-label': 'Type' }, metadata.mime_type || 'unknown'),
        h('td', { class: 'mono', 'data-label': 'Size' }, bytes(metadata.size)),
        h('td', { class: 'muted', 'data-label': 'Stored', title: dateTime(metadata.created_at) }, age(metadata.created_at)),
        h('td', { 'data-label': 'Origin' }, metadata.origin === 'Upload' ? pill('upload') : pill('upstream')),
        h('td', { 'data-label': 'Backend' }, pill(metadata.location.S3 ? 's3' : 'local')),
        h('td', { 'data-label': 'Actions' }, h('div', { class: 'actions-cell' }, button('Inspect', () => openDetail(hash)), actionButton('quarantine', hash, blobs, [], 'ghost'))))))));
  } else if (isHash(filters.search)) {
    // Quarantined or never stored: the index does not know it, moderation does.
    $('blob-data').replaceChildren(h('div', { class: 'empty-state' },
      h('p', {}, 'This hash is not in the index. It may be quarantined or was never stored here.'),
      h('div', { class: 'row' }, ['restore', 'block', 'unblock'].map((a) => actionButton(a, filters.search, blobs)))));
  } else {
    $('blob-data').replaceChildren(empty('No blobs match these filters.'));
  }
  $('blob-pages').replaceChildren(
    h('span', { class: 'mono muted small' }, data.items.length ? `${count(blobOffset + 1)}–${count(blobOffset + data.items.length)} of ${count(data.total_matched)}` : ''),
    h('div', { class: 'row' },
      blobOffset ? button('Previous', () => { blobOffset = Math.max(0, blobOffset - PAGE_SIZE); return blobs(); }) : null,
      data.next_offset != null ? button('Next', () => { blobOffset = data.next_offset; return blobs(); }) : null));
}

const blobContent = (hash) => api(`/admin/api/blobs/${hash}/preview`);

async function loadPreview(box, hash, mime) {
  const content = await latest('detail', blobContent(hash));
  if (!content) return;
  dropPreview();
  previewUrl = URL.createObjectURL(new Blob([content], { type: mime }));
  const kind = mime.split('/')[0];
  const failed = () => box.replaceChildren(h('span', { class: 'muted' }, 'This browser cannot display the file.'));
  box.replaceChildren(kind === 'image'
    ? h('img', { src: previewUrl, alt: 'Blob preview', onerror: failed })
    : h(kind, { src: previewUrl, controls: true, onerror: failed }));
}

async function download(hash, extension) {
  const url = URL.createObjectURL(await blobContent(hash));
  h('a', { href: url, download: extension ? `${hash}.${extension}` : hash }).click();
  setTimeout(() => URL.revokeObjectURL(url), 10_000);
}

async function openDetail(hash) {
  const data = await latest('detail', api(`/admin/api/blobs/${hash}`));
  if (!data) return;
  dropPreview();
  const { metadata: meta, reports: filed, blocked } = data;
  const mime = meta.mime_type || '';
  // Never automatic: the content may be exactly what was reported.
  const box = h('div', { class: 'preview-box' });
  box.append(/^(image|video|audio)\//.test(mime)
    ? button(`Load preview (${bytes(meta.size)})`, () => loadPreview(box, hash, mime))
    : h('span', { class: 'muted' }, 'No preview for this type.'));
  const refresh = async () => { closeDetail(); await blobs(); };
  $('blob-detail').replaceChildren(
    h('div', { class: 'panel-head' },
      h('h2', {}, 'Blob details'),
      h('div', { class: 'row' },
        blocked ? pill('blocked', 'danger') : null,
        filed.length ? pill(plural(filed.length, 'report'), 'amber') : null,
        button('Close', closeDetail, 'ghost'))),
    h('div', { class: 'detail-grid' },
      h('div', {},
        kv([
          ['SHA-256', hash],
          ['Type', mime || 'unknown'],
          ['Size', `${bytes(meta.size)} (${count(meta.size)} bytes)`],
          ['Stored', dateTime(meta.created_at)],
          ['Expires', meta.expiration ? dateTime(meta.expiration) : 'no explicit expiration'],
          ['Origin', meta.origin === 'Upload' ? 'upload' : 'upstream cache'],
          ['Location', meta.location.S3 ? `S3: ${meta.location.S3.key}` : meta.location.Local],
        ]),
        h('div', { class: 'row' },
          button('Download', () => download(hash, meta.extension)),
          actionButton('quarantine', hash, refresh),
          actionButton('delete', hash, refresh),
          actionButton(blocked ? 'unblock' : 'block', hash, () => openDetail(hash)))),
      box));
  $('blob-detail').hidden = false;
  $('blob-detail').scrollIntoView({ block: 'nearest' });
}

/** Upload like any Nostr app would: the server's upload rules apply here too. */
async function upload(file, as) {
  if (!crypto.subtle) throw new Error('This browser only uploads over HTTPS or on 127.0.0.1.');
  const digest = await crypto.subtle.digest('SHA-256', await file.arrayBuffer());
  const hash = Array.from(new Uint8Array(digest), (v) => v.toString(16).padStart(2, '0')).join('');
  const type = file.type || 'application/octet-stream';
  const now = Math.floor(Date.now() / 1000);
  const event = await as.signEvent({
    kind: 24242,
    created_at: now,
    content: 'Upload file',
    tags: [['t', 'upload'], ['x', hash], ['expiration', String(now + 600)], ['server', location.hostname]],
  });
  const headers = { Authorization: `Nostr ${btoa(JSON.stringify(event))}`, 'X-SHA-256': hash };
  const check = async (response) => {
    if (response.ok) return;
    const reason = response.headers.get('X-Reason') || response.statusText || `HTTP ${response.status}`;
    throw new ApiError(response.status, response.status === 402
      ? 'Uploads cost money on this server, also for you. Use a Nostr app that can pay with Cashu, or switch payment for uploads off under Settings, Payments.'
      : [401, 403].includes(response.status) ? `${reason} You may not be allowed to upload. Check Settings, People.` : reason);
  };
  // Ask first: a refusal in the middle of a large upload has no readable reason.
  await check(await fetch('/upload', { method: 'HEAD', headers: { ...headers, 'X-Content-Type': type, 'X-Content-Length': String(file.size) } }));
  await check(await fetch('/upload', { method: 'PUT', headers: { ...headers, 'Content-Type': type }, body: file }));
}

export function initBlobs() {
  $('upload-button').addEventListener('click', () => $('upload-input').click());
  $('upload-input').addEventListener('change', () => run(async () => {
    const files = [...$('upload-input').files];
    // Selecting the same file again has to fire another change event.
    $('upload-input').value = '';
    if (!files.length) return;
    const as = await needSigner();
    const failed = [];
    let done = 0;
    $('upload-button').disabled = true;
    try {
      for (const [i, file] of files.entries()) {
        notice(`Uploading ${files.length > 1 ? `${i + 1} of ${files.length}: ` : ''}${file.name} (${bytes(file.size)})…`);
        try {
          await upload(file, as);
          done += 1;
        } catch (e) {
          failed.push(`${file.name}: ${errorMessage(e)}`);
          // The other files would be refused for the same reason.
          if ([401, 402, 403].includes(e.status)) break;
        }
      }
    } finally {
      $('upload-button').disabled = false;
    }
    if (getSigner() !== as) return;
    if (done) {
      await onRefreshStatus();
      if (getCurrentSection() === 'blobs') {
        blobOffset = 0;
        await blobs();
      }
    }
    if (failed.length) throw new Error(`${done ? `${plural(done, 'file')} uploaded. ` : ''}Not uploaded: ${failed.join(' ')}`);
    notice(`${plural(done, 'file')} uploaded.`, 'ok');
  }));

  $('blob-search').addEventListener('submit', (e) => {
    e.preventDefault();
    run(() => filterBlobs());
  });
  for (const id of ['blob-sort', 'blob-origin', 'blob-moderation', 'blob-backend', 'blob-min', 'blob-max']) {
    $(id).addEventListener('change', () => run(() => filterBlobs()));
  }
  $('mime-chips').addEventListener('click', (e) => {
    const chip = e.target.closest('.chip');
    if (!chip) return;
    $('blob-type').value = chip.dataset.mime;
    run(() => filterBlobs());
  });
}
