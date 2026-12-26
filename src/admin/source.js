import { ExtensionSigner } from 'applesauce-signers';
import {
  api,
  bunker,
  challenge,
  clearSigner,
  endSession,
  getPubkey,
  getSession,
  keepSession,
  latest,
  setOnSessionExpired,
  setPubkey,
  setSigner,
  storedSession,
} from './lib/api.js';
import { $, ask, button, errorMessage, h, initDialog, kv, notice, run } from './lib/dom.js';
import {
  ITEMS,
  amount,
  bytes,
  choice,
  lines,
  mediaExample,
  npub,
  originOf,
  plural,
  shortKey,
  split,
  text,
  truthy,
  unitsOf,
  webAddress,
} from './lib/format.js';
import { setModerationStatusRefresher } from './components/moderation.js';
import { overview, refreshStatus, setBrowseMimeHandler, showUptime } from './views/overview.js';
import { blobs, browseMime, closeDetail, configureBlobs, findBlob, initBlobs } from './views/blobs.js';
import { reports, setReportFindBlobHandler } from './views/reports.js';
import { access, initAccess } from './views/access.js';
import { initWallet, wallet } from './views/wallet.js';
import { activity, setActivityFindBlobHandler } from './views/activity.js';

initDialog();

// ---------------------------------------------------------------- session

const SECTIONS = ['overview', 'blobs', 'reports', 'settings', 'access', 'wallet', 'activity'];

function serverStatus(state) {
  $('status-dot').className = `pulse-dot ${state}`;
  $('status-label').textContent = { online: 'ONLINE', reloading: 'RELOADING' }[state] || 'STANDBY';
}

setInterval(() => showUptime(Boolean(getSession())), 10_000);

async function showGate() {
  $('workspace').hidden = true;
  $('sidebar-nav').hidden = true;
  $('identity-box').hidden = true;
  $('auth-gate').hidden = false;
  serverStatus('');
  showUptime(false);
  const response = await fetch('/admin/api/setup', { cache: 'no-store' });
  if (!response.ok) throw new Error('The server did not answer. Reload this page to try again.');
  const setup = await response.json();
  $('setup-panel').hidden = !setup.setup_required;
  $('connect-panel').hidden = setup.setup_required;

  const expected = originOf(setup.public_url);
  const warning = $('origin-warning');
  warning.hidden = !expected || expected === location.origin;
  warning.replaceChildren(
    'This server only accepts signatures made for its public URL. Open ',
    h('a', { href: `${expected}/admin/` }, `${expected}/admin/`),
    ` instead, or start Almond with ALMOND_PUBLIC_URL=${location.origin}.`,
  );
}

setOnSessionExpired(showGate);

async function enter(candidate, opened) {
  const via = candidate instanceof ExtensionSigner ? 'extension' : 'bunker';
  keepSession({ ...(opened || await api('/admin/api/session', 'POST', undefined, candidate)), via });
  setSigner(candidate);
  await openWorkspace();
}

async function openWorkspace() {
  let me;
  try {
    me = await api('/admin/api/me');
  } catch (e) {
    // No longer an administrator.
    if (e.status === 403) {
      keepSession(null);
      await showGate();
    }
    throw e;
  }
  setPubkey(me.pubkey);
  $('auth-gate').hidden = true;
  $('workspace').hidden = false;
  $('sidebar-nav').hidden = false;
  $('identity-box').hidden = false;
  $('identity-key').textContent = shortKey(me.pubkey);
  $('identity-key').title = npub(me.pubkey);
  $('identity-role').textContent = me.role;
  $('identity-role').className = `pill ${me.role === 'root' ? 'accent' : ''}`;
  $('bunker').value = $('setup-bunker').value = $('setup-token').value = '';
  $('request-id').value ||= crypto.randomUUID?.() || '';
  serverStatus('online');
  // The status also feeds the sidebar badges, whichever section opens first.
  if (currentSection() !== 'overview') await refreshStatus();
  await navigate();
}

async function claim(candidate) {
  const token = $('setup-token').value.trim();
  if (!token) throw new Error('Paste the setup token from the server log first.');
  const claimed = await api('/admin/api/setup/claim', 'POST', { token }, candidate);
  $('setup-panel').hidden = true;
  $('connect-panel').hidden = false;
  await enter(candidate, claimed.session);
  notice('You are now root administrator of this server.', 'ok');
}

/** Wire a pair of login buttons; `then` receives the connected signer. */
function loginForm(extensionId, formId, inputId, then) {
  const attempt = (connect) =>
    run(async () => {
      const controls = [$(extensionId), ...$(formId).elements];
      controls.forEach((c) => { c.disabled = true; });
      try {
        await then(await connect());
      } finally {
        controls.forEach((c) => { c.disabled = false; });
      }
    });
  $(extensionId).addEventListener('click', () =>
    attempt(async () => {
      if (!window.nostr) throw new Error('No Nostr browser extension found. Install a NIP-07 signer or use a bunker URI.');
      return new ExtensionSigner();
    }));
  $(formId).addEventListener('submit', (e) => {
    e.preventDefault();
    attempt(() => bunker($(inputId).value));
  });
}
loginForm('extension', 'bunker-form', 'bunker', enter);
loginForm('setup-extension', 'setup-bunker-form', 'setup-bunker', claim);

$('disconnect').addEventListener('click', () => run(async () => {
  if (staged.size && (await ask({
    title: 'Discard staged changes?',
    body: `${plural(staged.size, 'setting')} not saved yet.`,
    confirm: 'Discard and disconnect',
    danger: true,
  })) === null) return;
  clearSigner();
  const ended = getSession();
  keepSession(null);
  if (ended) await endSession(ended);
  staged.clear();
  forgetView();
  updateStagedBar();
  closeDetail();
  for (const id of ['withdrawal-data', 'blob-data', 'report-data', 'activity-data', 'wallet-data', 'settings-groups']) $(id).replaceChildren();
  await showGate();
}));

// ---------------------------------------------------------------- routing

const currentSection = () => {
  const name = location.hash.slice(1);
  return SECTIONS.includes(name) ? name : 'overview';
};
const loaders = { overview, blobs, reports, settings, access, wallet, activity };

async function navigate() {
  if (!getSession()) return;
  const current = currentSection();
  for (const name of SECTIONS) $(name).hidden = name !== current;
  for (const link of document.querySelectorAll('#sidebar-nav a')) {
    if (link.dataset.section === current) {
      link.setAttribute('aria-current', 'page');
      link.scrollIntoView({ block: 'nearest', inline: 'center' });
    } else link.removeAttribute('aria-current');
  }
  await loaders[current]();
}

/** Go to a section and load it, also when it is already open. */
async function go(section) {
  if (location.hash === `#${section}`) await navigate();
  else location.hash = section;
}

window.addEventListener('hashchange', () => run(navigate));
for (const b of document.querySelectorAll('[data-refresh]')) {
  b.addEventListener('click', () => run(loaders[b.dataset.refresh]));
}

// Wire cross-view handlers without circular imports.
setModerationStatusRefresher(refreshStatus);
setBrowseMimeHandler(browseMime);
setReportFindBlobHandler(findBlob);
setActivityFindBlobHandler(findBlob);
configureBlobs({ go, refreshStatus, currentSection });
initBlobs();
initAccess();
initWallet();

// ---------------------------------------------------------------- settings

/**
 * Every setting that can be changed here, in display order per tab.
 * kind: how it is edited. options: ready-made answers. when: only shown if it
 * matters. advanced: folded away. hint: live example for the current value.
 */
const SETTINGS = {
  public_url: { tab: 'basics', label: 'Web address of this server', kind: 'url', placeholder: 'https://media.example.com', help: 'What people type to reach it. You also sign in to this console at this address.' },
  homepage_enabled: { tab: 'basics', label: 'Show a start page', kind: 'bool', help: 'Visitors who open the address see a page about this server.' },
  list_enabled: { tab: 'basics', label: "Let apps list a person's files", kind: 'bool', help: 'Nostr apps use this to show uploaded files. It only works for people on your list.' },
  tls_enabled: { tab: 'basics', advanced: true, label: 'Handle HTTPS in Almond', kind: 'bool', help: 'Leave this off if another program, such as Caddy, nginx or Cloudflare, already provides https.' },
  tls_self_signed: { tab: 'basics', advanced: true, label: 'Create a test certificate', kind: 'bool', when: () => isOn('tls_enabled'), help: 'Browsers will warn about it. Only for trying things out.' },
  cors_origins: { tab: 'basics', advanced: true, label: 'Websites that may read server statistics', kind: 'list', item: 'website', help: 'Files can always be shown on any website. This is only about technical information.' },
  metrics_token: { tab: 'basics', advanced: true, label: 'Password for monitoring', kind: 'secret', generate: true, when: () => featureOn('monitoring'), required: () => featureOn('monitoring'), help: 'Enter it in your monitoring tool as the bearer token for /metrics. Copy it before you save; it is not shown again.' },
  serve_files_manifest_name: { tab: 'basics', advanced: true, label: 'Name of the checksum list for static files', kind: 'text', when: () => valueOf('serve_files_path') !== '' },
  serve_files_refresh_interval: { tab: 'basics', advanced: true, label: 'Look for new static files every', kind: 'duration', options: ['1m', '10m', '1h', '1d', '0'], zero: 'Never', when: () => valueOf('serve_files_path') !== '' },

  upload_access: { tab: 'people', label: 'Who can upload files?', kind: 'access' },
  allowed_npubs: { tab: 'people', label: 'Your list of people', kind: 'list', item: 'person', required: () => needsPeople(), missing: 'Add at least one person to your list. A choice you made under People depends on it.', help: 'Used by the choices above and below. Only people on this list can delete files from their Nostr apps.' },
  mirror_access: { tab: 'people', label: 'Who can copy files here from other servers?', kind: 'access', help: 'Apps use this to keep a second copy of a file. Usually the same as uploading.' },
  report_access: { tab: 'people', label: 'Can files be reported?', kind: 'choice', options: () => [
    ['off', 'No'],
    ['public', 'Yes, by anyone', 'Nothing happens to the file until you decide under Reports.'],
    ['wot', 'Only by your list and their network', 'Almond acts right away, without asking you.'],
  ] },
  report_action: { tab: 'people', label: 'What happens to a reported file?', kind: 'choice', when: () => valueOf('report_access') === 'wot', options: () => [
    ['quarantine', 'Take it offline', 'You can bring it back later.'],
    ['delete', 'Delete it', 'This cannot be undone.'],
  ] },
  dvm_kinds: { tab: 'people', label: 'Which automated services?', kind: 'list', item: 'kind', when: () => usesServices(), required: () => usesServices(), help: 'Enter the job numbers (event kinds) the services announce, for example 5207.' },
  dvm_relays: { tab: 'people', label: 'Where to look for these services', kind: 'list', item: 'relay', when: () => usesServices(), help: 'Leave empty to use the relays built into Almond.' },
  dvm_refresh_interval: { tab: 'people', advanced: true, label: 'Look for new services every', kind: 'duration', options: ['1m', '5m', '30m', '1h'], min: 1, when: () => usesServices() },
  custom_origin_access: { tab: 'people', advanced: true, label: 'May links name another server to fetch from?', kind: 'choice', options: () => [
    ['off', 'No'],
    ['wot', 'Yes, with a check', 'If a link names a person instead of a server, that person must be on your list or in its network.'],
    ['public', 'Yes', 'Anyone can make this server fetch a file from elsewhere.'],
  ] },
  auth_require_server_tag: { tab: 'people', advanced: true, label: 'Only accept permissions made for this server', kind: 'bool', help: 'Safer, but some older apps stop working.' },
  auth_max_ttl: { tab: 'people', advanced: true, label: 'Longest time an upload permission may be valid', kind: 'duration', options: ['1h', '12h', '24h', '7d'], min: 1 },
  auth_clock_skew: { tab: 'people', advanced: true, label: 'Accept clocks that are wrong by', kind: 'duration', options: ['10s', '30s', '1m', '5m'] },
  server_list_cache_ttl: { tab: 'people', advanced: true, label: "Remember a person's server list for", kind: 'duration', options: ['1h', '12h', '24h', '7d'] },

  blob_max_size: { tab: 'files', label: 'Largest file people can upload', kind: 'size', options: ['25MiB', '100MiB', '500MiB', '1GiB', '5GiB'], min: 1, hint: (v) => `Enough for ${mediaExample(v, true)}.` },
  upload_max_age: { tab: 'files', label: 'How long are uploads kept?', kind: 'duration', options: ['0', '1d', '7d', '30d', '365d'], zero: 'Forever', hint: (v) => `${v ? 'Older files are deleted automatically, including those already here.' : 'Files stay until someone deletes them.'}${lines(valueOf('cashu_paid')).includes('upload') ? ' Paid files are deleted when the paid time is over, but not before.' : ''}` },
  storage_max_size: { tab: 'files', label: 'Space Almond may use', kind: 'size', options: ['0', '10GiB', '50GiB', '200GiB', '1TiB'], zero: 'No limit', hint: (v) => (v ? `Room for ${mediaExample(v)}. When it is full, new uploads are refused. If more is stored already, copies from other servers and then the oldest uploads are deleted.` : 'Uploads stop only when the disk is nearly full.') },
  storage_min_free: { tab: 'files', label: 'Always keep this much disk space free', kind: 'size', options: ['256MiB', '1GiB', '5GiB', '20GiB'], hint: () => 'Uploads are refused below this, so the computer never runs out of space.' },
  storage_max_files: { tab: 'files', advanced: true, label: 'Number of files Almond may keep', kind: 'number', options: ['0', '1000', '10000', '100000', '1000000'], zero: 'No limit', hint: (v) => (v ? 'When it is reached, new uploads are refused.' : '') },
  cleanup_interval: { tab: 'files', advanced: true, label: 'Check for old files every', kind: 'duration', options: ['30s', '1m', '5m', '1h'], min: 1 },
  chunk_max_size: { tab: 'files', advanced: true, label: 'Largest piece of a split upload', kind: 'size', options: ['10MiB', '50MiB', '100MiB', '500MiB'], min: 1, help: 'Apps can send big files in pieces. A piece cannot be larger than the largest file.' },
  chunk_session_timeout: { tab: 'files', advanced: true, label: 'Give up on unfinished uploads after', kind: 'duration', options: ['10m', '30m', '2h', '1d'], min: 1 },
  chunk_max_sessions: { tab: 'files', advanced: true, label: 'Split uploads at the same time, in total', kind: 'number', options: ['32', '128', '512'] },
  chunk_max_sessions_per_pubkey: { tab: 'files', advanced: true, label: 'Split uploads at the same time, per person', kind: 'number', options: ['2', '8', '32'] },

  s3_endpoint: { tab: 'location', label: 'Provider', kind: 'provider', when: () => usesBucket(), required: () => usesBucket() },
  s3_bucket: { tab: 'location', label: 'Bucket name', kind: 'text', placeholder: 'my-media', when: () => usesBucket(), required: () => usesBucket(), help: 'Create the bucket at your provider first.' },
  s3_access_key_id: { tab: 'location', label: 'Access key ID', kind: 'secret', when: () => usesBucket(), required: () => usesBucket(), help: 'Your provider shows it when you create an access key. The key needs permission to read and write.' },
  s3_secret_access_key: { tab: 'location', label: 'Secret access key', kind: 'secret', when: () => usesBucket(), required: () => usesBucket(), help: 'Shown only once by most providers, together with the key ID.' },
  s3_region: { tab: 'location', advanced: true, label: 'Region', kind: 'text', placeholder: 'auto', when: () => usesBucket(), help: 'Filled in for you when you pick a known provider.' },
  s3_force_path_style: { tab: 'location', advanced: true, label: 'Put the bucket name after the address', kind: 'bool', when: () => usesBucket(), help: 'Self-hosted storage usually needs this.' },

  upstream_servers: { tab: 'others', label: 'Which servers?', kind: 'list', item: 'server', when: () => featureOn('upstream'), required: () => featureOn('upstream'), help: 'Addresses of Blossom servers. Almond asks all of them.' },
  upstream_mode: { tab: 'others', label: 'When a file is found there', kind: 'choice', when: () => usesUpstream(), options: () => [
    ['proxy', 'Deliver it from here and keep a copy', 'Fast next time. Uses your disk space and bandwidth.'],
    ['redirect-and-cache', 'Send the visitor there and keep a copy', 'The next visitor gets it from here.'],
    ['redirect', 'Only send the visitor there', 'Uses no disk space.'],
  ] },
  upstream_cache_ttl: { tab: 'others', label: 'How long are these copies kept?', kind: 'duration', options: ['1h', '1d', '7d', '30d', '0'], zero: 'As long as there is space', when: () => usesUpstream() && valueOf('upstream_mode') !== 'redirect' },
  upstream_max_download_size: { tab: 'others', label: 'Largest file to keep a copy of', kind: 'size', options: ['25MiB', '100MiB', '500MiB', '1GiB', '0'], zero: 'Same as for uploads', when: () => usesUpstream() && valueOf('upstream_mode') !== 'redirect', hint: (v) => (v ? `Enough for ${mediaExample(v, true)}. Larger files are still delivered, but not kept.` : '') },
  hls_mirror_concurrency: { tab: 'others', advanced: true, label: 'Video parts copied at the same time', kind: 'number', options: ['2', '4', '8'], help: 'For streaming videos that consist of many small files.' },

  cashu_paid: { tab: 'payments', label: 'What costs money?', kind: 'checks', options: [['upload', 'Uploading a file'], ['mirror', 'Copying a file here from another server'], ['download', 'Downloading a file']], when: () => featureOn('payments'), required: () => featureOn('payments') },
  cashu_mint: { tab: 'payments', label: 'Which mint do you accept?', kind: 'url', placeholder: 'https://mint.example.com', when: () => featureOn('payments'), required: () => featureOn('payments'), help: 'A mint issues the digital cash and holds the real money, so choose one you trust.' },
  cashu_price_per_mib: { tab: 'payments', label: 'Price per MB, in sats', kind: 'number', options: ['1', '2', '5', '10'], when: () => featureOn('payments'), hint: (v) => `A 3 MB photo costs ${plural(3 * v, 'sat')}, a 100 MB video ${plural(100 * v, 'sat')}. Uploads are charged again for every 30 days.` },
};

/** Settings that only the person starting the server can change. */
const FIXED = {
  storage_path: 'Folder for files', bind_addr: 'Listens on', admin_npubs: 'Root administrators', admin_enabled: 'Admin console',
  managed_config: 'Settings file', config: 'Startup file', tls_cert: 'HTTPS certificate', tls_key: 'HTTPS key',
  cashu_wallet_path: 'Wallet file', serve_files_path: 'Folder for static files', serve_files_manifest_dir: 'Folder for the checksum list',
};

let config = null;
let settingsTab = 'basics';
/** name -> new value as text; null goes back to the default. */
const staged = new Map();
/** Choices the stored values cannot express yet, such as "your list" while it is empty. */
const view = { list: new Set(), custom: new Set(), invalid: new Set(), advanced: new Set(), features: new Map(), checked: false, provider: null, linkedChunk: false };

function forgetView() {
  view.list.clear();
  view.custom.clear();
  view.invalid.clear();
  view.features.clear();
  view.checked = false;
  view.provider = null;
  view.linkedChunk = false;
}

const isEditable = (name) => Boolean(config.settings[name]?.editable && config.writable);

/** Value the server will use once everything staged is saved. */
function valueOf(name) {
  const field = config.settings[name];
  if (!field) return '';
  let value = staged.has(name) ? staged.get(name) ?? (field.editable ? field.default : field.saved) : field.saved;
  if (SETTINGS[name]?.kind === 'choice' || SETTINGS[name]?.kind === 'access') value = choice(value);
  return text(value);
}
const isOn = (name) => truthy(valueOf(name));
const people = () => lines(valueOf('allowed_npubs'));
const usesServices = () => ['upload_access', 'mirror_access'].some((name) => valueOf(name) === 'dvm');
const usesUpstream = () => featureOn('upstream') || valueOf('custom_origin_access') !== 'off';
const hasSecret = (name) => (staged.has(name) ? Boolean(staged.get(name)) : Boolean(config.settings[name].saved?.configured));
const BUCKET = ['s3_endpoint', 's3_bucket', 's3_access_key_id', 's3_secret_access_key'];
const hasBucketValue = (name) => (SETTINGS[name].kind === 'secret' ? hasSecret(name) : valueOf(name) !== '');

/**
 * Optional parts of the server, each behind one switch. The server has no such
 * switch: a part is on when its values are set, so switching off clears them.
 */
const FEATURES = {
  bucket: { tab: 'location', label: 'Store files in the cloud (S3)', help: 'For large collections. New files go to a storage provider such as Cloudflare R2 instead of this computer.',
    off: 'Files are stored in a folder on this computer.', note: 'Files are not moved. What is in the cloud is no longer available here after you switch this off.',
    fields: [...BUCKET, 's3_region', 's3_force_path_style'], stored: () => BUCKET.some(hasBucketValue) },
  upstream: { tab: 'others', label: 'Fetch missing files from other servers', help: 'If someone asks for a file that is not here, Almond looks for it on other Blossom servers.',
    off: 'Only files stored here are delivered.', fields: ['upstream_servers'], stored: () => valueOf('upstream_servers') !== '' },
  payments: { tab: 'payments', label: 'Charge money', help: 'People pay with Cashu, a digital cash for Bitcoin. You need no account with a payment provider.',
    off: 'Everything is free.', note: 'Withdraw your balance under Wallet before you switch this off. You cannot reach it while this is off. In Docker, keep the folder of the wallet file on a volume, otherwise the money is lost when the container is replaced.', fields: ['cashu_paid'], stored: () => valueOf('cashu_paid') !== '', start: () => stage('cashu_paid', 'upload') },
  monitoring: { tab: 'basics', advanced: true, label: 'Let a monitoring tool read statistics', help: 'For tools such as Prometheus or Grafana.',
    fields: ['metrics_token'], stored: () => hasSecret('metrics_token'), start: () => stage('metrics_token', newPassword()) },
};
const featureOn = (id) => view.features.get(id) ?? FEATURES[id].stored();
const newPassword = () => Array.from(crypto.getRandomValues(new Uint8Array(24)), (b) => b.toString(16).padStart(2, '0')).join('');
const usesBucket = () => featureOn('bucket');
const needsPeople = () => valueOf('report_access') === 'wot' || ['upload_access', 'mirror_access'].some((name) => ['list', 'wot'].includes(accessChoice(name, valueOf(name))));
const isMissing = (name) => Boolean(SETTINGS[name].required?.()) && !(SETTINGS[name].kind === 'secret' ? hasSecret(name) : valueOf(name) !== '');

function readable(name, value) {
  const { kind, zero } = SETTINGS[name];
  const total = amount(kind, value);
  if (Number.isNaN(total)) return text(value);
  if (!total && zero) return zero;
  if (kind === 'number') return Number(total).toLocaleString('en-US');
  const [n, unit] = split(kind, value);
  if (kind === 'duration' && total === 365 * 86400) return '1 year';
  const label = unitsOf(kind)[unit][0];
  return `${Number(n).toLocaleString('en-US')} ${kind === 'duration' && n === 1 ? label.slice(0, -1) : label}`;
}

function sameValue(name, a, b) {
  const { kind } = SETTINGS[name];
  if (kind === 'bool') return truthy(a) === truthy(b);
  if (kind === 'choice' || kind === 'access') return choice(a) === choice(b);
  if (['size', 'duration', 'number'].includes(kind) && text(a) && text(b)) return amount(kind, a) === amount(kind, b);
  if (kind === 'list') return lines(text(a)).join() === lines(text(b)).join();
  if (kind === 'checks') return lines(text(a)).sort().join() === lines(text(b)).sort().join();
  return text(a) === text(b);
}

/** Remember a change; an empty value means "not set". */
function stage(name, value) {
  const field = config.settings[name];
  const secret = SETTINGS[name].kind === 'secret';
  if (secret ? !value : sameValue(name, value, field.saved)) staged.delete(name);
  else if (value === '') {
    if (field.managed != null) staged.set(name, null);
    else staged.delete(name);
  } else staged.set(name, value);

  if (name === 'chunk_max_size') view.linkedChunk = false;
  if (name === 'blob_max_size' && isEditable('chunk_max_size')) {
    // A piece may not exceed the whole; follow the limit instead of failing.
    if (view.linkedChunk) staged.delete('chunk_max_size');
    view.linkedChunk = amount('size', valueOf('chunk_max_size')) > amount('size', valueOf('blob_max_size'));
    if (view.linkedChunk) staged.set('chunk_max_size', valueOf('blob_max_size'));
  }
  updateStagedBar();
}

/** Same, for controls that change what else is on screen. */
function pick(name, value) {
  stage(name, value);
  renderSettings();
}

function useDefault(name) {
  view.custom.delete(name);
  view.invalid.delete(name);
  view.list.delete(name);
  if (config.settings[name].managed != null) staged.set(name, null);
  else staged.delete(name);
  if (name === 's3_endpoint') view.provider = null;
  renderSettings();
}

/** What a value means, in the words of its control. */
function describe(name, value) {
  const { kind, options } = SETTINGS[name];
  if (kind === 'secret') return value === null || value === '' ? 'none' : 'new value';
  if (kind === 'bool') return truthy(value) ? 'on' : 'off';
  if (kind === 'access') return accessOptions(name).find(([id]) => id === accessChoice(name, value))?.[1] ?? text(value);
  if (kind === 'choice') return options().find(([id]) => id === choice(value))?.[1] ?? text(value);
  if (kind === 'checks') return options.filter(([id]) => lines(text(value)).includes(id)).map(([, label]) => label.toLowerCase()).join(', ') || 'nothing';
  if (kind === 'list') return text(value) ? plural(lines(text(value)).length, 'entry').replace('entrys', 'entries') : 'empty';
  if (['size', 'duration', 'number'].includes(kind)) return readable(name, value);
  return text(value) || 'not set';
}

/** Reasons the server would refuse the values, with the place to fix them. */
function problems() {
  const found = [];
  const add = (name, message) => found.push({ name, tab: SETTINGS[name].tab, message });
  for (const input of document.querySelectorAll('.adder input')) {
    if (input.value.trim()) add(input.dataset.name, `You typed something under "${SETTINGS[input.dataset.name].label}" but did not add it. Select Add or clear the field.`);
  }
  for (const name of view.invalid) if (!SETTINGS[name].when || SETTINGS[name].when()) add(name, `"${SETTINGS[name].label}" needs a valid value.`);
  for (const [name, setting] of Object.entries(SETTINGS)) {
    if (config.settings[name] && isMissing(name) && (staged.size || view.features.size || view.list.size)) add(name, setting.missing || `"${setting.label}" is required.`);
  }
  if (amount('size', valueOf('chunk_max_size')) > amount('size', valueOf('blob_max_size'))) {
    add('blob_max_size', `The largest file cannot be smaller than ${readable('chunk_max_size', valueOf('chunk_max_size'))}, the largest piece of a split upload.`);
  }
  return found;
}

function updateStagedBar() {
  const n = staged.size;
  $('staged-bar').hidden = !n && !view.list.size && !view.invalid.size && !view.features.size;
  $('staged-summary').textContent = n ? plural(n, 'unsaved change') : 'Not finished yet';
  $('nav-staged-count').textContent = n || '';
  if (!config) return;
  $('staged-list').replaceChildren(...[...staged].map(([name, value]) => h('li', {},
    h('span', {}, SETTINGS[name].label),
    h('span', { class: 'muted' }, SETTINGS[name].kind === 'secret'
      ? describe(name, value)
      : `${describe(name, config.settings[name].saved)} → ${describe(name, valueOf(name))}`))));
  for (const row of document.querySelectorAll('.setting-row')) {
    const { name } = row.dataset;
    if (!name) continue;
    row.classList.toggle('dirty', staged.has(name));
    row.classList.toggle('missing', view.checked && isMissing(name));
    const hint = row.querySelector('.setting-hint');
    if (hint) hint.textContent = view.invalid.has(name) ? 'Enter a whole number.' : SETTINGS[name].hint(amount(SETTINGS[name].kind, valueOf(name)));
  }
  for (const tab of $('settings-tabs').children) {
    tab.classList.toggle('changed', [...staged.keys()].some((name) => SETTINGS[name].tab === tab.dataset.group));
  }
}

// Controls. Each returns one element; `data-key` lets focus survive a redraw.

/** Radio list with an explanation per answer. */
const optionList = (name, options, selected, disabled, onpick) =>
  h('div', { class: 'option-list', role: 'radiogroup', 'aria-label': SETTINGS[name]?.label || name },
    options.map(([id, label, detail, blocked]) => h('label', { class: `option ${blocked ? 'blocked' : ''}` },
      h('input', { type: 'radio', name: `option-${name}`, checked: id === selected, disabled: disabled || Boolean(blocked), 'data-key': `${name}:${id}`, onchange: () => onpick(id) }),
      h('span', {}, h('span', { class: 'option-label' }, label), detail || blocked ? h('span', { class: 'option-detail' }, blocked || detail) : null))));

function accessChoice(name, value) {
  const mode = choice(value);
  return mode === 'public' && (people().length || view.list.has(name)) ? 'list' : mode;
}

const accessOptions = () => [
  ['public', 'Everyone', 'Anyone with a Nostr account.', people().length ? 'Not possible while there are people on your list. Remove them first.' : null],
  ['list', 'Only people on your list', 'Good for yourself, family or a team.'],
  ['wot', 'Your list and their network', 'Also everyone followed by at least 4 of the people that the first person on your list follows.'],
  ['dvm', 'Your list and automated services', 'For bots that offer jobs on Nostr (DVMs).'],
  ['off', 'Nobody'],
];

function pickAccess(name, id) {
  if (id === 'list') view.list.add(name);
  else view.list.delete(name);
  pick(name, id === 'list' ? 'public' : id);
}

/** Ready-made amounts plus a number field for anything else. */
function amountPicker(name, disabled) {
  const { kind, options, label, min = 0, zero } = SETTINGS[name];
  const value = valueOf(name);
  const known = options.find((o) => amount(kind, o) === amount(kind, value));
  const custom = view.custom.has(name) || known === undefined;
  const chip = (id, content, active, onclick) =>
    h('button', { type: 'button', class: `chip ${active ? 'active' : ''}`, 'aria-pressed': String(active), disabled, 'data-key': `${name}:${id}`, onclick }, content);
  const row = h('div', { class: 'picker', role: 'group', 'aria-label': label },
    options.map((o) => chip(o, readable(name, o), !custom && o === known, () => {
      view.custom.delete(name);
      view.invalid.delete(name);
      pick(name, o);
    })),
    chip('custom', 'Other', custom, () => {
      view.custom.add(name);
      renderSettings();
      document.querySelector(`[data-key="${name}:number"]`)?.focus();
    }));
  if (custom) {
    const [n, unit] = unitsOf(kind) ? split(kind, value) : [amount(kind, value), ''];
    const number = h('input', { type: 'number', class: 'mono', min: String(min), step: '1', value: String(n), disabled, 'aria-label': `${label}: number`, 'data-key': `${name}:number` });
    const units = unitsOf(kind) && h('select', { disabled, 'aria-label': `${label}: unit`, 'data-key': `${name}:unit` },
      Object.entries(unitsOf(kind)).filter(([id]) => id !== 'B' || unit === 'B').map(([id, [labelText]]) => h('option', { value: id, selected: id === unit }, labelText)));
    const change = () => {
      const valid = /^\d+$/.test(number.value) && Number(number.value) >= min;
      number.setAttribute('aria-invalid', String(!valid));
      if (valid) view.invalid.delete(name);
      else view.invalid.add(name);
      if (valid) stage(name, Number(number.value) === 0 ? '0' : `${Number(number.value)}${units ? units.value : ''}`);
      else updateStagedBar();
    };
    number.addEventListener('input', change);
    units?.addEventListener('change', change);
    row.append(h('span', { class: 'custom-amount' }, number, units || null, zero && !disabled ? h('span', { class: 'muted small' }, `0 = ${zero.toLowerCase()}`) : null));
  }
  return row;
}

function listEditor(name, disabled) {
  const { item, label } = SETTINGS[name];
  const { placeholder, parse, show = (value) => value } = ITEMS[item];
  const values = lines(valueOf(name));
  const mePubkey = getPubkey();
  const save = (next) => {
    if (name === 'allowed_npubs' && !next.length) {
      // Stored as "public" plus a list: an empty list would silently admit everyone.
      for (const accessKey of ['upload_access', 'mirror_access']) {
        if (isEditable(accessKey) && accessChoice(accessKey, valueOf(accessKey)) === 'list') view.list.add(accessKey);
      }
    }
    pick(name, [...new Set(next)].join(','));
  };
  const input = h('input', { type: 'text', class: 'mono', placeholder, autocomplete: 'off', 'aria-label': `Add to: ${label}`, 'data-name': name, 'data-key': `${name}:add` });
  const add = () => run(() => save([...values, ...lines(input.value).map(parse)]));
  input.addEventListener('keydown', (e) => {
    if (e.key !== 'Enter') return;
    e.preventDefault();
    add();
  });
  const me = item === 'person' && !values.includes(npub(mePubkey));
  return h('div', { class: 'list-editor' },
    values.length
      ? h('ul', {}, values.map((value) => h('li', {},
        h('span', { class: 'mono', title: value }, show(value, mePubkey)),
        disabled ? null : h('button', { type: 'button', class: 'btn small ghost', 'aria-label': `Remove ${value}`, onclick: () => save(values.filter((v) => v !== value)) }, 'Remove'))))
      : h('p', { class: 'muted small' }, 'Nothing added yet.'),
    disabled ? null : h('div', { class: 'adder' }, input, button('Add', add), me ? button('Add myself', () => save([...values, npub(mePubkey)])) : null));
}

const PROVIDERS = {
  r2: { label: 'Cloudflare R2', ask: 'Account ID', placeholder: '32 letters and digits', help: 'Shown in the Cloudflare dashboard on the R2 page.', match: /^https:\/\/([^./]+)\.r2\.cloudflarestorage\.com\/?$/, build: (id) => `https://${id}.r2.cloudflarestorage.com`, region: () => 'auto' },
  b2: { label: 'Backblaze B2', ask: 'Region', placeholder: 'us-west-004', help: 'Part of the endpoint shown for your bucket: s3.REGION.backblazeb2.com.', match: /^https:\/\/s3\.([^./]+)\.backblazeb2\.com\/?$/, build: (region) => `https://s3.${region}.backblazeb2.com`, region: (region) => region },
  aws: { label: 'Amazon S3', ask: 'Region', placeholder: 'eu-central-1', help: 'Shown next to your bucket in the AWS console.', match: /^https:\/\/s3\.([^./]+)\.amazonaws\.com\/?$/, build: (region) => `https://s3.${region}.amazonaws.com`, region: (region) => region },
  own: { label: 'MinIO or Garage', ask: 'Address', placeholder: 'http://192.168.1.10:9000', help: 'The address of your own storage server.', pathStyle: true },
  other: { label: 'Another provider', ask: 'S3 endpoint', placeholder: 'https://s3.example.com', help: 'Look for "S3 endpoint" at your provider.' },
};

function currentProvider() {
  if (view.provider) return view.provider;
  const endpoint = valueOf('s3_endpoint');
  if (!endpoint) return null;
  return Object.keys(PROVIDERS).find((id) => PROVIDERS[id].match?.test(endpoint)) || (isOn('s3_force_path_style') ? 'own' : 'other');
}

function providerPicker(name, disabled) {
  const id = currentProvider();
  const provider = PROVIDERS[id];
  const endpoint = valueOf(name);
  const fill = (stageName, value) => { if (isEditable(stageName)) stage(stageName, value); };
  const chips = h('div', { class: 'picker', role: 'group', 'aria-label': 'Provider' }, Object.entries(PROVIDERS).map(([key, p]) =>
    h('button', { type: 'button', class: `chip ${key === id ? 'active' : ''}`, 'aria-pressed': String(key === id), disabled, 'data-key': `provider:${key}`, onclick: () => {
      if (key === id) return;
      view.provider = key;
      view.invalid.delete(name);
      stage(name, '');
      fill('s3_region', 'auto');
      fill('s3_force_path_style', String(Boolean(p.pathStyle)));
      renderSettings();
    } }, p.label)));
  if (!provider) return chips;
  // Switching providers over a saved endpoint must not show the old one.
  const shown = provider.match ? provider.match.exec(endpoint)?.[1] || '' : staged.get(name) === null ? '' : endpoint;
  return h('div', { class: 'stack' }, chips,
    h('label', { class: 'field' }, provider.ask,
      h('input', { type: 'text', class: 'mono', value: shown, placeholder: provider.placeholder, disabled, autocomplete: 'off', 'data-key': 'provider:value', oninput: (e) => {
        const value = e.target.value.trim();
        let nextEndpoint = '';
        view.invalid.delete(name);
        if (value && provider.build) {
          if (/^[a-z0-9-]+$/i.test(value)) nextEndpoint = provider.build(value);
          else view.invalid.add(name);
        } else if (value) {
          try {
            nextEndpoint = webAddress(value, provider.pathStyle ? ['http', 'https'] : ['https', 'http']).href.replace(/\/$/, '');
          } catch {
            view.invalid.add(name);
          }
        }
        e.target.setAttribute('aria-invalid', String(view.invalid.has(name)));
        if (view.invalid.has(name)) return updateStagedBar();
        stage(name, nextEndpoint);
        if (provider.region) fill('s3_region', value ? provider.region(value) : 'auto');
      } }),
      h('span', { class: 'setting-help' }, provider.help)));
}

function toggleFeature(id, on) {
  const { fields, stored, start } = FEATURES[id];
  for (const name of fields) {
    view.invalid.delete(name);
    // Forget half-made changes in both directions, then clear what is saved.
    if (isEditable(name)) staged.delete(name);
    if (!on && isEditable(name) && config.settings[name].managed != null) staged.set(name, null);
  }
  view.provider = null;
  view.features.set(id, on);
  if (on && !stored()) start?.();
  // Nothing left to remember once the values say the same.
  if (stored() === on) view.features.delete(id);
  renderSettings();
}

function featureRow(id) {
  const { label, help, off, note, fields } = FEATURES[id];
  const on = featureOn(id);
  const locked = fields.some((name) => !isEditable(name));
  return h('div', { class: 'setting-row inline feature' },
    h('div', { class: 'setting-meta' },
      rowHead(label, locked),
      h('p', { class: 'setting-help' }, help),
      !on && off ? h('p', { class: 'setting-help' }, `Currently off. ${off}`) : null,
      on && note ? h('p', { class: 'setting-help' }, note) : null),
    h('label', { class: 'toggle' }, h('input', { type: 'checkbox', role: 'switch', checked: on, disabled: locked, 'aria-label': label, 'data-key': `feature:${id}`, onchange: (e) => toggleFeature(id, e.target.checked) })));
}

function secretInput(name, disabled) {
  const { label, generate } = SETTINGS[name];
  const change = staged.get(name);
  const input = h('input', {
    // A generated password has to be readable once, to copy it.
    type: generate && change ? 'text' : 'password', class: 'mono', disabled, autocomplete: 'new-password', 'aria-label': label, value: change || '',
    placeholder: hasSecret(name) ? 'Saved. Type to replace it' : 'Not set', 'data-key': `${name}:input`, oninput: (e) => stage(name, e.target.value.trim()),
  });
  return h('div', { class: 'adder-row' }, input, generate && !disabled
    ? button('Create a new one', () => pick(name, newPassword()))
    : null);
}

function settingControl(name, disabled) {
  const { kind, label, options, placeholder } = SETTINGS[name];
  const value = valueOf(name);
  switch (kind) {
    case 'bool':
      return h('label', { class: 'toggle' }, h('input', { type: 'checkbox', role: 'switch', checked: truthy(value), disabled, 'aria-label': label, 'data-key': name, onchange: (e) => pick(name, String(e.target.checked)) }));
    case 'access':
      return optionList(name, accessOptions(), accessChoice(name, value), disabled, (id) => pickAccess(name, id));
    case 'choice':
      return optionList(name, options(), value, disabled, (id) => pick(name, id));
    case 'checks': {
      const selected = lines(value);
      return h('div', { class: 'option-list' }, options.map(([id, optionLabel]) => h('label', { class: 'option' },
        h('input', { type: 'checkbox', checked: selected.includes(id), disabled, 'data-key': `${name}:${id}`, onchange: (e) => pick(name, options.map(([o]) => o).filter((o) => (o === id ? e.target.checked : selected.includes(o))).join(',')) }),
        h('span', { class: 'option-label' }, optionLabel))));
    }
    case 'size':
    case 'duration':
    case 'number':
      return amountPicker(name, disabled);
    case 'list':
      return listEditor(name, disabled);
    case 'provider':
      return providerPicker(name, disabled);
    case 'secret':
      return secretInput(name, disabled);
    default:
      return h('input', { type: 'text', class: 'mono wide', disabled, autocomplete: 'off', 'aria-label': label, value, placeholder, 'data-key': name,
        oninput: (e) => {
          const typed = e.target.value.trim();
          let next = typed;
          view.invalid.delete(name);
          if (kind === 'url' && typed) {
            try {
              const url = webAddress(typed);
              next = url.pathname === '/' ? url.origin : url.href;
            } catch {
              view.invalid.add(name);
            }
          }
          e.target.setAttribute('aria-invalid', String(view.invalid.has(name)));
          if (view.invalid.has(name)) updateStagedBar();
          else stage(name, next);
        } });
  }
}

const rowHead = (label, locked, title, required, by = '') => h('div', { class: 'setting-title' },
  h('h3', { class: 'setting-name', title }, label),
  required ? h('span', { class: 'required' }, 'Required') : null,
  locked ? h('span', { class: 'pill locked' }, by ? `Set by ${by}` : 'Set outside') : null);

/** What sets a value from outside: an environment variable or a flag. */
const outside = () => Object.keys(SETTINGS).filter((name) => config.settings[name]?.set_by.length);

/** One explanation for every locked setting, instead of the same text on each row. */
function outsideNote() {
  const names = outside();
  if (!names.length || !config.writable) return null;
  const lost = names.filter((name) => {
    const { managed, saved, default: fallback } = config.settings[name];
    return SETTINGS[name].kind === 'secret' ? managed == null : text(managed ?? fallback) !== text(saved);
  });
  return h('details', { class: 'panel outside', open: view.outside, ontoggle: (e) => { view.outside = e.target.open; } },
    h('summary', {}, `${plural(names.length, 'setting')} ${names.length === 1 ? 'is' : 'are'} set outside`),
    h('p', { class: 'setting-help' }, 'To change them here, delete them there (Docker, Coolify, command line) and restart. The values stay the same.',
      lost.length ? ` Except these, which you have to set again: ${lost.map((name) => SETTINGS[name].label).join(', ')}.` : ''),
    kv(names.map((name) => [SETTINGS[name].label, config.settings[name].set_by.join(', ')])));
}

function settingRow(name) {
  const { label, help, kind, hint } = SETTINGS[name];
  const field = config.settings[name];
  const editable = isEditable(name);
  const changed = config.writable && (field.managed != null ? staged.get(name) !== null : staged.has(name));
  const fallback = field.default == null ? '' : ` (${describe(name, field.default)})`;
  return h('div', { class: `setting-row ${kind === 'bool' ? 'inline' : ''}`, 'data-name': name },
    h('div', { class: 'setting-meta' },
      rowHead(label, !editable, `ALMOND_${name.toUpperCase()}`, SETTINGS[name].required?.(), field.set_by.join(', ')),
      help ? h('p', { class: 'setting-help' }, help) : null),
    settingControl(name, !editable),
    hint ? h('p', { class: 'setting-hint', 'aria-live': 'polite' }) : null,
    changed && (field.default != null || kind === 'secret') && kind !== 'bool' && kind !== 'provider' && kind !== 'list' && !SETTINGS[name].required?.()
      ? h('button', { type: 'button', class: 'link-btn', onclick: () => useDefault(name) }, kind === 'secret' ? 'Remove' : `Back to the default${fallback}`)
      : null);
}

// Starting points: one answer sets the handful of values that belong together.
const GOAL_FIELDS = ['upload_access', 'mirror_access', 'allowed_npubs', 'upload_max_age', 'storage_max_size'];
const GOALS = {
  personal: { label: 'My own files', text: 'Only you can upload. Files stay forever.', set: { upload_access: 'public', mirror_access: 'public', upload_max_age: '0', storage_max_size: '0' }, list: () => [npub(getPubkey())],
    active: () => accessChoice('upload_access', valueOf('upload_access')) === 'list' && people().join() === npub(getPubkey()) && !amount('duration', valueOf('upload_max_age')) && !amount('size', valueOf('storage_max_size')) },
  community: { label: 'Friends and community', text: 'You can upload, and everyone who is well known among the people you follow.', set: { upload_access: 'wot', mirror_access: 'wot' }, list: () => [...new Set([npub(getPubkey()), ...people()])],
    active: () => valueOf('upload_access') === 'wot' },
  open: { label: 'Open to everyone', text: 'Anyone can upload. Files are deleted after 30 days, and 50 GB is the limit.', set: { upload_access: 'public', mirror_access: 'public', allowed_npubs: '', upload_max_age: '30d', storage_max_size: '50GiB' },
    active: () => accessChoice('upload_access', valueOf('upload_access')) === 'public' && amount('duration', valueOf('upload_max_age')) > 0 },
  relay: { label: 'Speed up other servers', text: 'Nobody uploads here. Almond keeps copies of files from servers you choose.', set: { upload_access: 'off', mirror_access: 'off' }, then: 'others',
    active: () => valueOf('upload_access') === 'off' && usesUpstream() },
};

function pickGoal(goal) {
  view.list.clear();
  for (const name of GOAL_FIELDS) {
    staged.delete(name);
    view.custom.delete(name);
    view.invalid.delete(name);
  }
  const wanted = { ...goal.set };
  // The network is built around the first person, so the order matters.
  if (goal.list) wanted.allowed_npubs = goal.list().join(',');
  const skipped = [];
  for (const [name, value] of Object.entries(wanted)) {
    if (isEditable(name)) stage(name, value);
    else if (!sameValue(name, value, valueOf(name))) skipped.push(SETTINGS[name].label);
  }
  if (goal.then) {
    settingsTab = goal.then;
    if (!featureOn('upstream')) view.features.set('upstream', true);
  }
  renderSettings();
  if (goal.then) notice('Now add the servers whose files you want to keep copies of.');
  if (skipped.length) notice(`Not changed, because it is set outside this console: ${skipped.join(', ')}.`);
}

function goalPicker() {
  return h('div', { class: 'panel' },
    h('h2', {}, 'What is this server for?'),
    h('p', { class: 'muted' }, 'Pick what fits best and Almond fills in suitable settings. You can change every detail before you save.'),
    h('div', { class: 'goals' }, Object.entries(GOALS).map(([id, goal]) => {
      const active = goal.active();
      return h('button', { type: 'button', class: `goal ${active ? 'active' : ''}`, 'aria-pressed': String(active), disabled: !config.writable, 'data-key': `goal:${id}`, onclick: () => run(() => pickGoal(goal)) },
        h('span', { class: 'option-label' }, goal.label), h('span', { class: 'option-detail' }, goal.text));
    })));
}

function renderSettings() {
  const focused = document.activeElement?.dataset?.key;
  for (const tab of $('settings-tabs').children) {
    const active = tab.dataset.group === settingsTab;
    tab.classList.toggle('active', active);
    tab.setAttribute('aria-pressed', active);
  }
  const names = Object.keys(SETTINGS).filter((n) => SETTINGS[n].tab === settingsTab && config.settings[n] && (!SETTINGS[n].when || SETTINGS[n].when()));
  const main = names.filter((n) => !SETTINGS[n].advanced).map(settingRow);
  const advanced = names.filter((n) => SETTINGS[n].advanced).map(settingRow);
  for (const [id, feature] of Object.entries(FEATURES)) {
    if (feature.tab !== settingsTab) continue;
    const rows = feature.advanced ? advanced : main;
    const first = rows.findIndex((row) => feature.fields.includes(row.dataset.name));
    rows.splice(first < 0 ? (feature.advanced ? rows.length : 0) : first, 0, featureRow(id));
  }
  if (settingsTab === 'basics') {
    const fixed = Object.keys(config.settings).filter((n) => !SETTINGS[n] && text(config.settings[n].saved));
    advanced.push(h('div', { class: 'setting-row' },
      rowHead('Fixed at startup', false),
      h('p', { class: 'setting-help' }, 'These can only be changed where the server is started.'),
      kv(fixed.map((n) => [FIXED[n] || n.replaceAll('_', ' '), text(config.settings[n].saved).replaceAll(',', ', ')]))));
  }
  $('settings-groups').replaceChildren(...[
    outsideNote(),
    settingsTab === 'basics' ? goalPicker() : null,
    h('div', { class: 'panel setting-list' }, main),
    advanced.length
      ? h('details', { class: 'panel advanced', open: view.advanced.has(settingsTab), ontoggle: (e) => { if (e.target.open) view.advanced.add(settingsTab); else view.advanced.delete(settingsTab); } },
        h('summary', {}, 'Advanced', h('span', { class: 'muted small' }, 'Most servers never need these.')),
        h('div', { class: 'setting-list' }, advanced))
      : null,
  ].filter(Boolean));
  updateStagedBar();
  if (focused) document.querySelector(`[data-key="${CSS.escape(focused)}"]`)?.focus({ preventScroll: true });
}

function openTab(tab) {
  settingsTab = tab;
  renderSettings();
}

function showProblem({ name, tab, message }) {
  if (SETTINGS[name].advanced) view.advanced.add(tab);
  // Text typed but not added lives only in the field, so do not redraw it away.
  if (tab !== settingsTab || SETTINGS[name].advanced) openTab(tab);
  updateStagedBar();
  const row = document.querySelector(`.setting-row[data-name="${name}"]`);
  row?.scrollIntoView({ block: 'center' });
  row?.querySelector('input:not([type="radio"]), button')?.focus({ preventScroll: true });
  throw new Error(message);
}

/** Server messages name command-line flags; use the labels shown here. */
const plainError = (message) => message.replace(/(?:--[a-z0-9-]+ \/ )?'?(?:--|ALMOND_)([a-z0-9_-]+)(?: <[^>]*>)?'?/gi, (whole, flag) => {
  const known = SETTINGS[flag.toLowerCase().replaceAll('-', '_')];
  return known ? `"${known.label}"` : whole;
});

async function settings() {
  const data = await latest('settings', api('/admin/api/settings'));
  if (!data) return;
  config = data;
  renderSettings();
  if (!data.writable) notice('Settings are read-only: this server runs without a managed config.json.');
}

$('settings-tabs').addEventListener('click', (e) => {
  const tab = e.target.closest('.tab');
  if (!tab || !config) return;
  const typed = [...document.querySelectorAll('.adder input')].find((input) => input.value.trim());
  if (typed && tab.dataset.group !== settingsTab) {
    run(() => showProblem(problems().find(({ name }) => name === typed.dataset.name)));
    return;
  }
  notice();
  openTab(tab.dataset.group);
});

$('staged-discard').addEventListener('click', () => {
  staged.clear();
  forgetView();
  notice();
  renderSettings();
});

/** Origin the admin UI has to be opened under once the staged values run. */
const nextOrigin = () => originOf(valueOf('public_url') || `${isOn('tls_enabled') ? 'https' : 'http'}://127.0.0.1:3000`);

/** Wait until a new server instance answers; every instance has its own challenge. */
async function waitForReload(before) {
  const deadline = Date.now() + 120_000;
  while (Date.now() < deadline) {
    await new Promise((resolve) => { setTimeout(resolve, 400); });
    try {
      if ((await challenge()) !== before) return;
    } catch {
      // Not listening yet.
    }
  }
  throw new Error('The server has not come back yet. Check its log.');
}

/** What the cleanup would delete from this server because of the staged values. */
async function deletions() {
  const found = [];
  const total = (name, value) => amount(SETTINGS[name].kind, value) || 0;
  const maxAge = total('upload_max_age', valueOf('upload_max_age'));
  const oldAge = total('upload_max_age', config.settings.upload_max_age.saved);
  if (maxAge && (!oldAge || maxAge < oldAge)) {
    found.push(`Every upload that is older than ${readable('upload_max_age', valueOf('upload_max_age'))} will be deleted, including those already here.`);
  }
  const limits = ['storage_max_size', 'storage_max_files'].filter((name) => staged.has(name) && total(name, valueOf(name)));
  if (found.length || limits.length) {
    const { blob_count: files, total_bytes: size } = await api('/admin/api/status');
    if (limits.some((name) => total(name, valueOf(name)) < (name === 'storage_max_size' ? size : files))) {
      found.push('More is stored than the new limit allows. Copies from other servers and then the oldest uploads will be deleted until it fits.');
    }
    if (found.length) found.push(`This server holds ${plural(files, 'file')} (${bytes(size)}).`);
  }
  return found;
}

$('staged-save').addEventListener('click', () => run(async () => {
  const saveButton = $('staged-save');
  const [problem] = problems();
  if (problem) {
    view.checked = true;
    showProblem(problem);
  }
  if (!staged.size) {
    forgetView();
    renderSettings();
    return;
  }
  const origin = nextOrigin();
  const moves = origin && origin !== location.origin;
  if (moves && (await ask({
    title: 'This changes the address of this console',
    body: `From then on you can only sign in at ${origin}/admin/. Open that address in another tab first and check that it reaches this server. If it does not, you lock yourself out.`,
    confirm: 'Save and move',
    danger: true,
  })) === null) return;

  if (staged.has('tls_enabled') && (await ask({
    title: 'Change how HTTPS works?',
    body: 'If another program such as Caddy, nginx or Cloudflare sits in front of Almond, it can no longer reach the server until you change it there too. You could lock yourself out.',
    confirm: 'Change HTTPS',
    danger: true,
  })) === null) return;

  const losses = await deletions();
  if (losses.length && (await ask({
    title: 'Delete files now?',
    body: `${losses.join(' ')} This happens right after saving and cannot be undone.`,
    confirm: 'Save and delete files',
    danger: true,
  })) === null) return;

  const changes = new Map(staged);
  const body = {
    base_revision: config.revision,
    set: Object.fromEntries([...changes].filter(([, v]) => v !== null)),
    reset: [...changes].filter(([, v]) => v === null).map(([name]) => name),
  };
  saveButton.disabled = $('staged-discard').disabled = true;
  try {
    const before = await challenge();
    let result;
    try {
      result = await api('/admin/api/settings', 'PATCH', body);
    } catch (e) {
      if (e.status !== 412) throw new Error(plainError(errorMessage(e)));
      await settings();
      throw new Error('Someone else changed the settings in the meantime. Your staged changes are kept; review them and save again.');
    }
    // Keep whatever was edited while the signer was asking.
    for (const [name, value] of changes) if (staged.get(name) === value) staged.delete(name);
    forgetView();
    updateStagedBar();
    if (result.reloading) {
      serverStatus('reloading');
      if (moves) {
        notice('Saved. Continue at ', 'ok');
        $('notice').append(h('a', { href: `${origin}/admin/` }, `${origin}/admin/`), '. If the server could not start there, it is back at this address with the previous settings.');
        return;
      }
      notice('Saved. The server is reloading…');
      try {
        await waitForReload(before);
      } catch (e) {
        serverStatus('');
        throw e;
      }
      serverStatus('online');
    }
    config = await api('/admin/api/settings');
    renderSettings();
    await refreshStatus();
    // A server that cannot start with the new values restores the old file.
    const lost = ([name, value]) => {
      const managed = config.settings[name].managed;
      return SETTINGS[name].kind === 'secret' ? (managed != null) !== (value !== null) : text(managed) !== text(value);
    };
    if (result.reloading && config.revision !== result.revision && [...changes].some(lost)) {
      for (const [name, value] of changes) if (!staged.has(name)) staged.set(name, value);
      renderSettings();
      notice('The server could not start with these settings and went back to the previous ones. The reason is in its log. Your changes are staged again.', 'error');
    } else if (result.restart_required) notice('Saved. Restart the server to apply the changes.');
    else notice('Saved. The new settings are active.', 'ok');
  } finally {
    saveButton.disabled = $('staged-discard').disabled = false;
  }
}));

window.addEventListener('beforeunload', (e) => {
  if (staged.size) e.preventDefault();
});

// ---------------------------------------------------------------- boot

run(async () => {
  const existing = storedSession();
  if (!existing) return showGate();
  keepSession(existing);
  await openWorkspace();
});
