import { api, latest, needSigner } from '../lib/api.js';
import { $, ask, code, empty, errorMessage, h, kv, metric, notice, run } from '../lib/dom.js';
import { count, text } from '../lib/format.js';

export async function wallet() {
  let data = null;
  let problem = '';
  try {
    data = await latest('wallet', api('/admin/wallet'));
    if (!data) return;
  } catch (e) {
    problem = e.status === 503 || e.status === 404
      ? 'No wallet is active. Choose what costs money under Settings, Payments to start one.'
      : errorMessage(e);
  }
  $('wallet-controls').hidden = !data;
  $('wallet-data').replaceChildren(data
    ? h('div', {},
      h('div', { class: 'telemetry-grid' },
        metric('Spendable', `${count(data.balance)} sat`, 'available to withdraw'),
        metric('Pending', `${count(data.pending)} sat`, 'not settled yet'),
        metric('Reserved', `${count(data.reserved)} sat`, 'held for open withdrawals')),
      kv([['Mint', data.mint || 'none']]))
    : empty(problem));
}

function showWithdrawal({ token, ...details }) {
  $('withdrawal-data').hidden = false;
  $('withdrawal-data').replaceChildren(
    h('h2', {}, 'Withdrawal'),
    kv(Object.entries(details).map(([name, value]) => [name.replaceAll('_', ' '), text(value) || 'none'])),
    token ? h('details', {}, h('summary', {}, 'Reveal ecash token (whoever has it can spend it)'), code(token)) : '');
}

export function initWallet() {
  $('withdraw-form').addEventListener('submit', (e) => {
    e.preventDefault();
    run(async () => {
      const amount = Number($('amount').value);
      const id = $('request-id').value.trim();
      if (!Number.isSafeInteger(amount) || amount < 1 || !id) throw new Error('Enter a whole amount and a request ID.');
      if ((await ask({ title: `Withdraw ${count(amount)} sat?`, body: 'You receive an ecash token. Whoever has it can spend it, so keep it private.', confirm: 'Withdraw' })) === null) return;
      await needSigner();
      $('lookup-id').value = id;
      try {
        showWithdrawal(await api('/admin/withdraw', 'POST', { amount, request_id: id }));
      } catch (error) {
        throw new Error(`The outcome is uncertain. Look up request ${id}, and retry only with the same ID and amount. ${errorMessage(error)}`);
      }
      $('request-id').value = crypto.randomUUID();
      await wallet();
    });
  });

  $('lookup-form').addEventListener('submit', (e) => {
    e.preventDefault();
    run(async () => showWithdrawal(await api(`/admin/withdraw/${encodeURIComponent($('lookup-id').value.trim())}`)));
  });

  $('reclaim').addEventListener('click', () => run(async () => {
    const id = $('lookup-id').value.trim();
    if (!id) throw new Error('Enter a withdrawal request ID.');
    if ((await ask({ title: 'Reclaim this withdrawal?', body: `${id}\n\nThe unspent token goes back into the wallet and stops working.`, confirm: 'Reclaim' })) === null) return;
    const { amount } = await api(`/admin/withdraw/${encodeURIComponent(id)}/reclaim`, 'POST');
    $('withdrawal-data').hidden = true;
    await wallet();
    notice(`Reclaimed ${count(amount)} sat.`, 'ok');
  }));
}
