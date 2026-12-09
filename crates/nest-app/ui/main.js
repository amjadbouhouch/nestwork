// Main window (M-R2). Plain JS, no dependencies. Every text comes from Rust
// (nest_ui::view::main_window) and goes in with textContent, never as HTML;
// this page only lays it out, filters it by the search box and sends ids
// back (a device key, a copy kind and an index).
//
// The view arrives through a channel handed to 'main_subscribe': Rust sends
// it whenever the menu's reading changes. The page has no timer of its own.
'use strict';

(function () {
  const core = window.__TAURI__.core;
  const invoke = core.invoke;
  const SVG = 'http://www.w3.org/2000/svg';

  let view = null;
  let selected = null; // device key
  let query = '';
  let page = 'devices';
  // Ping clicks waiting for Rust's reply (the button stays disabled).
  const asked = new Set();
  // A refused Ping click's error, by device key (until its next click).
  const pingErrors = new Map();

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
    page = p === 'add_device' ? 'add_device' : 'devices';
    byId('page-devices').hidden = page !== 'devices';
    byId('page-add').hidden = page !== 'add_device';
    byId('nav-devices').setAttribute('aria-current', page === 'devices' ? 'page' : 'false');
    byId('nav-add').setAttribute('aria-current', page === 'add_device' ? 'page' : 'false');
  }

  byId('nav-devices').addEventListener('click', function () { showPage('devices'); });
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
    b.setAttribute('aria-selected', d.key === selected ? 'true' : 'false');
    b.append(el('span', 'dot ' + d.dot));
    const text = el('span', 'item-text');
    text.append(el('span', 'item-name', d.name));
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
    byId('status').textContent = view ? view.status : 'Loading…';
    byId('status-dot').className = 'dot ' + (view && view.connected ? 'on' : 'off');
  }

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

    if (d.addresses.length) {
      box.append(el('h2', null, 'Addresses'), addresses(d));
    }
    if (d.link) {
      box.append(el('h2', null, 'Link'), el('p', 'text', d.link));
    }
    if (d.ping) {
      box.append(el('h2', null, 'Ping'), pingSection(d));
    }
    const nets = el('div', 'card');
    d.networks.forEach(function (n) { nets.append(row('Network', n, true)); });
    nets.append(row('Rayfish id', d.short_id));
    box.append(el('h2', null, 'Networks'), nets);
  }

  // -- add a device ---------------------------------------------------------

  function renderAdd() {
    const b = byId('add-button');
    if (!view) return;
    byId('add-text').textContent = view.add.text;
    b.textContent = view.add.button;
    b.disabled = !view.add.enabled;
  }

  byId('add-button').addEventListener('click', function () {
    const err = byId('add-error');
    err.hidden = true;
    invoke('main_add_device').catch(function (e) {
      err.textContent = errorText(e);
      err.hidden = false;
    });
  });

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
    }
  };
  invoke('main_subscribe', { channel: channel }).catch(function (e) {
    byId('status').textContent = errorText(e);
  });
})();
