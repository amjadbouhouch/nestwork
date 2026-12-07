// Approvals window (S-M8). Plain JS, no dependencies. Every peer- or
// daemon-supplied text goes in with textContent (never as HTML). Rust
// cleans and checks everything; this page only shows it and sends ids back.
//
// Two steps per action: a row's Approve / Deny opens a confirmation in that
// row; only its confirm button calls Rust. While a call runs every button is
// disabled and further clicks are ignored, so a double click makes one call.
'use strict';

(function () {
  const invoke = window.__TAURI__.core.invoke;
  let busy = false;

  function byId(id) {
    return document.getElementById(id);
  }

  function el(tag, cls, text) {
    const e = document.createElement(tag);
    if (cls) e.className = cls;
    if (text !== undefined && text !== null) e.textContent = String(text);
    return e;
  }

  function button(label, cls, onClick) {
    const b = el('button', cls, label);
    b.type = 'button';
    b.disabled = busy;
    b.addEventListener('click', function () {
      if (!busy) onClick();
    });
    return b;
  }

  function setBusy(on) {
    busy = on;
    document.querySelectorAll('button').forEach(function (b) {
      b.disabled = on;
    });
  }

  function showStatus(kind, text) {
    const s = byId('status');
    s.className = 'status ' + kind;
    s.textContent = text;
    s.hidden = false;
  }

  function clearStatus() {
    const s = byId('status');
    s.hidden = true;
    s.textContent = '';
  }

  function note(cls, text) {
    return el('p', cls, text);
  }

  // One row: who it claims to be, its ids, Approve / Deny, and (after a
  // click) the confirmation with the exact question Rust wrote.
  function row(r, ids, meta, decide) {
    const li = el('li', 'row');
    const main = el('div', 'row-main');
    const who = el('div', 'who');
    who.append(el('span', 'claims', r.claims));
    const idLine = el('span', 'ids');
    ids.forEach(function (part, i) {
      if (i > 0) idLine.append(document.createTextNode(' · '));
      if (part.code) idLine.append(el('code', 'id', part.code));
      else idLine.append(document.createTextNode(part.text));
    });
    who.append(idLine);
    meta.filter(Boolean).forEach(function (m) {
      who.append(el('span', 'meta', m));
    });
    const actions = el('div', 'actions');
    const confirmBox = el('div', 'confirm');
    confirmBox.hidden = true;

    function ask(approve) {
      closeOtherConfirms(confirmBox);
      confirmBox.replaceChildren();
      confirmBox.append(el('p', null, approve ? r.confirm_approve : r.confirm_deny));
      const yes = button(approve ? 'Approve' : 'Deny', approve ? 'primary' : 'primary danger', function () {
        run(function () {
          return decide(approve);
        });
      });
      const no = button('Cancel', null, function () {
        confirmBox.hidden = true;
      });
      const bar = el('div', 'actions');
      bar.append(no, yes);
      confirmBox.append(bar);
      confirmBox.hidden = false;
      yes.focus();
    }

    actions.append(
      button('Approve…', null, function () { ask(true); }),
      button('Deny…', 'danger', function () { ask(false); })
    );
    main.append(who, actions);
    li.append(main, confirmBox);
    return li;
  }

  function closeOtherConfirms(keep) {
    document.querySelectorAll('.confirm').forEach(function (c) {
      if (c !== keep) c.hidden = true;
    });
  }

  function renderRay(list) {
    const box = byId('ray-list');
    box.replaceChildren();
    if (list.message) box.append(note('note', list.message));
    list.networks.forEach(function (n) {
      box.append(el('h3', null, n.title));
      if (n.error) box.append(note('error', n.error));
      if (n.empty) box.append(note('note', n.empty));
      const ul = el('ul', 'rows');
      n.rows.forEach(function (r) {
        ul.append(row(r, [{ text: 'Rayfish id' }, { code: r.id }], [r.seen], function (approve) {
          return invoke('approvals_decide_request', { network: n.network, id: r.id, approve: approve });
        }));
      });
      box.append(ul);
      if (n.more) box.append(note('note', n.more));
    });
    if (list.more) box.append(note('note', list.more));
  }

  function renderEngine(list) {
    const box = byId('engine-list');
    box.replaceChildren();
    if (list.message) box.append(note('note', list.message));
    const ul = el('ul', 'rows');
    list.rows.forEach(function (r) {
      ul.append(row(r, [{ code: r.fingerprint }], [r.endpoint, r.seen], function (approve) {
        return invoke('approvals_decide_engine', { fingerprint: r.fingerprint, approve: approve });
      }));
    });
    box.append(ul);
    if (list.more) box.append(note('note', list.more));
  }

  async function load() {
    setBusy(true);
    try {
      const page = await invoke('approvals_load');
      renderRay(page.rayfish);
      renderEngine(page.engine);
    } catch (e) {
      showStatus('failed', String(e));
    } finally {
      setBusy(false);
    }
  }

  // Run one action, show its outcome, then reload both lists (the request
  // may be gone, here or elsewhere).
  async function run(call) {
    if (busy) return;
    setBusy(true);
    let outcome;
    try {
      outcome = await call();
    } catch (e) {
      outcome = { kind: 'failed', message: String(e) };
    }
    showStatus(outcome.kind, outcome.message);
    setBusy(false);
    if (outcome.kind !== 'busy') await load();
  }

  byId('refresh').addEventListener('click', function () {
    if (busy) return;
    clearStatus();
    load();
  });

  document.addEventListener('keydown', function (ev) {
    if (ev.key === 'Escape') closeOtherConfirms(null);
  });

  load();
})();
