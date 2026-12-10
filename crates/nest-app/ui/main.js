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
  // A refused files click's error (until the next click).
  let filesError = null;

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

  function button(label, cls, onClick) {
    const b = el('button', cls, label);
    b.type = 'button';
    b.addEventListener('click', onClick);
    return b;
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
    const text = el('span', 'item-text');
    text.append(el('span', 'item-name', d.name));
    const sub = d.ray_name || (d.addresses.length ? d.addresses[0].ipv6 : d.short_id);
    const subLine = el('span', 'item-sub');
    // The OS its Nestwork reported (M-R5); nothing when it did not answer.
    if (d.os) subLine.append(el('span', 'item-os', d.os), document.createTextNode(' · '));
    subLine.append(document.createTextNode(sub));
    text.append(subLine);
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

  function copyButton(d, what, index) {
    const b = button('Copy', 'btn', function () {
      b.disabled = true;
      invoke('main_copy', { device: d.key, what: what, index: index })
        .then(function () {
          b.textContent = 'Copied';
        })
        .catch(function (e) {
          b.textContent = 'Not copied';
          b.title = errorText(e);
        })
        .finally(function () {
          setTimeout(function () {
            b.textContent = 'Copy';
            b.title = '';
            b.disabled = false;
          }, 1500);
        });
    });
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

  function pingSection(d) {
    const p = d.ping;
    const box = el('div');
    const bar = el('div', 'ping-bar');
    const b = button(p.button, 'btn', function () {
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
    b.disabled = p.running || asked.has(d.key);
    bar.append(b);
    box.append(bar, el('p', 'text', p.summary));
    if (p.via) box.append(el('p', 'text muted', p.via));
    if (p.bars.length) box.append(chart(p.bars));
    if (p.lines.length) {
      const ul = el('ul', 'ping-lines');
      p.lines.forEach(function (l) { ul.append(el('li', null, l)); });
      box.append(ul);
    }
    if (pingErrors.has(d.key)) box.append(el('p', 'error', pingErrors.get(d.key)));
    return box;
  }

  function renderDetail() {
    const box = byId('detail');
    box.replaceChildren();
    const d = allDevices().find(function (x) { return x.key === selected; });
    if (!d) {
      box.append(el('p', 'empty', view ? 'No device selected.' : 'Loading…'));
      return;
    }
    const h = el('h1');
    h.append(el('span', 'dot ' + d.dot), el('span', null, d.name));
    box.append(h, el('p', 'state', d.state));
    if (d.system) box.append(el('p', 'state', d.system));

    if (d.addresses.length) {
      box.append(el('h2', null, 'Addresses'), addresses(d));
    }
    if (d.link) {
      box.append(el('h2', null, 'Link'), el('p', 'text', d.link));
    }
    if (d.ping) {
      box.append(el('h2', null, 'Ping'), pingSection(d));
    }
    if (!d.this_device) {
      box.append(el('h2', null, 'Send files'), sendSection(d));
    } else if (view.drop) {
      box.append(el('h2', null, 'Send files'), sendToSection(view.drop));
    }
    const nets = el('div', 'card');
    d.networks.forEach(function (n) { nets.append(row('Network', n, true)); });
    nets.append(row('Rayfish id', d.short_id));
    box.append(el('h2', null, 'Networks'), nets);
  }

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
        card.append(fileRow(r.name, r.line, actions).row);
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
        if (t.cancel !== null) {
          actions = el('div', 'file-actions');
          const c = button(t.canceling ? 'Canceling…' : 'Cancel', 'btn', function () {
            c.disabled = true;
            filesCall('main_cancel_transfer', { id: t.cancel });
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
