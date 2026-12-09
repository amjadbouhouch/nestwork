// DEV ONLY (M-R2 page proof): a fake window.__TAURI__ for previewing
// ui/main.html in a browser (ui-dev/main.html, outside frontendDist, so never
// bundled). Never referenced by ui/main.html. Data mirrors what
// nest_ui::view::main_window sends. Scenario: ?s=normal | add | down.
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
    this_mac: scenario === 'down' ? null : me,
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
    add: {
      text: "Invite another device to one of this Mac's networks. In the invite window you can create a single-use invite code that expires in 24 hours. It is shown as text, and as a QR code if you ask for one. Only a coordinator of a network can create invites for it.",
      button: 'Add a device…', enabled: scenario !== 'down'
    }
  };
  function Channel() { this.onmessage = function () {}; }
  window.__TAURI__ = { core: {
    Channel: Channel,
    invoke: function (cmd, args) {
      if (cmd === 'main_subscribe') {
        setTimeout(function () {
          args.channel.onmessage({ kind: 'show', page: scenario === 'add' ? 'add_device' : 'devices' });
          args.channel.onmessage({ kind: 'view', view: view });
        }, 10);
      }
      return Promise.resolve();
    }
  } };
})();
