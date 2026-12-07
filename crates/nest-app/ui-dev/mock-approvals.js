// DEV ONLY (S-M8 page proof): a fake window.__TAURI__ for previewing
// ui/approvals.html in a browser (ui-dev/approvals.html, outside frontendDist,
// so never bundled). Never referenced by ui/approvals.html.
// Data mirrors what nest_ui::view::approvals sends (texts already cleaned:
// hostile characters arrive as "?"). Scenario: ?s=normal | engine-down |
// ray-down | many | empty.
'use strict';

(function () {
  const scenario = new URLSearchParams(location.search).get('s') || 'normal';
  const x63 = 'x'.repeat(63) + '…';

  function reqRow(id, claims, seen) {
    return {
      id: id,
      claims: claims,
      seen: seen,
      confirm_approve: 'Approve join request ' + id + ' on “home”? It ' + claims + '; it joins the network.',
      confirm_deny: 'Deny join request ' + id + ' on “home”? It ' + claims + '.'
    };
  }

  function engRow(fp, claims, endpoint, seen) {
    const short = fp.slice(0, 14) + '…';
    return {
      fingerprint: fp,
      short: short,
      claims: claims,
      endpoint: endpoint,
      seen: seen,
      confirm_approve: 'Approve engine ' + short + '? It ' + claims +
        ". Approved engines can use this Mac's clipboard sync and services.",
      confirm_deny: 'Deny engine ' + short + '? It ' + claims + '. It stays refused until you approve it.'
    };
  }

  let requests = [
    reqRow('d1b2c3d4e5', 'claims to be “desktop”', 'waiting 2 min'),
    reqRow('0f0f0f0f0f', 'claims to be “desktop”', 'waiting 40 s'),
    reqRow('a1b2c3d4e5', 'claims to be “evil?txt.exe”', 'waiting 30 s'),
    reqRow('b1b2c3d4e5', 'claims to be “zero?width”', 'waiting 12 s'),
    reqRow('c1b2c3d4e5', 'claims to be “' + x63 + '”', 'waiting 9 s'),
    reqRow('e1b2c3d4e5', 'claims to be “two?lines”', 'waiting 5 s'),
    reqRow('f1b2c3d4e5', 'claims to be “<script>alert(1)</script>”', 'waiting 0 s'),
    reqRow('9999999999', 'gave no name', 'waiting 0 s')
  ];
  let engines = [
    engRow('nest:ABCD-EFGH-IJKL-MNOP-QRST', 'claims to be “laptop”', 'claims Rayfish id 1a2b3c4d5e', 'first seen 3 min ago'),
    engRow('nest:2345-67AB-CDEF-GHIJ-KLMN', 'claims to be “<img src=x onerror=alert(1)>”', '', 'first seen: unknown')
  ];
  if (scenario === 'many') {
    requests = [];
    engines = [];
    for (let i = 0; i < 50; i++) {
      const id = ('0000000000' + i.toString(16)).slice(-10);
      requests.push(reqRow(id, 'claims to be “same”', 'waiting ' + (50 - i) + ' min'));
      const c = 'ABCDEFGHIJKLMNOPQRSTUVWXYZ234567';
      engines.push(engRow('nest:' + c[Math.floor(i / 32)] + c[i % 32] + 'AA-AAAA-AAAA-AAAA-AAAA',
        'claims to be “engine ' + i + '”', '', 'first seen ' + i + ' min ago'));
    }
  }
  if (scenario === 'empty') {
    requests = [];
    engines = [];
  }
  // This one was handled by another coordinator after the window loaded.
  const goneElsewhere = new Set(['0f0f0f0f0f']);

  function page() {
    const rayfish = scenario === 'ray-down'
      ? { message: 'Rayfish is not running.', networks: [], more: null }
      : {
          message: null,
          networks: [
            {
              title: 'Network “home”',
              network: 'home',
              error: null,
              empty: requests.length ? null : 'No join requests.',
              rows: requests.filter(function (r) { return !goneElsewhere.has(r.id) || !handledOnce; }),
              more: scenario === 'many' ? '206 more not shown here; see `nestwork requests` for this network.' : null
            },
            {
              title: 'Network “work”',
              network: 'work',
              error: 'Rayfish: only the coordinator of \'work\' has join requests',
              empty: null,
              rows: [],
              more: null
            }
          ],
          more: null
        };
    const engine = scenario === 'engine-down'
      ? { message: 'Nestwork engine is not running.', rows: [], more: null }
      : { message: engines.length ? null : 'No engines waiting.', rows: engines, more: null };
    return { rayfish: rayfish, engine: engine };
  }

  let handledOnce = false;
  const calls = [];
  function later(v) {
    return new Promise(function (ok) { setTimeout(function () { ok(v); }, 500); });
  }

  window.__TAURI__ = {
    core: {
      invoke: function (cmd, args) {
        calls.push([cmd, args]);
        window.__mockCalls = calls;
        if (cmd === 'approvals_load') return later(page());
        if (cmd === 'approvals_decide_request') {
          if (goneElsewhere.has(args.id)) {
            handledOnce = true;
            return later({ kind: 'handled', message: 'Join request ' + args.id + ' on “home” was already handled; the list was refreshed.' });
          }
          requests = requests.filter(function (r) { return r.id !== args.id; });
          return later({ kind: 'done', message: (args.approve ? 'Approved' : 'Denied') + ' join request ' + args.id + ' on “home”. Rayfish: accepted ' + args.id });
        }
        if (cmd === 'approvals_decide_engine') {
          engines = engines.filter(function (r) { return r.fingerprint !== args.fingerprint; });
          return later({ kind: 'done', message: (args.approve ? 'Approved' : 'Denied') + ' engine ' + args.fingerprint.slice(0, 14) + '….' });
        }
        return Promise.reject('unknown command ' + cmd);
      }
    }
  };
})();
