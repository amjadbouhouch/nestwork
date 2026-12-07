// DEV ONLY (never shipped; ui-dev/ is outside frontendDist): a fake
// window.__TAURI__ for previewing ui/setup.html in a browser. Each state is a
// View shaped like nest_ui::setup::flow::View, with the texts Rust produces.
// Pick one with the URL hash: setup.html#install, #join-error, …
'use strict';

(function () {
  const V = '0.5.21';
  const password = 'macOS asks for an administrator password.';
  const view = (title, screen, extra) => Object.assign(
    { title, screen, busy: null, message: null, warning: null }, extra || {});
  const setup = (screen, extra) => view('Set up Nestwork', screen, extra);
  const join = (screen, extra) => view('Join a network', screen, extra);
  const err = (text) => ({ error: true, text });
  const info = (text) => ({ error: false, text });

  const install = {
    step: 'rayfish',
    mode: 'install',
    title: 'Install Rayfish',
    text: `Nestwork runs on Rayfish ${V}, a private network service. Nestwork downloads it, ` +
      `checks it against a fixed fingerprint and installs it; ${password}`,
    button: 'Install Rayfish…',
  };
  const networkCreate = { step: 'network', pick: 'create', default_name: 'home' };
  const networkJoin = { step: 'network', pick: 'join', default_name: 'home' };

  const STATES = {
    checking: setup({ step: 'checking' }, { busy: 'Checking Rayfish…' }),
    install: setup(install),
    'install-cancelled': setup(install, { message: err('Nothing was changed.') }),
    'install-timeout': setup(Object.assign({}, install, { button: null }), {
      message: err('Rayfish setup did not finish within 360 s; it may still be running. ' +
        'Check again in a moment.'),
    }),
    update: setup({
      step: 'rayfish',
      mode: 'update',
      title: 'Update Rayfish',
      text: `Rayfish 0.5.19 is installed; this Nestwork needs ${V}. ${password}`,
      button: 'Update Rayfish…',
    }, {
      warning: `Rayfish updates itself automatically and may move past ${V}, ` +
        'the version this Nestwork supports.',
    }),
    start: setup({
      step: 'rayfish',
      mode: 'start',
      title: 'Start Rayfish',
      text: `Rayfish is installed but not running. ${password}`,
      button: 'Start Rayfish…',
    }),
    grant: join({
      step: 'rayfish',
      mode: 'grant',
      title: 'Allow access',
      text: 'Rayfish must let your account make changes, such as creating or joining a ' +
        `network. ${password}`,
      button: 'Grant access…',
    }, {
      message: info('Rayfish did not let your account make this change. Grant access, ' +
        'then try again.'),
    }),
    app: setup({
      step: 'rayfish_app',
      running: false,
      text: 'The Rayfish app is installed but not connected. Open it and connect; ' +
        'Nestwork works with it.',
    }),
    blocked: setup({
      step: 'blocked',
      text: `Rayfish 0.6.0 is newer than this Nestwork supports (${V}). Update Nestwork; ` +
        'Rayfish is never downgraded.',
    }),
    'network-create': setup(networkCreate, { message: info('Rayfish is installed.') }),
    'create-error': setup(networkCreate, {
      message: err('Rayfish: network \'home\' already active'),
    }),
    'network-join': join(networkJoin),
    joining: join(networkJoin, { busy: 'Joining… (this can take up to 30 seconds)' }),
    'join-error': join(networkJoin, {
      message: err('invalid invite code: checksum mismatch (was it copied in full?)'),
    }),
    'join-timeout': join(networkJoin, { message: err('join timed out after 30s') }),
    engine: setup({ step: 'engine', failed: false }, { busy: 'Starting the Nestwork engine…' }),
    'engine-failed': setup({ step: 'engine', failed: true }, {
      message: err('The Nestwork engine could not be started: launchctl bootstrap ' +
        'gui/501 failed (exit 5)'),
    }),
    'done-created': setup({
      step: 'done',
      text: 'Created the network “home”; this Mac (fd7a:115c:a1e0::1) coordinates it. ' +
        'Add devices with “Add a device…” in the menu.',
    }),
    'done-queued': join({
      step: 'done',
      text: 'Waiting for a coordinator to admit this Mac. The menu shows the network once ' +
        'it does.',
    }),
  };

  const state = () => STATES[location.hash.slice(1)] || STATES.install;

  window.__TAURI__ = {
    core: {
      invoke(cmd) {
        if (cmd === 'setup_close') {
          return Promise.resolve(null);
        }
        return new Promise((resolve) => setTimeout(() => resolve(state()), 50));
      },
    },
  };
  window.addEventListener('hashchange', () => location.reload());
})();
