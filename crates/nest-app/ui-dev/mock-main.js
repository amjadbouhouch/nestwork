// DEV ONLY (M-R2 page proof): a fake window.__TAURI__ for previewing
// ui/main.html in a browser (ui-dev/main.html, outside frontendDist, so never
// bundled). Never referenced by ui/main.html. Data mirrors what
// nest_ui::view::main_window sends. Scenario: ?s=normal | add | join | down.
'use strict';

(function () {
  const scenario = new URLSearchParams(location.search).get('s') || 'normal';
  const hint = 'Asks Rayfish to send 5 probes to this device, 0.5 s apart, and shows the round trip of each reply.';
  function key(n) { return n.repeat(64).slice(0, 64); }
  function ping(extra) {
    return Object.assign({ running: false, button: 'Ping', summary: hint, via: null, lines: [], bars: [] }, extra || {});
  }
  function dev(k, name, ray, ip, state, dot, link, p) {
    return {
      key: key(k), this_mac: false, name: name, ray_name: ray, state: state, dot: dot, link: link,
      addresses: [{ network: 'home', ray_name: ray, ipv6: ip }], networks: ['home'],
      short_id: key(k).slice(0, 10), search: (name + ' ' + (ray || '') + ' ' + ip).toLowerCase(), ping: p || ping()
    };
  }
  const me = {
    key: key('a'), this_mac: true, name: 'mbp', ray_name: 'mbp.home.ray', state: 'This Mac', dot: 'self', link: null,
    addresses: [
      { network: 'home', ray_name: 'mbp.home.ray', ipv6: 'fd5e:1a2b:3c4d::1' },
      { network: 'work', ray_name: 'mbp.work.ray', ipv6: 'fd7a:9b8c:7d6e::1' }
    ],
    networks: ['home (coordinator)', 'work'], short_id: 'aaaaaaaaaa', search: 'mbp', ping: null
  };
  const pinged = ping({
    summary: '4 of 5 probes answered (20% lost); round trip min 3 ms, avg 9 ms, max 21 ms.',
    via: 'Direct link on home',
    lines: ['Probe 1: 4 ms', 'Probe 2: 21 ms', 'Probe 3: no reply', 'Probe 4: 3 ms', 'Probe 5: 8 ms'],
    bars: [4.1, 21.2, null, 3.0, 8.4]
  });
  const view = {
    status: scenario === 'down' ? 'Status unknown' : 'Connected',
    connected: scenario !== 'down',
    notices: scenario === 'down' ? ['Nestwork engine is not running', "No reading of Rayfish's status, so no devices are listed"] : [],
    this_device: scenario === 'down' ? null : me,
    groups: scenario === 'down' ? [] : [
      { title: 'Devices on home', empty: null, more: null, devices: [
        dev('2', 'desktop', 'desktop.home.ray', 'fd5e:1a2b:3c4d::2', 'Connected', 'green', 'Direct link, 4 ms round trip', pinged),
        dev('3', 'laptop', 'laptop.home.ray', 'fd5e:1a2b:3c4d::3', 'Not checked', 'ring', 'No live link'),
        dev('4', 'nas', null, 'fd5e:1a2b:3c4d::4', 'Not connected', 'grey', 'No live link')
      ] },
      { title: 'Devices on work', empty: null, more: null, devices: [
        dev('5', 'build-<b>server</b>', 'build-server.work.ray', 'fd7a:9b8c:7d6e::5', 'Checking…', 'ring', 'No live link')
      ] }
    ],
    switch_enabled: scenario !== 'down',
    toggle_error: null,
    add: scenario === 'join' ? {
      text: 'This Mac is not on a network yet. Paste an invite code from a device that coordinates a network to join it, or create a new network that this Mac coordinates.',
      mode: 'join'
    } : {
      text: "Create a single-use invite code here; it expires in 24 hours. On the new device, once Rayfish runs there (Nestwork's menu says how to set it up), choose Join a network… in Nestwork's menu and paste the code, or run `nestwork join` there and paste it when asked.",
      mode: scenario === 'down' ? 'wait' : 'invite'
    },
    files: { folder: 'Accepted files go to Downloads.', notice: null, waiting: [], results: [], transfers: [], queued: [], empty: 'No files yet.', can_accept: true },
    files_waiting: 0,
    drop: null,
    sends: []
  };
  const flowView = {
    title: 'Join a network',
    screen: { step: 'network', pick: 'join', default_name: 'home' },
    busy: null, message: null, warning: null
  };
  const replies = {
    invite_networks: [
      { name: 'home', coordinator: true, coordinators: [], note: null },
      { name: 'work', coordinator: false, coordinators: ['0303030303'], note: 'This Mac is not a coordinator of “work”; ask a coordinator (0303030303) for an invite.' }
    ],
    invite_list: [{ id: 'a1b2c3d4', status: 'Not used yet', detail: 'expires in 23 hours', hostname: 'laptop', revocable: true, current: false }],
    invite_create: { network: 'home', id: 'e5f6a7b8', code: 'MOCKCODE-NOT-A-REAL-INVITE', expires: '24 hours', hostname: null },
    invite_qr: '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10" fill="#000"/></svg>',
    invite_revoke: { id: 'a1b2c3d4', message: 'Invite revoked; its code no longer works.' },
    setup_check: flowView,
    setup_view: flowView,
    setup_join: flowView,
    setup_create: flowView
  };
  function Channel() { this.onmessage = function () {}; }
  window.__TAURI__ = { core: {
    Channel: Channel,
    invoke: function (cmd, args) {
      if (cmd === 'main_subscribe') {
        setTimeout(function () {
          args.channel.onmessage({ kind: 'show', page: scenario === 'add' || scenario === 'join' ? 'add_device' : 'devices' });
          args.channel.onmessage({ kind: 'view', view: view });
        }, 10);
      }
      if (cmd === 'main_connect') {
        view.connected = args.up;
        view.status = args.up ? 'Connected' : 'Disconnected';
      }
      return Promise.resolve(replies[cmd]);
    }
  } };
})();
