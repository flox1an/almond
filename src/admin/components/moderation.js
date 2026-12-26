import { ApiError, api, needSigner } from '../lib/api.js';
import { ask, button, errorMessage, notice } from '../lib/dom.js';
import { shortHash } from '../lib/format.js';

export const ACTIONS = {
  quarantine: ['Quarantine', 'Moves the blob out of public reach. It can be restored later.', true],
  restore: ['Restore', 'Puts a quarantined blob back online.', false],
  delete: ['Delete', 'Removes the blob from storage. This cannot be undone, and paid retention is not refunded.', true],
  block: ['Block hash', 'Refuses this hash on upload, mirror and restore. A stored copy is not removed; delete or quarantine it as well.', true],
  unblock: ['Unblock hash', 'Allows this hash to be stored again.', false],
  dismiss: ['Dismiss reports', 'Closes the open reports and leaves the blob as it is.', false],
};

let refreshStatusFn = async () => {};
export const setModerationStatusRefresher = (fn) => { refreshStatusFn = fn; };

/** Ask for a reason, run one moderation action, then refresh with `done`. */
export async function moderate(action, hash, done, reportIds = []) {
  const [label, body, danger] = ACTIONS[action];
  const reason = await ask({
    title: `${label}?`,
    body: `${hash}\n\n${body}`,
    label: 'Reason (kept in the activity log)',
    confirm: label,
    danger,
  });
  if (reason === null) return;
  if (!reason) throw new Error('A reason is required.');
  await needSigner();
  let result;
  try {
    ({ results: [result] } = await api('/admin/api/actions', 'POST', { action, hashes: [hash], reason, report_ids: reportIds }));
  } catch (e) {
    if (e instanceof ApiError && e.status < 500) throw e;
    throw new Error(`The outcome is uncertain. Check the activity log before retrying. ${errorMessage(e)}`);
  }
  await done();
  await refreshStatusFn();
  if (result.ok) notice(`${result.message}: ${shortHash(hash)}`, 'ok');
  else notice(`${label} ${result.status === 'uncertain' ? 'has an uncertain outcome' : 'failed'}: ${result.message}`, 'error');
}

export const actionButton = (action, hash, done, reportIds, kind = ACTIONS[action][2] ? 'danger' : 'secondary') =>
  button(ACTIONS[action][0], () => moderate(action, hash, done, reportIds), kind);
