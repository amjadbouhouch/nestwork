// Setup window (S-M6; the Join window's flow is on the main window's Add a
// device page, add.js, since M-R4). The flow lives in Rust (nest_ui::setup::flow);
// this page only shows the View it gets back and sends clicks.
// - Text from Rust goes in with textContent only.
// - One call at a time: every button is off while a call runs (a double click
//   makes one call).
// - The invite code field is cleared as the code is sent, whatever happens next.
// - The admin prompt runs only from the button on the Rayfish step.
'use strict';

(function () {
  const invoke = window.__TAURI__.core.invoke;
  const $ = (id) => document.getElementById(id);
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

  let running = false; // a call from this page is in flight
  let current = null; // the last View
  let tab = null; // the network tab the user picked ('create' | 'join')
  let poll = null;

  function text(id, value) {
    $(id).textContent = value || '';
  }

  function setDisabled(off) {
    for (const el of document.querySelectorAll('button, input, textarea')) {
      el.disabled = off;
    }
  }

  function showBusy(label) {
    $('busy').hidden = !label;
    text('busy-text', label);
  }

  function showMessage(line) {
    $('message').hidden = !line;
    text('message', line ? line.text : '');
    $('message').classList.toggle('error', Boolean(line && line.error));
  }

  function selectTab(which) {
    tab = which;
    const create = which === 'create';
    $('tab-create').setAttribute('aria-selected', String(create));
    $('tab-join').setAttribute('aria-selected', String(!create));
    $('create-form').hidden = !create;
    $('join-form').hidden = create;
  }

  function render(view) {
    current = view;
    document.title = view.title;
    text('title', view.title);
    $('warning').hidden = !view.warning;
    text('warning', view.warning);

    const s = view.screen;
    const section = STEP_SECTION[s.step] || 'checking';
    for (const id of SECTIONS) {
      $(id).hidden = id !== section;
    }
    switch (s.step) {
      case 'rayfish':
        text('rayfish-title', s.title);
        text('rayfish-text', s.text);
        $('rayfish-go').hidden = !s.button;
        text('rayfish-go', s.button);
        break;
      case 'rayfish_app':
        text('app-text', s.text);
        break;
      case 'blocked':
        text('blocked-text', s.text);
        break;
      case 'network':
        selectTab(tab || s.pick);
        if (!$('name').value) {
          $('name').value = s.default_name;
        }
        break;
      case 'engine':
        $('engine-retry').hidden = !s.failed;
        text('engine-text', s.failed
          ? 'The Nestwork engine did not start.'
          : 'Starting the Nestwork engine…');
        break;
      case 'done':
        text('done-text', s.text);
        break;
      default:
        break;
    }

    showBusy(view.busy);
    showMessage(view.message);
    setDisabled(running || Boolean(view.busy));

    // A step started elsewhere (or before a reload) is still running: look
    // again shortly, without changing anything.
    clearTimeout(poll);
    if (view.busy && !running) {
      poll = setTimeout(() => call('setup_view'), 1000);
    }
  }

  async function call(cmd, args, busyLabel) {
    if (running) {
      return;
    }
    running = true;
    clearTimeout(poll);
    setDisabled(true);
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
      failure = typeof e === 'string' ? e : 'Something went wrong.';
    }
    running = false;
    if (view) {
      render(view);
    } else {
      showBusy(null);
      showMessage({ error: true, text: failure });
      setDisabled(Boolean(current && current.busy));
    }
  }

  for (const b of document.querySelectorAll('button.check')) {
    b.addEventListener('click', () => call('setup_check', {}, 'Checking Rayfish…'));
  }
  $('rayfish-go').addEventListener('click', () =>
    call('setup_rayfish', {}, 'Waiting for the administrator password…'));
  $('open-app').addEventListener('click', () => call('setup_open_rayfish', {}, 'Opening Rayfish…'));
  $('engine-retry').addEventListener('click', () =>
    call('setup_engine', {}, 'Starting the Nestwork engine…'));
  $('close').addEventListener('click', () => {
    invoke('setup_close').catch(() => {});
  });
  $('tab-create').addEventListener('click', () => selectTab('create'));
  $('tab-join').addEventListener('click', () => selectTab('join'));

  $('create-form').addEventListener('submit', (ev) => {
    ev.preventDefault();
    call('setup_create', { name: $('name').value.trim() }, 'Creating the network…');
  });

  $('join-form').addEventListener('submit', (ev) => {
    ev.preventDefault();
    if (running) {
      return;
    }
    const field = $('code');
    const code = field.value;
    // Cleared as it is sent: the code does not stay on screen, whatever
    // the answer.
    field.value = '';
    call('setup_join', { code }, 'Joining… (this can take up to 30 seconds)');
  });

  call('setup_check', {}, 'Checking Rayfish…');
})();
