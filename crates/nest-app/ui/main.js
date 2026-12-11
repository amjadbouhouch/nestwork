// Main window (M-R2). Plain JS, no dependencies. Every text comes from Rust
// (nest_ui::view::main_window) and goes in with textContent, never as HTML;
// this page only lays it out, filters it by the search box and sends ids
// back (a device key, a copy kind and an index; for files, a drop number and
// a device key, or an offer id). File paths never pass through this page:
// files dropped on the window reach Rust through Tauri's native drag-and-drop
// event; the page gets their names only.
//
// The view arrives through a channel handed to 'main_subscribe': Rust sends
// it whenever the menu's reading changes. The page has no timer of its own.
//
// The sidebar's switch is the menu's Connected switch: the page sends only
// on/off ('main_connect'); Rust runs the menu's own toggle and the result
// comes back with the view. The Add a device page lives in add.js; this
// file tells Rust which page shows ('main_page') before add.js starts it.
//
// Files (F-2): Rust stages every drop, then says where it landed ('dropped',
// in CSS pixels). On the Devices page a drop on a device row goes to that
// device, elsewhere to the device shown; This Mac / This PC, the Files and
// Add pages keep it, with a "Send to" choice. The "Require approval" switch
// sends on/off only; Cancel a transfer id; "Show in folder" a number.
//
// Rename (R-1): only This Mac / This PC has Rename (Rust sets `rename` on
// that row only). The name turns into a field with the name selected; Enter
// or Save saves, Esc or Cancel leaves it. The page sends the typed text
// only ('main_rename_preview' for the line under the field, 'main_rename'
// to save); Rust folds it and renames this computer on every network.
//
// Coordinators (C-1): a key holder shows "Coordinator" in the list and on its
// page. On a network this computer coordinates, another device's page has
// Make coordinator (one per network, from Rust). A click opens a dialog
// (the focus on Cancel: Enter or Esc closes it; the confirm button takes a
// click or Tab, then Enter); only then the page sends the
// device key and the network name the view shows ('main_make_coordinator').
// A grant waiting for its device shows with Cancel ('main_cancel_coordinator').
'use strict';

(function () {
  const core = window.__TAURI__.core;
  const invoke = core.invoke;
  const SVG = 'http://www.w3.org/2000/svg';

  let view = null;
  let selected = null; // device key
  let query = '';
  let page = null;
  // 'main_page' calls; only the newest one's reply starts the Add page.
  let pageAsked = 0;
  // A switch click waits for Rust's reply (the switch stays off).
  let switchAsked = false;
  let switchError = null;
  // Ping clicks waiting for Rust's reply (the button stays disabled).
  const asked = new Set();
  // A refused Ping click's error, by device key (until its next click).
  const pingErrors = new Map();
  // M-R7: the device's "Details" disclosure is open (one for every device,
  // for this window's life), and the devices whose Ping details are open.
  let infoOpen = false;
  const pingOpen = new Set();
  // A refused files click's error (until the next click).
  let filesError = null;
  // R-1: the rename field while it is open. The same input element is put
  // back on every render, so what was typed, the focus and the selection
  // survive a new view. { key, input, note, save, cancel, canSave, saving }
  let renameField = null;
  // The reply to the last Save: { key, message, failed }.
  let renameResult = null;
  // 'main_rename_preview' calls; only the newest reply is shown.
  let previewAsked = 0;
  // Put the focus back on Rename once the field closes.
  let focusRename = false;
  // C-1: a refused coordinator click's error, by device key.
  const coordErrors = new Map();
  // C-1: the dialog's question: { key, network } while it is open.
  let confirmFor = null;
  // C-1: put the focus back on this action ({ key, network }) after a render.
  let focusCoord = null;

  function byId(id) {
    return document.getElementById(id);
  }

  function el(tag, cls, text) {
    const e = document.createElement(tag);
    if (cls) e.className = cls;
    if (text !== undefined && text !== null) e.textContent = String(text);
    return e;
  }

  function svg(tag, attrs) {
    const e = document.createElementNS(SVG, tag);
    Object.keys(attrs).forEach(function (k) {
      e.setAttribute(k, String(attrs[k]));
    });
    return e;
  }

  // The OS icons (M-R6): simple monochrome shapes drawn here, in the text
  // colour, on a 16-unit grid. Rust picks the kind and the accessible name
  // (nest_ui::view::main_window::os_icon); an unknown kind draws the plain
  // computer.
  const OS_SHAPES = {
    // An apple: body and leaf.
    macos: [
      ['path', { d: 'M8 5.2C6.6 4 3.5 4.3 3.5 7.6c0 2.9 2 5.9 3.2 5.9.6 0 .8-.3 1.3-.3s.7.3 1.3.3c1.2 0 3.2-3 3.2-5.9C12.5 4.3 9.4 4 8 5.2z' }],
      ['path', { d: 'M8.2 4.4c0-1.4.9-2.6 2.3-2.9 0 1.4-.9 2.6-2.3 2.9z' }]
    ],
    // A window of four panes.
    windows: [
      ['rect', { x: 2, y: 2, width: 5.5, height: 5.5, rx: 0.5 }],
      ['rect', { x: 8.5, y: 2, width: 5.5, height: 5.5, rx: 0.5 }],
      ['rect', { x: 2, y: 8.5, width: 5.5, height: 5.5, rx: 0.5 }],
      ['rect', { x: 8.5, y: 8.5, width: 5.5, height: 5.5, rx: 0.5 }]
    ],
    // A penguin: head with eyes, body with a light belly, feet.
    linux: [
      ['path', { 'fill-rule': 'evenodd', d: 'M5.5 4.3a2.5 2.5 0 1 0 5 0a2.5 2.5 0 1 0-5 0zM6.6 4a.55.55 0 1 0 1.1 0a.55.55 0 1 0-1.1 0zM8.3 4a.55.55 0 1 0 1.1 0a.55.55 0 1 0-1.1 0z' }],
      ['path', { 'fill-rule': 'evenodd', d: 'M4 9.8a4 4.4 0 1 0 8 0a4 4.4 0 1 0-8 0zM5.7 10.3a2.3 3 0 1 0 4.6 0a2.3 3 0 1 0-4.6 0z' }],
      ['ellipse', { cx: 5.8, cy: 14.4, rx: 1.7, ry: 0.8 }],
      ['ellipse', { cx: 10.2, cy: 14.4, rx: 1.7, ry: 0.8 }]
    ],
    // A plain computer: screen, stand and base (outlined).
    computer: [
      ['rect', { x: 1.75, y: 2.25, width: 12.5, height: 8.5, rx: 1, fill: 'none', stroke: 'currentColor', 'stroke-width': 1.5 }],
      ['path', { d: 'M8 10.75v2.5M5 13.75h6', fill: 'none', stroke: 'currentColor', 'stroke-width': 1.5, 'stroke-linecap': 'round' }]
    ]
  };

  function osIcon(icon) {
    const kind = Object.prototype.hasOwnProperty.call(OS_SHAPES, icon.kind) ? icon.kind : 'computer';
    const s = svg('svg', { class: 'os-icon', width: 16, height: 16, viewBox: '0 0 16 16', fill: 'currentColor', role: 'img', 'aria-label': icon.label });
    const title = svg('title', {});
    title.textContent = icon.label;
    s.append(title);
    OS_SHAPES[kind].forEach(function (shape) { s.append(svg(shape[0], shape[1])); });
    return s;
  }

  function button(label, cls, onClick) {
    const b = el('button', cls, label);
    b.type = 'button';
    b.addEventListener('click', onClick);
    return b;
  }

  // M-R7: monochrome line icons (24×24, drawn with the text colour).
  const ICONS = {
    ping: [['polyline', { points: '22 12 18 12 15 21 9 3 6 12 2 12' }]],
    // A pencil (R-1).
    rename: [
      ['path', { d: 'M12 20h9' }],
      ['path', { d: 'M16.5 3.5a2.12 2.12 0 0 1 3 3L7 19l-4 1 1-4z' }]
    ],
    // A key (C-1: a coordinator holds the network's key).
    key: [
      ['circle', { cx: 7.5, cy: 15.5, r: 5.5 }],
      ['path', { d: 'M21 2l-9.6 9.6' }],
      ['path', { d: 'M15.5 7.5l3 3L22 7l-3-3' }]
    ],
    copy: [
      ['rect', { x: 9, y: 9, width: 13, height: 13, rx: 2 }],
      ['path', { d: 'M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1' }]
    ]
  };

  function icon(name) {
    const s = svg('svg', {
      class: 'icon', viewBox: '0 0 24 24', fill: 'none', stroke: 'currentColor',
      'stroke-width': 2, 'stroke-linecap': 'round', 'stroke-linejoin': 'round',
      'aria-hidden': 'true', focusable: 'false'
    });
    ICONS[name].forEach(function (part) { s.append(svg(part[0], part[1])); });
    return s;
  }

  // A button with an icon and a visible label (its accessible name); the
  // label is the returned span, for texts that change after a click.
  function iconButton(name, label, onClick) {
    const b = el('button', 'btn icon-btn');
    b.type = 'button';
    const text = el('span', null, label);
    b.append(icon(name), text);
    b.addEventListener('click', onClick);
    return { button: b, label: text };
  }

  function errorText(e) {
    return typeof e === 'string' ? e : 'Something went wrong.';
  }

  // -- pages ----------------------------------------------------------------

  function showPage(p) {
    const next = p === 'add_device' || p === 'files' ? p : 'devices';
    const changed = next !== page;
    page = next;
    byId('page-devices').hidden = page !== 'devices';
    byId('page-files').hidden = page !== 'files';
    byId('page-add').hidden = page !== 'add_device';
    byId('nav-devices').setAttribute('aria-current', page === 'devices' ? 'page' : 'false');
    byId('nav-files').setAttribute('aria-current', page === 'files' ? 'page' : 'false');
    byId('nav-add').setAttribute('aria-current', page === 'add_device' ? 'page' : 'false');
    if (!changed) return;
    // Rust keeps the Add page's invite code and join flow only while the
    // page shows: leaving forgets them here at once; showing starts them
    // once Rust has heard of it.
    const ask = ++pageAsked;
    if (page !== 'add_device') window.NestAdd.shown(false);
    invoke('main_page', { page: page })
      .catch(function () {})
      .finally(function () {
        if (ask === pageAsked && page === 'add_device') window.NestAdd.shown(true);
      });
  }

  byId('nav-devices').addEventListener('click', function () { showPage('devices'); });
  byId('nav-files').addEventListener('click', function () { showPage('files'); });
  byId('nav-add').addEventListener('click', function () { showPage('add_device'); });

  // -- list -----------------------------------------------------------------

  function allDevices() {
    if (!view) return [];
    const out = view.this_device ? [view.this_device] : [];
    view.groups.forEach(function (g) {
      g.devices.forEach(function (d) { out.push(d); });
    });
    return out;
  }

  function matches(d) {
    return query === '' || d.search.indexOf(query) >= 0;
  }

  function listItem(d) {
    const b = el('button', 'item');
    b.type = 'button';
    // What a drop on this row is sent to (F-2).
    b.setAttribute('data-key', d.key);
    b.setAttribute('aria-selected', d.key === selected ? 'true' : 'false');
    b.append(el('span', 'dot ' + d.dot));
    // The OS its Nestwork reported (M-R5), as an icon (M-R6); the plain
    // computer when it did not answer.
    b.append(osIcon(d.os_icon));
    const text = el('span', 'item-text');
    const name = el('span', 'item-name', d.name);
    if (d.coordinator) name.append(' ', el('span', 'tag', 'Coordinator'));
    text.append(name);
    const sub = d.ray_name || (d.addresses.length ? d.addresses[0].ipv6 : d.short_id);
    text.append(el('span', 'item-sub', sub));
    b.append(text, el('span', 'item-state', d.state));
    b.addEventListener('click', function () {
      selected = d.key;
      render();
    });
    return b;
  }

  function renderList() {
    const list = byId('list');
    list.replaceChildren();
    if (!view) return;
    let shown = 0;
    if (view.this_device && matches(view.this_device)) {
      list.append(listItem(view.this_device));
      shown++;
    }
    view.groups.forEach(function (g) {
      const devices = g.devices.filter(matches);
      if (query !== '' && devices.length === 0) return;
      list.append(el('div', 'group-title', g.title));
      if (g.empty && query === '') list.append(el('p', 'group-note', g.empty));
      devices.forEach(function (d) {
        list.append(listItem(d));
        shown++;
      });
      if (g.more && query === '') list.append(el('p', 'group-note', g.more));
    });
    if (query !== '' && shown === 0) list.append(el('p', 'empty', 'No device matches.'));
  }

  function renderNotices() {
    const box = byId('notices');
    box.replaceChildren();
    if (!view) return;
    view.notices.forEach(function (n) {
      box.append(el('p', 'notice', n));
    });
  }

  function renderStatus() {
    const sw = byId('switch');
    byId('status').textContent = view ? view.status : 'Loading…';
    sw.setAttribute('aria-checked', view && view.connected ? 'true' : 'false');
    sw.disabled = !view || !view.switch_enabled || switchAsked;
    const err = switchError || (view && view.toggle_error) || '';
    byId('switch-error').textContent = err;
    byId('switch-error').hidden = !err;
  }

  byId('switch').addEventListener('click', function () {
    if (!view || !view.switch_enabled || switchAsked) return;
    switchAsked = true;
    switchError = null;
    renderStatus();
    invoke('main_connect', { up: !view.connected })
      .catch(function (e) {
        switchError = errorText(e);
      })
      .finally(function () {
        switchAsked = false;
        renderStatus();
      });
  });

  // -- detail ---------------------------------------------------------------

  // A Copy button: plain ("Copy") in the address rows, with an icon and
  // its own label ("Copy name") among the device's actions.
  function copyButton(d, what, index, label) {
    let b = null;
    let text = null;
    const name = label || 'Copy';
    const click = function () {
      b.disabled = true;
      invoke('main_copy', { device: d.key, what: what, index: index })
        .then(function () {
          text.textContent = 'Copied';
        })
        .catch(function (e) {
          text.textContent = 'Not copied';
          b.title = errorText(e);
        })
        .finally(function () {
          setTimeout(function () {
            text.textContent = name;
            b.title = '';
            b.disabled = false;
          }, 1500);
        });
    };
    if (label) {
      const ib = iconButton('copy', label, click);
      b = ib.button;
      text = ib.label;
    } else {
      b = button(name, 'btn', click);
      text = b;
    }
    return b;
  }

  function row(label, value, plain, action) {
    const r = el('div', 'row');
    r.append(el('span', 'row-label', label), el('span', plain ? 'row-value plain' : 'row-value', value));
    if (action) r.append(action);
    return r;
  }

  function addresses(d) {
    const card = el('div', 'card');
    const many = d.addresses.length > 1;
    d.addresses.forEach(function (a, i) {
      const on = many ? ' on ' + a.network : '';
      if (a.ray_name) card.append(row('Name' + on, a.ray_name, false, copyButton(d, 'name', i)));
      card.append(row('IPv6' + on, a.ipv6, false, copyButton(d, 'ipv6', i)));
    });
    return card;
  }

  function chart(bars) {
    const w = 18;
    const gap = 8;
    const h = 60;
    const width = bars.length * (w + gap) + gap;
    const top = Math.max.apply(null, bars.map(function (b) { return b === null ? 0 : b; }).concat([1]));
    const s = svg('svg', { class: 'chart', width: width, height: h + 2, viewBox: '0 0 ' + width + ' ' + (h + 2), role: 'img', 'aria-label': 'Round trip of each probe' });
    s.append(svg('line', { class: 'axis', x1: 0, y1: h + 1, x2: width, y2: h + 1 }));
    bars.forEach(function (b, i) {
      const x = gap + i * (w + gap);
      if (b === null) {
        const r = svg('rect', { class: 'lost', x: x, y: h - 3, width: w, height: 3 });
        r.append(svg('title', {}));
        r.lastChild.textContent = 'Probe ' + (i + 1) + ': no reply or no readable time';
        s.append(r);
      } else {
        const bh = Math.max(2, Math.round((b / top) * h));
        const r = svg('rect', { class: 'bar', x: x, y: h - bh, width: w, height: bh });
        s.append(r);
      }
    });
    return s;
  }

  // The Ping button and its one result (M-R7), for the actions bar.
  function pingAction(d) {
    const p = d.ping;
    const ib = iconButton('ping', p.button, function () {
      if (asked.has(d.key)) return;
      asked.add(d.key);
      pingErrors.delete(d.key);
      b.disabled = true;
      invoke('main_ping', { device: d.key })
        .catch(function (e) {
          pingErrors.set(d.key, errorText(e));
        })
        .finally(function () {
          asked.delete(d.key);
          render();
        });
    });
    const b = ib.button;
    b.disabled = p.running || asked.has(d.key);
    const out = [b];
    if (p.result) out.push(el('span', p.failed ? 'ping-result failed' : 'ping-result', p.result));
    return out;
  }

  // The probes of the last Ping, behind a "Ping details" disclosure (M-R7).
  function pingDetails(d) {
    const p = d.ping.details;
    const box = el('details', 'disclosure');
    box.open = pingOpen.has(d.key);
    box.addEventListener('toggle', function () {
      if (box.open) pingOpen.add(d.key); else pingOpen.delete(d.key);
    });
    box.append(el('summary', null, 'Ping details'), el('p', 'text', p.summary));
    if (p.via) box.append(el('p', 'text muted', p.via));
    if (p.bars.length) box.append(chart(p.bars));
    if (p.lines.length) {
      const ul = el('ul', 'ping-lines');
      p.lines.forEach(function (l) { ul.append(el('li', null, l)); });
      box.append(ul);
    }
    return box;
  }

  // -- rename (R-1) ---------------------------------------------------------

  function syncRename(f) {
    f.save.disabled = f.saving || !f.canSave;
    f.cancel.disabled = f.saving;
    f.input.readOnly = f.saving;
    f.save.textContent = f.saving ? 'Saving…' : 'Save';
  }

  function showNote(f, text, isError) {
    f.note.textContent = text || '';
    f.note.hidden = !text;
    f.note.className = isError ? 'rename-note error' : 'rename-note';
  }

  // The line under the field: the name that is saved, when it differs.
  function previewRename() {
    const f = renameField;
    if (!f) return;
    const ask = ++previewAsked;
    invoke('main_rename_preview', { name: f.input.value })
      .then(function (p) {
        if (ask !== previewAsked || renameField !== f || f.saving) return;
        f.canSave = !!p.can_save;
        showNote(f, p.note, !p.can_save && !!p.note);
        syncRename(f);
      })
      .catch(function () {});
  }

  function startRename(d) {
    renameResult = null;
    const input = el('input', 'rename-input');
    input.type = 'text';
    input.value = d.rename;
    // = MAX_TYPED_LEN in nest-ui rename.rs (256). maxLength counts UTF-16
    // units, Rust counts bytes: ASCII text fits both the same; longer
    // non-ASCII text gets Rust's "That name is too long." under the field.
    input.maxLength = 256;
    input.autocomplete = 'off';
    input.spellcheck = false;
    input.setAttribute('autocapitalize', 'off');
    input.setAttribute('autocorrect', 'off');
    input.setAttribute('aria-label', 'Name of ' + d.state);
    input.setAttribute('aria-describedby', 'rename-note');
    const note = el('p', 'rename-note');
    note.id = 'rename-note';
    note.setAttribute('aria-live', 'polite');
    note.hidden = true;
    const f = {
      key: d.key, input: input, note: note, canSave: d.rename !== '', saving: false,
      save: button('Save', 'primary', function () { saveRename(); }),
      cancel: button('Cancel', 'btn', function () { stopRename(); })
    };
    input.addEventListener('input', previewRename);
    input.addEventListener('keydown', function (e) {
      if (e.key === 'Enter') {
        e.preventDefault();
        saveRename();
      } else if (e.key === 'Escape') {
        e.preventDefault();
        stopRename();
      }
    });
    renameField = f;
    syncRename(f);
    renderDetail();
    input.focus();
    input.select();
    previewRename();
  }

  function stopRename() {
    if (!renameField || renameField.saving) return;
    renameField = null;
    previewAsked++;
    focusRename = true;
    renderDetail();
  }

  function saveRename() {
    const f = renameField;
    if (!f || f.saving || !f.canSave) return;
    f.saving = true;
    syncRename(f);
    invoke('main_rename', { name: f.input.value })
      .then(function (r) {
        renameResult = { key: f.key, message: r.message, failed: !!r.failed };
        if (renameField === f) {
          renameField = null;
          focusRename = true;
        }
        if (!r.failed) {
          setTimeout(function () {
            if (renameResult && renameResult.message === r.message) {
              renameResult = null;
              renderDetail();
            }
          }, 8000);
        }
      })
      .catch(function (e) {
        // Nothing was renamed: the field stays, with why.
        if (renameField !== f) return;
        f.saving = false;
        showNote(f, errorText(e), true);
        syncRename(f);
        f.input.focus();
      })
      .finally(render);
  }

  function renderDetail() {
    const box = byId('detail');
    // The rename field keeps its focus and selection across a render.
    const field = renameField && document.activeElement === renameField.input
      ? { start: renameField.input.selectionStart, end: renameField.input.selectionEnd }
      : null;
    box.replaceChildren();
    const d = allDevices().find(function (x) { return x.key === selected; });
    if (renameField && (!d || renameField.key !== d.key || d.rename === null)) {
      renameField = null;
    }
    if (!d) {
      box.append(el('p', 'empty', view ? 'No device selected.' : 'Loading…'));
      return;
    }
    const f = renameField;
    const h = el('h1');
    h.append(el('span', 'dot ' + d.dot), osIcon(d.os_icon), f ? f.input : el('span', null, d.name));
    if (d.coordinator && !f) h.append(el('span', 'tag', 'Coordinator'));
    box.append(h);
    if (f) box.append(f.note);
    box.append(el('p', 'state', d.state));
    if (d.system) box.append(el('p', 'state', d.system));

    // Actions: Ping (peers), Copy name (its .ray name on its first
    // network, when it has one) and Rename (this computer, R-1); Save and
    // Cancel while its name is a field.
    const actions = el('div', 'actions');
    let renameButton = null;
    if (f) {
      actions.append(f.save, f.cancel);
    } else {
      if (d.ping) actions.append.apply(actions, pingAction(d));
      if (d.ray_name) actions.append(copyButton(d, 'name', 0, 'Copy name'));
      if (d.rename !== null && d.rename !== undefined) {
        renameButton = iconButton('rename', 'Rename', function () { startRename(d); }).button;
        actions.append(renameButton);
      }
      coordinateButtons(d).forEach(function (b) { actions.append(b); });
    }
    if (actions.childNodes.length) box.append(actions);
    if (!f) coordinateLines(d).forEach(function (l) { box.append(l); });
    if (renameResult && renameResult.key === d.key && !f) {
      const r = el('p', renameResult.failed ? 'error' : 'rename-done', renameResult.message);
      r.setAttribute('role', renameResult.failed ? 'alert' : 'status');
      box.append(r);
    }
    if (f && field) {
      f.input.focus();
      f.input.setSelectionRange(field.start, field.end);
    }
    // Only right after the field closed on this device, never later.
    if (focusRename && renameButton) renameButton.focus();
    focusRename = false;
    if (focusCoord && focusCoord.key === d.key) {
      box.querySelectorAll('[data-coordinate]').forEach(function (b) {
        if (b.getAttribute('data-coordinate') === focusCoord.network) b.focus();
      });
    }
    focusCoord = null;
    if (pingErrors.has(d.key)) box.append(el('p', 'error', pingErrors.get(d.key)));
    if (d.ping && d.ping.details) box.append(pingDetails(d));

    if (!d.this_device) {
      box.append(el('h2', null, 'Send files'), sendSection(d));
    } else if (view.drop) {
      box.append(el('h2', null, 'Send files'), sendToSection(view.drop));
    }

    // Everything else, collapsed (M-R7).
    const info = el('details', 'disclosure info');
    info.open = infoOpen;
    info.addEventListener('toggle', function () { infoOpen = info.open; });
    info.append(el('summary', null, 'Details'));
    if (d.addresses.length) {
      info.append(el('h2', null, 'Addresses'), addresses(d));
    }
    if (d.link) {
      info.append(el('h2', null, 'Link'), el('p', 'text', d.link));
    }
    const nets = el('div', 'card');
    d.networks.forEach(function (n) { nets.append(row('Network', n, true)); });
    nets.append(row('Rayfish id', d.short_id));
    info.append(el('h2', null, 'Networks'), nets);
    box.append(info);
  }

  // -- coordinators (C-1) ---------------------------------------------------

  // Make coordinator, one per network (not for a grant that waits).
  function coordinateButtons(d) {
    return (d.coordinate || []).filter(function (c) { return !c.waiting; }).map(function (c) {
      const ib = iconButton('key', c.busy || c.label, function () { openConfirm(d, c); });
      ib.button.setAttribute('data-coordinate', c.network);
      ib.button.setAttribute('aria-haspopup', 'dialog');
      ib.button.disabled = !!c.busy;
      return ib.button;
    });
  }

  // A grant waiting for its device ("Waiting for … to come online" and
  // Cancel), the last change's line, a refused click's error.
  function coordinateLines(d) {
    const out = [];
    (d.coordinate || []).filter(function (c) { return c.waiting; }).forEach(function (c) {
      const line = el('div', 'coord-wait');
      line.append(icon('key'), el('span', null, c.busy || c.waiting));
      const cancel = button('Cancel', 'btn', function () {
        cancel.disabled = true;
        coordinatorCall('main_cancel_coordinator', d.key, c.network);
      });
      cancel.setAttribute('data-coordinate', c.network);
      cancel.setAttribute('aria-label', 'Cancel: ' + c.waiting);
      cancel.disabled = !!c.busy;
      line.append(cancel);
      out.push(line);
    });
    if (d.coordinator_note) {
      const n = d.coordinator_note;
      const p = el('p', n.failed ? 'error' : 'rename-done', n.text);
      p.setAttribute('role', n.failed ? 'alert' : 'status');
      out.push(p);
    }
    if (coordErrors.has(d.key)) out.push(el('p', 'error', coordErrors.get(d.key)));
    return out;
  }

  function coordinatorCall(cmd, key, network) {
    coordErrors.delete(key);
    focusCoord = { key: key, network: network };
    invoke(cmd, { device: key, network: network })
      .catch(function (e) { coordErrors.set(key, errorText(e)); })
      .finally(render);
  }

  // The dialog: the device can add and remove devices there, and this
  // cannot be undone. The focus starts on Cancel, so Enter cancels; Esc
  // too; the confirm button takes a click (or Tab, then Enter). The focus
  // goes back to the action.
  const dialog = byId('confirm');

  function openConfirm(d, c) {
    confirmFor = { key: d.key, network: c.network };
    byId('confirm-text').textContent = c.confirm;
    if (typeof dialog.showModal === 'function') {
      dialog.showModal();
    } else {
      dialog.setAttribute('open', '');
    }
    // Cancel has the focus: an Enter pressed once too often (a key that
    // cannot be taken back) cancels; Make coordinator takes a click or Tab.
    byId('confirm-cancel').focus();
  }

  function closeConfirm(ok) {
    const asked = confirmFor;
    confirmFor = null;
    if (typeof dialog.close === 'function') {
      if (dialog.open) dialog.close();
    } else {
      dialog.removeAttribute('open');
    }
    if (!asked) return;
    if (ok) {
      coordinatorCall('main_make_coordinator', asked.key, asked.network);
    } else {
      focusCoord = asked;
      renderDetail();
    }
  }

  byId('confirm-ok').addEventListener('click', function () { closeConfirm(true); });
  byId('confirm-cancel').addEventListener('click', function () { closeConfirm(false); });
  // Esc (the dialog's own cancel).
  dialog.addEventListener('cancel', function (e) {
    e.preventDefault();
    closeConfirm(false);
  });
  dialog.addEventListener('keydown', function (e) {
    if (e.key === 'Escape') {
      e.preventDefault();
      closeConfirm(false);
    }
  });

  // -- files ----------------------------------------------------------------

  function filesCall(cmd, args) {
    filesError = null;
    invoke(cmd, args)
      .catch(function (e) {
        filesError = errorText(e);
      })
      .finally(render);
  }

  // The upload icon of the drop zone (an arrow into a tray).
  function uploadIcon() {
    const icon = svg('svg', {
      viewBox: '0 0 24 24', width: 28, height: 28, 'class': 'drop-icon', 'aria-hidden': 'true',
    });
    icon.append(svg('path', {
      d: 'M12 15V4M7 9l5-5 5 5M5 14v5h14v-5',
      fill: 'none', 'stroke-width': 1.8, 'stroke-linecap': 'round', 'stroke-linejoin': 'round',
    }));
    return icon;
  }

  // The dropped files (names from Rust), with their buttons.
  function dropList(drop, buttons) {
    const area = el('div', 'drop-area staged');
    area.append(el('p', 'text', drop.title));
    const ul = el('ul', 'drop-names');
    drop.names.forEach(function (n) { ul.append(el('li', null, n)); });
    area.append(ul);
    if (drop.left_out) area.append(el('p', 'text muted', drop.left_out));
    const bar = el('div', 'drop-buttons');
    buttons.forEach(function (b) { bar.append(b); });
    bar.append(button('Clear', 'btn', function () {
      filesCall('main_clear_drop', { drop: drop.id });
    }));
    area.append(bar);
    return area;
  }

  // One send: its name and one short status line; progress and Cancel while
  // Rayfish still has it.
  function sendLine(l) {
    const li = el('li', 'send-line ' + l.state);
    const text = el('div', 'file-text');
    text.append(el('span', 'file-name', l.name), el('span', 'send-status', l.status));
    if (l.percent !== null) text.append(progressBar(l.percent));
    li.append(text);
    if (l.cancel !== null) {
      const c = button(l.canceling ? 'Canceling…' : 'Cancel', 'btn', function () {
        c.disabled = true;
        filesCall('main_cancel_transfer', { id: l.cancel });
      });
      c.disabled = l.canceling;
      li.append(c);
    }
    return li;
  }

  // A device's "Send files" area: a drop zone, or the dropped files with
  // "Send to <device>", and what this window sent to this device.
  function sendSection(d) {
    const box = el('div');
    const drop = view && view.drop;
    if (drop) {
      box.append(dropList(drop, [
        button('Send to ' + d.name, 'primary', function () {
          filesCall('main_send_files', { device: d.key, drop: drop.id });
        }),
      ]));
    } else {
      const area = el('div', 'drop-area');
      area.append(uploadIcon(), el('p', 'drop-title', 'Drop files here'));
      box.append(area);
    }
    if (filesError) box.append(el('p', 'error', filesError));
    const lines = view ? view.sends.filter(function (l) { return l.device === d.key; }) : [];
    if (lines.length) {
      const ul = el('ul', 'send-lines');
      lines.forEach(function (l) { ul.append(sendLine(l)); });
      box.append(ul);
    }
    return box;
  }

  // This Mac / This PC with dropped files: choose the device to send to.
  function sendToSection(drop) {
    const box = el('div');
    const others = allDevices().filter(function (d) { return !d.this_device; });
    const buttons = [];
    if (others.length) {
      const pick = el('select', 'send-to');
      pick.setAttribute('aria-label', 'Send to');
      others.forEach(function (d) {
        const o = el('option', null, d.name);
        o.value = d.key;
        pick.append(o);
      });
      buttons.push(pick, button('Send', 'primary', function () {
        filesCall('main_send_files', { device: pick.value, drop: drop.id });
      }));
    }
    box.append(dropList(drop, buttons));
    if (!others.length) box.append(el('p', 'text muted', 'No other device to send to.'));
    if (filesError) box.append(el('p', 'error', filesError));
    return box;
  }

  // Files were dropped at (x, y) and staged as drop `id` (F-2).
  function dropped(id, x, y) {
    filesError = null;
    let key = null;
    if (page === 'devices') {
      const hit = document.elementFromPoint(x, y);
      const row = hit ? hit.closest('[data-key]') : null;
      if (row) selected = row.getAttribute('data-key');
      key = selected;
    }
    showPage('devices');
    const d = allDevices().find(function (e) { return e.key === key; });
    if (d && !d.this_device && view && view.drop && view.drop.id === id) {
      filesCall('main_send_files', { device: d.key, drop: id });
    } else {
      render();
    }
  }

  function fileRow(name, sub, actions) {
    const r = el('div', 'file-row');
    const text = el('div', 'file-text');
    text.append(el('span', 'file-name', name));
    if (sub) text.append(el('span', 'file-sub', sub));
    r.append(text);
    if (actions) r.append(actions);
    return { row: r, text: text };
  }

  function progressBar(percent) {
    const bar = el('div', 'progress');
    const tens = Math.max(0, Math.min(10, Math.round(percent / 10))) * 10;
    bar.append(el('div', 'progress-bar p' + tens));
    return bar;
  }

  // The "Require approval" switch (F-2): sends on/off only.
  function renderApproval(a) {
    const box = byId('files-approval');
    box.replaceChildren();
    const sw = el('button', 'switch approval');
    sw.type = 'button';
    sw.setAttribute('role', 'switch');
    sw.setAttribute('aria-checked', a.on ? 'true' : 'false');
    const track = el('span', 'switch-track');
    track.setAttribute('aria-hidden', 'true');
    track.append(el('span', 'switch-knob'));
    sw.append(track, el('span', null, 'Require approval'));
    sw.addEventListener('click', function () {
      filesError = null;
      invoke('main_files_approval', { on: !a.on })
        .catch(function (e) { filesError = errorText(e); })
        .finally(render);
    });
    box.append(sw, el('p', 'hint', a.note));
    if (a.error) box.append(el('p', 'error', a.error));
  }

  function renderFiles() {
    const count = byId('files-count');
    count.hidden = !view || view.files_waiting === 0;
    count.textContent = view ? String(view.files_waiting) : '';
    const body = byId('files-body');
    const notice = byId('files-notice');
    body.replaceChildren();
    notice.replaceChildren();
    if (!view) return;
    const f = view.files;
    byId('files-folder').textContent = f.folder;
    renderApproval(f.approval);
    if (f.receiving) notice.append(el('p', 'notice', f.receiving));
    if (f.notice) notice.append(el('p', 'notice', f.notice));
    if (filesError) notice.append(el('p', 'error', filesError));

    if (f.waiting.length) {
      body.append(el('h2', null, 'Waiting for you'));
      const card = el('div', 'card');
      f.waiting.forEach(function (w) {
        const actions = el('div', 'file-actions');
        const accept = button('Accept', 'primary', function () {
          accept.disabled = true;
          filesCall('main_accept_file', { id: w.id });
        });
        const reject = button('Reject', 'btn', function () {
          reject.disabled = true;
          filesCall('main_reject_file', { id: w.id });
        });
        accept.disabled = !!w.busy || !f.can_accept;
        reject.disabled = !!w.busy;
        actions.append(accept, reject);
        const sub = 'From ' + w.from + ' · ' + w.size + (w.busy ? ' · ' + w.busy : '');
        const r = fileRow(w.name, sub, actions);
        if (w.note) r.text.append(el('span', 'file-sub file-error', w.note));
        card.append(r.row);
      });
      body.append(card);
    }
    if (f.received.length) {
      body.append(el('h2', null, 'Received'));
      const card = el('div', 'card');
      f.received.forEach(function (r) {
        let actions = null;
        if (r.can_show) {
          actions = el('div', 'file-actions');
          actions.append(button('Show in folder', 'btn', function () {
            filesCall('main_show_file', { seq: r.seq });
          }));
        }
        const row = fileRow(r.name, r.line, actions);
        if (r.note) row.text.append(el('span', 'file-sub file-error', r.note));
        card.append(row.row);
      });
      body.append(card);
    }
    if (f.results.length) {
      const bar = el('div', 'ping-bar');
      bar.append(button('Show Downloads folder', 'btn', function () {
        filesCall('main_show_folder', {});
      }));
      const ul = el('ul', 'results');
      f.results.forEach(function (r) { ul.append(el('li', null, r)); });
      body.append(el('h2', null, 'Done here'), ul, bar);
    }
    if (f.transfers.length) {
      body.append(el('h2', null, 'Transfers'));
      const card = el('div', 'card');
      f.transfers.forEach(function (t) {
        let actions = null;
        // A transfer's Cancel; a queued offer's Cancel rejects it (F-3).
        if (t.cancel !== null || t.reject !== null) {
          actions = el('div', 'file-actions');
          const c = button(t.canceling ? 'Canceling…' : 'Cancel', 'btn', function () {
            c.disabled = true;
            if (t.cancel !== null) filesCall('main_cancel_transfer', { id: t.cancel });
            else filesCall('main_reject_file', { id: t.reject });
          });
          c.disabled = t.canceling;
          actions.append(c);
        }
        const r = fileRow(t.name, t.line, actions);
        if (t.percent !== null && t.state === 'transferring') r.text.append(progressBar(t.percent));
        if (t.error) r.text.append(el('span', 'file-sub file-error', t.error));
        if (t.saved_to) r.text.append(el('span', 'file-sub', t.saved_to));
        card.append(r.row);
      });
      body.append(card);
    }
    if (f.queued.length) {
      body.append(el('h2', null, 'Queued until the device is online'));
      const card = el('div', 'card');
      f.queued.forEach(function (q) {
        card.append(fileRow(q.name, 'To ' + q.to + ' · ' + q.size).row);
      });
      body.append(card);
    }
    if (f.empty) body.append(el('p', 'empty', f.empty));
  }

  // -- add a device (add.js) ------------------------------------------------

  function renderAdd() {
    if (view) window.NestAdd.view(view.add);
  }

  // -- wiring ---------------------------------------------------------------

  function render() {
    const devices = allDevices();
    if (!devices.some(function (d) { return d.key === selected; })) {
      selected = devices.length ? devices[0].key : null;
    }
    renderStatus();
    renderNotices();
    renderList();
    renderDetail();
    renderFiles();
    renderAdd();
  }

  byId('search').addEventListener('input', function (e) {
    query = e.target.value.trim().toLowerCase();
    renderList();
  });

  const channel = new core.Channel();
  channel.onmessage = function (msg) {
    if (msg.kind === 'view') {
      view = msg.view;
      render();
    } else if (msg.kind === 'show') {
      showPage(msg.page);
    } else if (msg.kind === 'drag') {
      byId('app').classList.toggle('dragging', !!msg.over);
    } else if (msg.kind === 'dropped') {
      dropped(msg.drop, msg.x, msg.y);
    }
  };
  invoke('main_subscribe', { channel: channel }).catch(function (e) {
    byId('status').textContent = errorText(e);
  });
})();
