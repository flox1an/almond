import { api, latest } from '../lib/api.js';
import { $, ask, empty, h, notice, run } from '../lib/dom.js';
import { dateTime, lines, npub, plural, shortHash, shortKey } from '../lib/format.js';
import { actionButton } from '../components/moderation.js';

let collaboratorRevision = null;

export async function access() {
  const data = await latest('access', Promise.all([api('/admin/api/collaborators'), api('/admin/api/blocks')]));
  if (!data) return;
  const [people, blocked] = data;
  collaboratorRevision = people.revision;
  $('roots-list').replaceChildren(...people.roots.map((key) => h('div', { class: 'code-block' }, npub(key))));
  $('collaborator-keys').value = people.collaborators.join('\n');
  for (const control of $('collaborators').elements) control.disabled = !people.writable;
  $('blocks-data').replaceChildren(...blocked.map((block) => h('div', { class: 'item-card' },
    h('div', { class: 'item-card-head' },
      h('span', { class: 'mono', title: block._file }, shortHash(block._file)),
      actionButton('unblock', block._file, access)),
    block.reason ? h('p', {}, block.reason) : null,
    h('span', { class: 'muted small' }, `${block.time ? dateTime(block.time) : ''}${block.actor ? ` by ${shortKey(block.actor)}` : ''}`))));
  if (!blocked.length) $('blocks-data').replaceChildren(empty('No blocked hashes.'));
}

export function initAccess() {
  $('collaborators').addEventListener('submit', (e) => {
    e.preventDefault();
    run(async () => {
      const collaborators = lines($('collaborator-keys').value);
      if ((await ask({
        title: 'Replace the collaborator list?',
        body: `${plural(collaborators.length, 'key')} will have full access to this console. Root administrators stay as they are.`,
        confirm: 'Save collaborators',
      })) === null) return;
      try {
        await api('/admin/api/collaborators', 'PATCH', { base_revision: collaboratorRevision, collaborators });
      } catch (error) {
        if (error.status !== 412) throw error;
        await access();
        throw new Error('The configuration changed in the meantime. The current list is shown; edit it again.');
      }
      await access();
      notice('Collaborators saved.', 'ok');
    });
  });
}
