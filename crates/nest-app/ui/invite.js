// Add a device window (S-M7). Plain JS, no npm. Every string from Rust or
// Rayfish goes in with textContent; the QR SVG (made by nest-ui from the
// code, no peer text) is parsed as SVG and imported, never via innerHTML.
// The invite code exists only in this page and in Rust's window state; it is
// never sent back (QR and Copy take no argument). Closing the window forgets it.
'use strict';

(function () {
  const invoke = window.__TAURI__.core.invoke;
  const $ = (id) => document.getElementById(id);

  let networks = [];
  // The invite whose code is shown: { network, id }. The code is only in #code.
  let shown = null;
  let busy = false;

  function setBusy(on) {
    busy = on;
    for (const el of document.querySelectorAll('button, select, input')) {
      el.disabled = on;
    }
  }

  function showError(err) {
    const box = $('error');
    box.textContent = String(err || 'Something went wrong.');
    box.hidden = false;
  }

  function clearMessages() {
    $('error').hidden = true;
    $('error').textContent = '';
    $('status').textContent = '';
  }

  // Run one call at a time: every control is disabled while it runs, so a
  // double click sends one call.
  async function run(fn) {
    if (busy) return;
    clearMessages();
    setBusy(true);
    try {
      await fn();
    } catch (err) {
      showError(err);
    } finally {
      setBusy(false);
    }
  }

  function selected() {
    const name = $('network').value;
    return networks.find((n) => n.name === name) || null;
  }

  function clearCode() {
    shown = null;
    $('code').textContent = '';
    $('code-meta').textContent = '';
    $('qr').replaceChildren();
    $('qr').hidden = true;
    $('show-qr').textContent = 'Show QR code';
    $('code-box').hidden = true;
  }

  function renderNetwork() {
    const net = selected();
    const coordinator = !!(net && net.coordinator);
    $('create-box').hidden = !coordinator;
    $('not-coordinator').hidden = !net || coordinator;
    $('list-box').hidden = !coordinator;
    if (net && !coordinator) {
      $('not-coordinator-text').textContent =
        'This Mac is not a coordinator of “' + net.name + '”, so it cannot create invites. ' +
        'Ask a coordinator of this network for an invite.';
      const ids = $('coordinator-ids');
      if (net.coordinators.length > 0) {
        ids.textContent = 'Coordinators (device ids): ' + net.coordinators.join(', ');
        ids.hidden = false;
      } else {
        ids.textContent = '';
        ids.hidden = true;
      }
    }
  }

  function renderList(rows) {
    const list = $('list');
    list.replaceChildren();
    $('list-empty').hidden = rows.length > 0;
    list.hidden = rows.length === 0;
    for (const row of rows) {
      const li = document.createElement('li');
      const info = document.createElement('div');
      info.className = 'info';

      const top = document.createElement('div');
      const id = document.createElement('span');
      id.className = 'id';
      id.textContent = row.id;
      top.append(id, ' · ' + row.status);
      if (row.current) {
        const tag = document.createElement('span');
        tag.className = 'tag';
        tag.textContent = 'shown above';
        top.append(tag);
      }
      info.append(top);

      const parts = [];
      if (row.hostname) parts.push('for “' + row.hostname + '”');
      if (row.detail) parts.push(row.detail);
      if (parts.length > 0) {
        const detail = document.createElement('div');
        detail.className = 'detail';
        detail.textContent = parts.join(' · ');
        info.append(detail);
      }
      li.append(info);

      if (row.revocable) {
        const btn = document.createElement('button');
        btn.type = 'button';
        btn.className = 'danger';
        btn.textContent = 'Revoke';
        btn.disabled = busy;
        btn.addEventListener('click', () => run(() => revoke($('network').value, row.id)));
        li.append(btn);
      }
      list.append(li);
    }
  }

  async function refreshList() {
    const net = selected();
    if (!net || !net.coordinator) {
      renderList([]);
      return;
    }
    renderList(await invoke('invite_list', { network: net.name }));
  }

  async function create() {
    const net = selected();
    if (!net) return;
    const host = $('hostname').value.trim();
    const res = await invoke('invite_create', {
      network: net.name,
      hostname: host === '' ? null : host,
    });
    clearCode();
    shown = { network: res.network, id: res.id };
    $('code').textContent = res.code;
    let meta = 'Network “' + res.network + '” · single use · expires in ' + res.expires;
    if (res.hostname) meta += ' · joins as “' + res.hostname + '”';
    $('code-meta').textContent = meta;
    $('code-box').hidden = false;
    $('hostname').value = '';
    await refreshList();
  }

  async function toggleQr() {
    const box = $('qr');
    if (!box.hidden) {
      box.replaceChildren();
      box.hidden = true;
      $('show-qr').textContent = 'Show QR code';
      return;
    }
    const text = await invoke('invite_qr');
    const doc = new DOMParser().parseFromString(text, 'image/svg+xml');
    const root = doc.documentElement;
    if (root.nodeName !== 'svg' || doc.getElementsByTagName('parsererror').length > 0) {
      throw new Error('The QR code could not be shown.');
    }
    root.setAttribute('role', 'img');
    root.setAttribute('aria-label', 'QR code of the invite');
    box.replaceChildren(document.importNode(root, true));
    box.hidden = false;
    $('show-qr').textContent = 'Hide QR code';
  }

  async function copy() {
    await invoke('invite_copy');
    $('status').textContent = 'Copied. Clipboard history apps are asked to skip it, and Nestwork does not share it.';
  }

  async function revoke(network, id) {
    const res = await invoke('invite_revoke', { network: network, id: id });
    if (shown && shown.id === res.id && shown.network === network) clearCode();
    try {
      await refreshList();
    } finally {
      $('status').textContent = res.message;
    }
  }

  async function load() {
    networks = await invoke('invite_networks');
    $('loading').hidden = true;
    if (networks.length === 0) {
      $('no-networks').hidden = false;
      return;
    }
    const select = $('network');
    select.replaceChildren();
    for (const net of networks) {
      const opt = document.createElement('option');
      opt.value = net.name;
      opt.textContent = net.coordinator ? net.name : net.name + ' — not a coordinator';
      select.append(opt);
    }
    $('form').hidden = false;
    renderNetwork();
    await refreshList();
  }

  $('network').addEventListener('change', () => {
    renderNetwork();
    run(refreshList);
  });
  $('create').addEventListener('click', () => run(create));
  $('show-qr').addEventListener('click', () => run(toggleQr));
  $('copy').addEventListener('click', () => run(copy));
  $('revoke-current').addEventListener('click', () => {
    if (shown) {
      const { network, id } = shown;
      run(() => revoke(network, id));
    }
  });
  $('hostname').addEventListener('keydown', (e) => {
    if (e.key === 'Enter') run(create);
  });

  run(async () => {
    try {
      await load();
    } catch (err) {
      $('loading').hidden = true;
      throw err;
    }
  });
})();
