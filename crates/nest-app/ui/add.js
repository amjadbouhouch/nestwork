// Main window: the Add a device page (M-R4). Plain JS, no dependencies.
// main.js tells it which flow the view asks for (NestAdd.view) and when the
// page is shown or left (NestAdd.shown, after Rust heard 'main_page').
//
// - On a network: the invite flow (S-M7's invite window until M-R4). The
//   invite code exists only here and in Rust's state for this page; it is
//   never sent back (QR and Copy take no argument). Leaving the page, a
//   reload, the view switching away from the invite part, or closing the
//   window forgets it in both places; a reply that arrives after that is
//   dropped.
// - On no network: the setup flow's join step (nest_ui::setup::flow; the
//   Join window until M-R4). Rust decides every screen; this page shows the
//   View it gets back. The invite code field is cleared as the code is sent.
//
// Every string from Rust or Rayfish goes in with textContent; the QR SVG
// (made by nest-ui from the code, no peer text) is parsed as SVG and
// imported, never set as HTML.
'use strict';

window.NestAdd = (function () {
  const invoke = window.__TAURI__.core.invoke;
  const $ = (id) => document.getElementById(id);

  let mode = null; // what the view asks for: 'invite' | 'join' | 'wait'
  let shown = false; // the page is shown (and Rust knows)
  let active = null; // the flow on screen: 'invite' | 'join' | null
  let visit = 0; // bumps on every show and leave; late replies are dropped

  function errorText(e) {
    return typeof e === 'string' ? e : 'Something went wrong.';
  }

  // -- invite ---------------------------------------------------------------

  let networks = [];
  let shownInvite = null; // { network, id } of the code in #inv-code
  let invBusy = false;

  function invControls() {
    return document.querySelectorAll('#inv button, #inv select, #inv input');
  }

  function setInvBusy(on) {
    invBusy = on;
    for (const el of invControls()) el.disabled = on;
  }

  function invMessages(error, status) {
    const box = $('inv-error');
    box.textContent = error || '';
    box.hidden = !error;
    $('inv-status').textContent = status || '';
  }

  // One call at a time: every control is off while it runs, so a double
  // click sends one call. `fn` gets this visit's number to check replies.
  async function invRun(fn) {
    if (invBusy) return;
    const mine = visit;
    invMessages(null, null);
    setInvBusy(true);
    try {
      await fn(mine);
    } catch (err) {
      if (mine === visit) invMessages(errorText(err), null);
    } finally {
      if (mine === visit) setInvBusy(false);
    }
  }

  function selected() {
    const name = $('inv-network').value;
    return networks.find((n) => n.name === name && n.coordinator) || null;
  }

  function clearCode() {
    shownInvite = null;
    $('inv-code').textContent = '';
    $('inv-code-meta').textContent = '';
    $('inv-qr').replaceChildren();
    $('inv-qr').hidden = true;
    $('inv-show-qr').textContent = 'Show QR code';
    $('inv-code-box').hidden = true;
  }

  function invReset() {
    clearCode();
    networks = [];
    invBusy = false;
    $('inv-network').replaceChildren();
    $('inv-hostname').value = '';
    $('inv-notes').replaceChildren();
    $('inv-list').replaceChildren();
    $('inv-loading').hidden = false;
    $('inv-form').hidden = true;
    $('inv-list-box').hidden = true;
    invMessages(null, null);
    for (const el of invControls()) el.disabled = false;
  }

  // Rust lists only invites whose code still works (M-R7); none: no
  // section at all.
  function renderList(rows) {
    const list = $('inv-list');
    list.replaceChildren();
    $('inv-list-box').hidden = !selected() || rows.length === 0;
    for (const row of rows) {
      const li = document.createElement('li');
      const info = document.createElement('div');
      info.className = 'info';

      const top = document.createElement('div');
      const id = document.createElement('span');
      id.className = 'id';
      id.textContent = row.id;
      top.append(id);
      if (row.status) top.append(' · ' + row.status);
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
        detail.className = 'sub';
        detail.textContent = parts.join(' · ');
        info.append(detail);
      }
      li.append(info);

      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'btn danger';
      btn.textContent = 'Revoke';
      btn.disabled = invBusy;
      const network = $('inv-network').value;
      btn.addEventListener('click', () => invRun((mine) => revoke(mine, network, row.id)));
      li.append(btn);
      list.append(li);
    }
  }

  async function refreshList(mine) {
    const net = selected();
    if (!net) {
      renderList([]);
      return;
    }
    const rows = await invoke('invite_list', { network: net.name });
    if (mine === visit) renderList(rows);
  }

  async function create(mine) {
    const net = selected();
    if (!net) return;
    const host = $('inv-hostname').value.trim();
    const res = await invoke('invite_create', {
      network: net.name,
      hostname: host === '' ? null : host,
    });
    if (mine !== visit) return; // the page or part was left: Rust dropped it too
    clearCode();
    shownInvite = { network: res.network, id: res.id };
    $('inv-code').textContent = res.code;
    let meta = 'Expires in ' + res.expires;
    if (res.hostname) meta += ' · joins as “' + res.hostname + '”';
    $('inv-code-meta').textContent = meta;
    $('inv-code-box').hidden = false;
    $('inv-hostname').value = '';
    await refreshList(mine);
  }

  async function toggleQr(mine) {
    const box = $('inv-qr');
    if (!box.hidden) {
      box.replaceChildren();
      box.hidden = true;
      $('inv-show-qr').textContent = 'Show QR code';
      return;
    }
    const text = await invoke('invite_qr');
    if (mine !== visit) return;
    const doc = new DOMParser().parseFromString(text, 'image/svg+xml');
    const root = doc.documentElement;
    if (root.nodeName !== 'svg' || doc.getElementsByTagName('parsererror').length > 0) {
      throw new Error('The QR code could not be shown.');
    }
    root.setAttribute('role', 'img');
    root.setAttribute('aria-label', 'QR code of the invite');
    box.replaceChildren(document.importNode(root, true));
    box.hidden = false;
    $('inv-show-qr').textContent = 'Hide QR code';
  }

  async function copy(mine) {
    await invoke('invite_copy');
    if (mine === visit) {
      invMessages(null, 'Copied.');
    }
  }

  async function revoke(mine, network, id) {
    const res = await invoke('invite_revoke', { network: network, id: id });
    if (mine !== visit) return;
    if (shownInvite && shownInvite.id === res.id && shownInvite.network === network) clearCode();
    try {
      await refreshList(mine);
    } finally {
      if (mine === visit) invMessages(null, res.message);
    }
  }

  async function invLoad(mine) {
    const all = await invoke('invite_networks');
    if (mine !== visit) return;
    networks = all;
    $('inv-loading').hidden = true;
    const select = $('inv-network');
    select.replaceChildren();
    const notes = $('inv-notes');
    notes.replaceChildren();
    for (const net of networks) {
      if (net.coordinator) {
        const opt = document.createElement('option');
        opt.value = net.name;
        opt.textContent = net.name;
        select.append(opt);
      } else if (net.note) {
        const p = document.createElement('p');
        p.className = 'notice';
        p.textContent = net.note;
        notes.append(p);
      }
    }
    $('inv-form').hidden = !selected();
    await refreshList(mine);
  }

  $('inv-network').addEventListener('change', () => {
    clearCode();
    invRun(refreshList);
  });
  $('inv-create').addEventListener('click', () => invRun(create));
  $('inv-show-qr').addEventListener('click', () => invRun(toggleQr));
  $('inv-copy').addEventListener('click', () => invRun(copy));
  $('inv-revoke').addEventListener('click', () => {
    if (shownInvite) {
      const { network, id } = shownInvite;
      invRun((mine) => revoke(mine, network, id));
    }
  });
  $('inv-hostname').addEventListener('keydown', (e) => {
    if (e.key === 'Enter') invRun(create);
  });

  // -- join (setup flow) ----------------------------------------------------

  const SECTIONS = ['checking', 'rayfish', 'app', 'blocked', 'network', 'engine', 'done'];
  const STEP_SECTION = {
    checking: 'checking',
    rayfish: 'rayfish',
    rayfish_app: 'app',
    blocked: 'blocked',
    network: 'network',
    engine: 'engine',
    done: 'done',
  };

  let running = false; // a flow call from this page is in flight
  let flow = null; // the last View
  let tab = null; // the network tab the user picked ('join' | 'create')
  let poll = null;

  function text(id, value) {
    $(id).textContent = value || '';
  }

  function joinControls() {
    return document.querySelectorAll('#join button, #join input, #join textarea');
  }

  function setJoinDisabled(off) {
    for (const el of joinControls()) el.disabled = off;
  }

  function showBusy(label) {
    $('join-busy').hidden = !label;
    text('join-busy-text', label);
  }

  function showMessage(line) {
    $('join-message').hidden = !line;
    text('join-message', line ? line.text : '');
    $('join-message').classList.toggle('error', Boolean(line && line.error));
  }

  function selectTab(which) {
    tab = which;
    const join = which === 'join';
    $('join-tab-join').setAttribute('aria-selected', String(join));
    $('join-tab-create').setAttribute('aria-selected', String(!join));
    $('join-join-form').hidden = !join;
    $('join-create-form').hidden = join;
  }

  // The flow has started a network step or finished one: keep it on screen
  // even when the view already says this computer is on a network, until
  // "Continue".
  function holding() {
    if (running || (flow && flow.busy)) return true;
    const step = flow && flow.screen.step;
    return step === 'engine' || step === 'done';
  }

  function renderFlow(view) {
    flow = view;
    $('join-warning').hidden = !view.warning;
    text('join-warning', view.warning);

    const s = view.screen;
    const section = STEP_SECTION[s.step] || 'checking';
    for (const id of SECTIONS) {
      $('join-' + id).hidden = id !== section;
    }
    switch (s.step) {
      case 'rayfish':
        text('join-rayfish-title', s.title);
        text('join-rayfish-text', s.text);
        $('join-rayfish-go').hidden = !s.button;
        text('join-rayfish-go', s.button);
        break;
      case 'rayfish_app':
        text('join-app-text', s.text);
        break;
      case 'blocked':
        text('join-blocked-text', s.text);
        break;
      case 'network':
        selectTab(tab || s.pick);
        if (!$('join-name').value) {
          $('join-name').value = s.default_name;
        }
        break;
      case 'engine':
        $('join-engine-retry').hidden = !s.failed;
        text('join-engine-text', s.failed
          ? 'The Nestwork engine did not start.'
          : 'Starting the Nestwork engine…');
        break;
      case 'done':
        text('join-done-text', s.text);
        break;
      default:
        break;
    }

    showBusy(view.busy);
    showMessage(view.message);
    setJoinDisabled(running || Boolean(view.busy));

    // A step still runs (started before a reload, or the reply was lost):
    // look again shortly, without changing anything.
    clearTimeout(poll);
    if (view.busy && !running) {
      poll = setTimeout(() => call('setup_view'), 1000);
    }
  }

  async function call(cmd, args, busyLabel) {
    if (running || active !== 'join') return;
    const mine = visit;
    running = true;
    clearTimeout(poll);
    setJoinDisabled(true);
    if (busyLabel) {
      showBusy(busyLabel);
      showMessage(null);
    }
    let view = null;
    let failure = null;
    try {
      view = await invoke(cmd, args || {});
    } catch (e) {
      // Rust replies with one cleaned line; anything else gets a fixed text.
      failure = errorText(e);
    }
    if (mine !== visit) return; // the page or part was left meanwhile
    running = false;
    if (view) {
      renderFlow(view);
    } else {
      showBusy(null);
      showMessage({ error: true, text: failure });
      setJoinDisabled(Boolean(flow && flow.busy));
    }
    sync();
  }

  function joinReset() {
    clearTimeout(poll);
    poll = null;
    running = false;
    flow = null;
    tab = null;
    $('join-code').value = '';
    $('join-name').value = '';
    $('join-warning').hidden = true;
    for (const id of SECTIONS) {
      $('join-' + id).hidden = id !== 'checking';
    }
    showBusy(null);
    showMessage(null);
    setJoinDisabled(false);
  }

  for (const b of document.querySelectorAll('#join .join-check')) {
    b.addEventListener('click', () => call('setup_check', {}, 'Checking Rayfish…'));
  }
  $('join-rayfish-go').addEventListener('click', () =>
    call('setup_rayfish', {}, 'Waiting for the administrator password…'));
  $('join-open-app').addEventListener('click', () =>
    call('setup_open_rayfish', {}, 'Opening Rayfish…'));
  $('join-engine-retry').addEventListener('click', () =>
    call('setup_engine', {}, 'Starting the Nestwork engine…'));
  $('join-tab-join').addEventListener('click', () => selectTab('join'));
  $('join-tab-create').addEventListener('click', () => selectTab('create'));
  $('join-continue').addEventListener('click', () => {
    flow = null;
    active = null;
    sync();
  });

  $('join-create-form').addEventListener('submit', (ev) => {
    ev.preventDefault();
    call('setup_create', { name: $('join-name').value.trim() }, 'Creating the network…');
  });

  $('join-join-form').addEventListener('submit', (ev) => {
    ev.preventDefault();
    if (running) return;
    const field = $('join-code');
    const code = field.value;
    // Cleared as it is sent: the code does not stay on screen, whatever
    // the answer.
    field.value = '';
    call('setup_join', { code }, 'Joining… (this can take up to 30 seconds)');
  });

  // -- (i) help -------------------------------------------------------------

  function setHelp(open) {
    $('add-help').hidden = !open;
    $('add-help-btn').setAttribute('aria-expanded', String(open));
  }

  $('add-help-btn').addEventListener('click', () => setHelp($('add-help').hidden));
  // Esc closes the help wherever focus is: WKWebView does not focus a button
  // on a mouse click, so a listener on the button alone would miss it.
  document.addEventListener('keydown', (e) => {
    if (e.key !== 'Escape' || $('add-help').hidden) return;
    const inside = $('add-help').contains(document.activeElement);
    setHelp(false);
    if (inside) $('add-help-btn').focus();
  });

  // -- which flow -----------------------------------------------------------

  // Put the flow the view asks for on screen (a held join flow stays).
  function sync() {
    if (!shown) return;
    if (active === 'join' && holding()) return;
    const want = mode === 'invite' || mode === 'join' ? mode : null;
    if (want === active) return;
    // A reply for the part that goes is dropped (Rust drops the invite code
    // when its view stops asking for the invite part).
    visit++;
    active = want;
    $('inv').hidden = active !== 'invite';
    $('join').hidden = active !== 'join';
    if (active === 'invite') {
      joinReset();
      invReset();
      invRun(invLoad);
    } else if (active === 'join') {
      invReset();
      joinReset();
      call('setup_check', {}, 'Checking Rayfish…');
    } else {
      invReset();
      joinReset();
    }
  }

  return {
    // The view's Add page: its text and which flow it asks for.
    view: function (add) {
      $('add-text').textContent = add.text;
      // The (i) help (M-R7): shown only when the view has one.
      $('add-help').textContent = add.help || '';
      $('add-help-btn').hidden = !add.help;
      if (!add.help) setHelp(false);
      mode = add.mode;
      sync();
    },
    // The page was shown (Rust started a fresh invite session and flow) or
    // left (Rust dropped them): start from scratch or forget everything.
    shown: function (on) {
      if (on === shown) return;
      shown = on;
      visit++;
      active = null;
      invReset();
      joinReset();
      $('inv').hidden = true;
      $('join').hidden = true;
      sync();
    },
  };
})();
