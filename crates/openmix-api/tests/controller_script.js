'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');

class Element {
  children = [];
  dataset = {};
  attributes = new Map();
  listeners = new Map();
  parent = null;

  get firstElementChild() { return this.children[0] ?? null; }
  get nextElementSibling() {
    const siblings = this.parent.children;
    return siblings[siblings.indexOf(this) + 1] ?? null;
  }

  append(...children) {
    for (const child of children) this.insertBefore(child, null);
  }
  replaceChildren(...children) {
    for (const child of [...this.children]) child.remove();
    this.append(...children);
  }
  insertBefore(child, before) {
    child.remove();
    const index = before === null ? this.children.length : this.children.indexOf(before);
    assert.ok(index >= 0);
    this.children.splice(index, 0, child);
    child.parent = this;
  }
  remove() {
    if (!this.parent) return;
    const siblings = this.parent.children;
    siblings.splice(siblings.indexOf(this), 1);
    this.parent = null;
  }

  setAttribute(name, value) { this.attributes.set(name, String(value)); }
  querySelectorAll() { return []; }
  addEventListener(type, handler) { this.listeners.set(type, handler); }
  dispatch(type, fields = {}) { this.listeners.get(type)({ target: this, ...fields }); }
  setPointerCapture() { throw new DOMException('No active pointer', 'NotFoundError'); }
}

const languageKey = 'openmix_ctrl_lang';
const authKey = 'openmix_ctrl_auth';

async function launch(fixture, language, stored, blocked = false, options = {}) {
  const [markup, script] = fixture.html.split('<script>');
  const elements = new Map(Array.from(markup.matchAll(/\bid="([^"]+)"/g), ([, id]) => [id, new Element()]));
  const $ = (id) => elements.get(id);
  const viewTabs = [];
  const translated = Array.from(markup.matchAll(/<[^>]*\bdata-text="([^"]+)"[^>]*>/g), ([tag, key]) => {
    const element = $(tag.match(/\bid="([^"]+)"/)?.[1]) ?? new Element();
    element.dataset.text = key;
    const view = tag.match(/\bdata-view="([^"]+)"/)?.[1];
    if (view) {
      element.dataset.view = view;
      viewTabs.push(element);
    }
    return element;
  });
  $('views').querySelectorAll = (selector) => selector === 'button' ? viewTabs : [];
  $('controller').dataset.view = 'switcher';
  $('credentials').reset = () => { $('user').value = ''; $('secret').value = ''; };
  $('login').open = false;
  $('login').showModal = () => { $('login').open = true; };
  $('login').close = () => {
    $('login').open = false;
    $('login').listeners.get('close')?.({ target: $('login') });
  };
  const picker = markup.match(/<select id="language"[^>]*>([\s\S]*?)<\/select>/)[1];
  const choices = Array.from(picker.matchAll(/<option value="([^"]+)" lang="\1">[^<]+<\/option>/g), m => m[1]);
  assert.deepEqual(choices, ['en', 'pt-BR', 'es']);
  const select = (tag) => {
    assert.ok(choices.includes(tag));
    $('language').value = tag;
    $('language').onchange();
  };
  $('ptz-speed').value = '0.50';
  const camera = $('ptz-camera');
  camera.add = (option) => camera.append(option);
  camera.replaceChildren = (...options) => {
    Element.prototype.replaceChildren.call(camera, ...options);
    camera.value = options[0]?.value ?? '';
  };
  const up = $('ptz-up');
  up.dataset.hold = 'MoveUp';
  up.setPointerCapture = () => {};
  $('ptz').querySelectorAll = (selector) => selector === '[data-hold]' ? [up] : [];
  const documentListeners = new Map();
  const document = {
    hidden: false,
    getElementById: $,
    createElement: () => new Element(),
    documentElement: new Element(),
    addEventListener: (type, handler) => {
      const list = documentListeners.get(type) ?? [];
      list.push(handler);
      documentListeners.set(type, list);
    },
    dispatch: (type, fields = {}) => {
      for (const handler of documentListeners.get(type) ?? []) handler({ target: document, ...fields });
    },
    querySelectorAll: selector => selector === '[data-text]'
      ? translated.concat($('notice').dataset.text ? [$('notice')] : []) : [],
  };
  let client;
  const sockets = [];
  const sent = [];
  class WebSocket {
    static OPEN = 1;
    static CLOSED = 3;
    readyState = WebSocket.OPEN;
    closed = false;
    constructor(url, protocols) {
      this.url = url;
      this.protocols = protocols;
      client = this;
      sockets.push(this);
    }
    send(data) { sent.push(JSON.parse(data)); }
    receive(data) { this.onmessage({ data }); }
    close() {
      this.readyState = WebSocket.CLOSED;
      this.closed = true;
    }
  }

  const timers = new Map();
  const intervals = [];
  const storage = new Map([[languageKey, stored]]);
  const sessionStore = new Map();
  if (options.sessionAuth !== undefined) sessionStore.set(authKey, options.sessionAuth);
  const window = new Element();
  Object.defineProperty(window, 'localStorage', { get() {
    if (blocked) throw new DOMException('Storage disabled', 'SecurityError');
    return {
      getItem: key => storage.get(key) ?? null,
      setItem: (key, value) => storage.set(key, value),
      removeItem: key => storage.delete(key),
    };
  } });
  Object.defineProperty(window, 'sessionStorage', { get() {
    if (blocked) throw new DOMException('Storage disabled', 'SecurityError');
    return {
      getItem: key => sessionStore.get(key) ?? null,
      setItem: (key, value) => sessionStore.set(key, value),
      removeItem: key => sessionStore.delete(key),
    };
  } });
  let nextTimer = 0;
  const context = vm.createContext({
    document, WebSocket, URL, AbortSignal, TextEncoder, btoa,
    Option: class extends Element {
      constructor(text, value) {
        super();
        this.textContent = text;
        this.value = value;
      }
    },
    window, navigator: { language }, performance: { now: () => 100 },
    location: new URL('http://localhost/controller'),
    setInterval: (handler, delay) => {
      intervals.push({ handler, delay });
      return intervals.length;
    },
    setTimeout: (handler, delay) => {
      timers.set(++nextTimer, { handler, delay });
      return nextTimer;
    },
    clearTimeout: (id) => timers.delete(id),
    fetch: async (path, init) => {
      const custom = await options.onFetch?.(path, init);
      if (custom !== undefined) return custom;
      if (path === '/api/v1/controller/auth-info') {
        return { ok: true, json: async () => (options.auth ?? { auth_required: false, scheme: 'none' }) };
      }
      if (path === '/api/v1/titles/templates') return { ok: true, json: async () => [
        { id: 'builtin://lower-third-clean', text_fields: ['headline', 'subtitle'] }
      ] };
      if (path === '/api/v1/data-sources') return { ok: true, json: async () => ({ sources: [
        { id: 'feed', enabled: true, name: '<live>', health: 'Active', selected_row: 1, row_count: 3 },
        { id: 'disabled', enabled: false }
      ] }) };
      if (path === '/api/v1/outputs/virtual-camera') return { ok: true, json: async () => ({ active: true }) };
      assert.equal(path, '/api/v1/state?meters=true');
      return { ok: true, json: async () => JSON.parse(fixture.refresh) };
    },
  });
  vm.runInContext(script.split('</script>')[0], context, { filename: 'controller.html' });
  await new Promise(setImmediate);
  const catalog = vm.runInContext('labels', context);
  const checkLanguage = (tag) => {
    assert.equal(document.documentElement.lang, tag);
    assert.equal($('language').value, tag);
    assert.ok(catalog[tag].language);
    assert.equal($('language').attributes.get('aria-label'), catalog[tag].language);
    for (const item of translated) {
      const expectedKey = item === $('rundown-cue-remaining-label') &&
        $('rundown-cue-remaining-box').dataset.overtime === 'true'
        ? 'runOvertime' : item.dataset.text;
      assert.ok(catalog[tag][expectedKey], expectedKey);
      assert.equal(item.textContent, catalog[tag][expectedKey]);
    }
    assert.equal($('replay-cameras').firstElementChild.textContent, catalog[tag].ptzCamera + ' 1');
    assert.equal($('replay-banks').firstElementChild.textContent, catalog[tag].replayBank + ' 1');
    assert.equal($('replay-speeds').firstElementChild.textContent, tag === 'en' ? '0.25x' : '0,25x');
    assert.equal($('outputs').children[1].textContent, catalog[tag].stream);
  };
  return {
    $, document, camera, up, context, sent, timers, intervals, viewTabs,
    client, sockets, storage, sessionStore, select, checkLanguage, catalog,
  };
}

async function test() {
  const fixture = JSON.parse(fs.readFileSync(0, 'utf8'));
  for (const [browser, saved, expected] of [
    ['es-MX', 'pt', 'pt-BR'], ['en-US', 'pt-BR', 'pt-BR'], ['pt-PT', 'es', 'es'], ['es', 'en', 'en'],
    ['es-AR', 'invalid', 'es'], ['pt-PT', null, 'pt-BR'], ['de-DE', '__proto__', 'en'],
  ]) {
    const page = await launch(fixture, browser, saved);
    page.checkLanguage(expected);
  }
  const blocked = await launch(fixture, 'es-ES', null, true);
  blocked.checkLanguage('es');
  blocked.select('pt-BR');
  blocked.checkLanguage('pt-BR');
  const { $, camera, up, context, sent, timers, client, storage, select, checkLanguage, catalog } =
    await launch(fixture, 'en-US');
  checkLanguage('en');
  client.onopen();
  assert.deepEqual(sent.shift().streams, ['events', 'tally', 'meters']);
  client.receive(fixture.snapshot);

  assert.equal(vm.runInContext('snapshotTally(studio)', context), fixture.initialTally);
  assert.equal(fixture.initialTally, '11211');
  assert.equal($('duck-toggle').disabled, false);
  assert.equal($('duck-toggle').attributes.get('aria-pressed'), 'false');
  assert.match($('broadcast-lufs').textContent, /-14\.0 LUFS/);
  $('duck-toggle').onclick();
  assert.equal(sent.shift().function, 'ToggleDucking');
  $('loudness-reset').onclick();
  assert.equal(sent.shift().function, 'ResetLoudness');
  $('vertical-toggle').onclick();
  assert.equal(sent.shift().function, 'ToggleDualCanvas');
  $('vertical-safe').value = 'Reels';
  $('vertical-safe').onchange();
  const guide = sent.shift();
  assert.equal(guide.function, 'SetDualCanvasSafeArea');
  assert.equal(guide.params.Value, 'Reels');
  assert.equal($('preview').textContent, 'Preview');
  assert.equal($('program').textContent, 'Camera');
  const cards = $('inputs').children;
  assert.deepEqual(cards.map((card) => card.children[1].textContent), ['Camera', 'Overlay', 'Preview', 'Camera Layer', 'Overlay Layer']);
  assert.deepEqual(cards.map((card) => card.dataset.tally), ['program', 'overlay', 'preview', 'program', 'program']);

  const strips = $('strips').children;
  assert.equal(strips.length, 9);
  const cameraStrip = strips[8];
  assert.equal(cameraStrip.children[0].firstElementChild.textContent, 'Camera');
  const fader = cameraStrip.children[2].firstElementChild;
  assert.equal(fader.type, 'range');
  assert.equal(fader.disabled, false);
  assert.equal(cameraStrip.children[1].left.value, 0.25);

  for (const frame of fixture.events.preview) client.receive(frame);
  assert.equal($('preview').textContent, 'Camera Layer');
  const overlayEvent = fixture.events.overlay.find((frame) => 'OverlayStateChanged' in JSON.parse(frame).event);
  client.receive(overlayEvent);
  assert.equal($('overlays').firstElementChild.dataset.state, 'off');
  assert.equal(cards[4].dataset.tally, 'program');
  client.receive(fixture.tally);
  assert.equal(cards[4].dataset.tally, '');
  for (const frame of fixture.events.overlay) if (frame !== overlayEvent) client.receive(frame);
  for (const frame of fixture.events.output) client.receive(frame);
  assert.equal($('outputs').firstElementChild.attributes.get('aria-pressed'), 'true');
  for (const frame of fixture.events.audio) client.receive(frame);
  assert.equal(Number(fader.value), 61);
  client.receive(fixture.meters);
  assert.equal(cameraStrip.children[1].left.value, 0.75);
  assert.equal(cards[0].children[2].left.value, 0.75);

  // Silence (-120.0 LUFS / -120.0 dBTP) must not trigger false amber alerts.
  const silenceMeters = JSON.parse(fixture.meters);
  silenceMeters.meters.master_loudness = {
    momentary_lufs: -120.0,
    short_term_lufs: -120.0,
    integrated_lufs: -120.0,
    true_peak_dbtp: -120.0,
  };
  client.receive(JSON.stringify(silenceMeters));
  assert.equal($('broadcast-lufs').dataset.alert, 'false');
  assert.equal($('broadcast-peak').dataset.alert, 'false');
  // Active signal outside LUFS tolerance and above True-Peak ceiling triggers alerts.
  const hotMeters = JSON.parse(fixture.meters);
  hotMeters.meters.master_loudness = {
    momentary_lufs: -8.0,
    short_term_lufs: -8.0,
    integrated_lufs: -10.0,
    true_peak_dbtp: -0.2,
  };
  client.receive(JSON.stringify(hotMeters));
  assert.equal($('broadcast-lufs').dataset.alert, 'true');
  assert.equal($('broadcast-peak').dataset.alert, 'true');

  const { snapshot, meters } = JSON.parse(fixture.refresh);
  const { revision } = snapshot;
  const ack = ({ id }) => client.receive(JSON.stringify({ type: 'ack', ok: true, id, revision }));
  const error = ({ id }) => client.receive(JSON.stringify({ type: 'error', id, code: 'CoreConflict', message: 'Command failed' }));
  fader.dispatch('pointerdown', { pointerId: 1, isPrimary: true, button: 0 });
  fader.value = '72.5';
  fader.dispatch('input');
  fader.dispatch('pointerup', { pointerId: 1 });
  fader.dispatch('change');
  assert.equal(sent.length, 2);
  for (const command of sent) {
    assert.equal(command.function, 'SetVolume');
    assert.deepEqual(command.params, { Input: snapshot.inputs[0].id, Value: 72.5 });
    ack(command);
  }
  assert.equal(Number(fader.value), 72.5);

  const cut = () => { $('cut').onclick(); return sent.pop(); };
  const older = cut();
  error(cut());
  ack(older);
  assert.equal($('notice').textContent, catalog.en.errConflict);
  for (const language of ['es', 'pt-BR', 'en']) {
    select(language);
    assert.equal($('notice').textContent, catalog[language].errConflict);
    assert.equal($('error-message').textContent, 'Command failed');
    assert.equal($('error-details').hidden, false);
  }
  ack(cut());
  assert.equal($('notice').hidden, true);
  assert.equal($('error-details').hidden, true);
  assert.equal($('error-message').textContent, '');
  client.receive(JSON.stringify({ type: 'error', id: cut().id, code: 'Unknown', message: '<b>diagnostic</b>' }));
  assert.equal($('notice').textContent, catalog.en.errCommand);
  assert.equal($('error-message').textContent, '<b>diagnostic</b>');
  error(cut());
  const scheduledRefresh = () => [...timers.values()].find(({ delay }) => delay === 100);
  assert.equal(scheduledRefresh(), undefined);
  for (const frame of fixture.events.capability) client.receive(frame);
  const refresh = scheduledRefresh();
  assert.ok(refresh, 'InputAudioChanged without a strip schedules a refresh');
  assert.equal(strips.length, 9);
  await refresh.handler();
  assert.equal(strips.length, 10);
  assert.equal(strips[9].children[0].firstElementChild.textContent, 'Camera Layer');
  assert.equal($('notice').hidden, true);

  snapshot.inputs[0].ptz = { enabled: true };
  client.receive(JSON.stringify({ type: 'snapshot', revision, snapshot, meters }));
  await new Promise(setImmediate);
  assert.equal(camera.value, snapshot.inputs[0].id);
  assert.equal($('ptz-presets').children.length, 16);
  $('ptz-speed').value = '0.45';
  for (const event of ['pointerup', 'pointercancel']) {
    up.dispatch('pointerdown', { pointerId: 3, button: 0 });
    const move = sent.pop();
    assert.equal(move.function, 'PTZMoveUp');
    assert.deepEqual(move.params, { Input: camera.value, Value: '0.45' });
    up.dispatch(event, { pointerId: 3 });
    const stop = sent.pop();
    assert.equal(stop.function, 'PTZStop');
    assert.deepEqual(stop.params, { Input: camera.value });
  }
  assert.equal($('virtual-cam').attributes.get('aria-pressed'), 'true');
  $('virtual-cam').onclick();
  assert.equal(sent.pop().function, 'ToggleVirtualCamera');

  const title = snapshot.inputs[0];
  title.source = { kind: 'title', template_path: 'builtin://lower-third-clean' };
  title.dynamic_fields.text = { headline: '<script>literal</script>' };
  client.receive(JSON.stringify({ type: 'snapshot', revision, snapshot, meters }));
  await new Promise(setImmediate);
  const [heading, fields, deck] = $('title-list').firstElementChild.children;
  assert.equal(fields.children.length, 2);
  const editor = fields.firstElementChild.firstElementChild.firstElementChild;
  assert.equal(editor.value, '<script>literal</script>');
  editor.value = 'Live draft';
  editor.oninput();
  client.receive(JSON.stringify({ type: 'snapshot', revision, snapshot, meters }));
  assert.equal(editor.value, 'Live draft');
  editor.onkeydown({ key: 'Enter', preventDefault() {} });
  const edit = sent.pop();
  assert.equal(edit.function, 'SetText');
  assert.deepEqual(edit.params, { Input: title.id, SelectedName: 'headline', Value: 'Live draft' });
  ack(edit);
  heading.children[1].onclick();
  assert.equal(sent.pop().function, 'TitlePlayIntro');
  heading.children[2].onclick();
  assert.equal(sent.pop().function, 'TitlePlayOutro');
  assert.equal(deck.children.length, 8);
  deck.children[7].onclick();
  assert.equal(sent.pop().function, 'OverlayInput8');
  assert.equal($('overlays').children.length, 8);
  const stingers = $('stingers').children;
  assert.equal(stingers.length, 8);
  for (const [index, control] of stingers.entries()) {
    assert.equal(control.textContent, 'Stinger ' + (index + 1));
    assert.equal(control.disabled, false);
    control.onclick();
    assert.equal(sent.pop().function, 'Stinger' + (index + 1));
  }
  assert.equal($('data-sources').children.length, 1);
  const [source, stepper] = $('data-sources').firstElementChild.children;
  assert.equal(source.firstElementChild.textContent, '<live>');
  assert.equal(source.children[1].textContent, 'Active');
  assert.equal(stepper.children[1].textContent, 'Row 2/3');
  for (const [i, name] of [[0, 'DataSourcePreviousRow'], [2, 'DataSourceNextRow'], [3, 'DataSourceRefresh']]) {
    stepper.children[i].onclick();
    const command = sent.pop();
    assert.equal(command.function, name);
    assert.equal(command.params.Value, 'feed');
  }
  select('pt-BR');
  checkLanguage('pt-BR');
  assert.equal(storage.get(languageKey), 'pt-BR');
  assert.equal($('ptz-speed-value').value, '0,45');
  assert.equal($('ptz-speed').value, '0.45');
  assert.match(fader.attributes.get('aria-valuetext'), /,\d dB$/);
  assert.equal($('transitions').firstElementChild.children[1].textContent, catalog['pt-BR'].effectFade + ' · 500 ms');
  assert.equal(stepper.children[1].textContent, 'Linha 2/3');
  assert.equal(heading.children[1].textContent, 'Entrada');

  const replay = snapshot.replay;
  replay.recording = true;
  replay.selected_bank = 2;
  replay.selected_channel = 'b';
  replay.pending_mark_in_ms = 5000;
  replay.runtime.buffer_start_ms = 1000;
  replay.runtime.rolling_start_ms = 301000;
  replay.runtime.buffer_end_ms = 361000;
  Object.assign(replay.channels[1], { active_camera: 1, speed: .5, playing: true });
  replay.events = [
    { id: 'other-bank', bank: 0, name: 'Other', mark_in_ms: 2000, mark_out_ms: 3000 },
    { id: 'highlight', bank: 2, name: '<b>Highlight</b>', mark_in_ms: 2000, mark_out_ms: 5000 },
  ];
  client.receive(JSON.stringify({
    type: 'event', event: 'ReplayStateChanged', revision: revision + 1,
    replay_revision: revision + 1, replay,
  }));
  assert.equal($('replay-buffer').textContent, '60,0 s');
  assert.equal($('replay-record').attributes.get('aria-pressed'), 'true');
  assert.equal($('replay-mark-out').disabled, false);
  assert.equal($('replay-play').attributes.get('aria-pressed'), 'true');
  assert.equal($('replay-cameras').children[1].attributes.get('aria-pressed'), 'true');
  assert.equal($('replay-speeds').children[1].attributes.get('aria-pressed'), 'true');
  assert.equal($('replay-banks').children[2].attributes.get('aria-pressed'), 'true');
  assert.equal($('replay-events').children.length, 1);
  const [name, duration, play, air] = $('replay-events').firstElementChild.children;
  assert.equal(name.textContent, '<b>Highlight</b>');
  assert.equal(duration.textContent, '3,0 s');
  assert.equal(play.textContent, 'Reproduzir');
  assert.equal(air.textContent, 'NO AR');
  for (const [control, action, value] of [
    [$('replay-record'), 'ReplayToggleRecording'],
    [$('replay-mark-5'), 'ReplayMarkInOut', 5],
    [$('replay-mark-10'), 'ReplayMarkInOut', 10],
    [$('replay-mark-20'), 'ReplayMarkInOut', 20],
    [$('replay-mark-in'), 'ReplayMarkIn'],
    [$('replay-mark-out'), 'ReplayMarkOut'],
    [$('replay-mark-cancel'), 'ReplayMarkCancel'],
    [$('replay-cameras').children[3], 'ReplaySelectCamera', 4],
    [$('replay-speeds').children[2], 'ReplaySetSpeed', .75],
    [$('replay-play'), 'ReplayPlayPause'],
    [$('replay-live'), 'ReplayLive'],
    [$('replay-last'), 'ReplayPlayLastEventToOutput'],
    [$('replay-bank-air'), 'ReplayPlayAllEventsToOutput'],
    [$('replay-return'), 'ReplayReturnToLive'],
    [$('replay-banks').children[7], 'ReplaySelectBank', 8],
  ]) {
    control.onclick();
    const command = sent.pop();
    assert.equal(command.function, action);
    assert.equal(command.params.Value, value);
  }
  for (const [control, toAir] of [[play, false], [air, true]]) {
    control.onclick();
    const command = sent.pop();
    assert.equal(command.type, 'command');
    assert.deepEqual(command.command.ReplayPlayEvent, {
      channel: 'b', event_id: 'highlight', to_air: toAir,
    });
  }
  select('es');
  checkLanguage('es');
  assert.equal(storage.get(languageKey), 'es');
  assert.equal($('language').attributes.get('aria-label'), 'Idioma');
  assert.equal($('replay-buffer').textContent, '60,0 s');
  assert.equal(play.textContent, catalog.es.replayPlay);
  assert.equal(name.textContent, '<b>Highlight</b>');
  assert.equal(source.firstElementChild.textContent, '<live>');
  assert.equal($('program').textContent, 'Camera');
  assert.equal($('transitions').firstElementChild.children[1].textContent, catalog.es.effectFade + ' · 500 ms');
  assert.equal($('outputs').firstElementChild.attributes.get('aria-label'), catalog.es.record);
  assert.equal(fader.attributes.get('aria-label'), 'Camera · ' + catalog.es.level);
  $('replay-speeds').firstElementChild.onclick();
  const speed = sent.pop();
  assert.equal(speed.function, 'ReplaySetSpeed');
  assert.deepEqual(speed.params, { Value: 0.25 });
  select('en');
  checkLanguage('en');
  assert.equal(storage.get(languageKey), 'en');
  assert.equal($('ptz-speed-value').value, '0.45');
  assert.match(fader.attributes.get('aria-valuetext'), /\.\d dB$/);
  assert.equal(play.textContent, 'Play');
  assert.equal(air.textContent, 'AIR');

  await testRundown(fixture);
}

function cueParts(card) {
  const [main, arm] = card.children;
  const [head, meta, notes] = main.children;
  const [index, title, badges] = head.children;
  const [liveBadge, nextBadge, skippedBadge, faultBadge] = badges.children;
  const [duration, action, advance] = meta.children;
  return { index, title, liveBadge, nextBadge, skippedBadge, faultBadge, duration, action, advance, notes, arm };
}

function deferred() {
  let resolve;
  const promise = new Promise((res) => { resolve = res; });
  return { promise, resolve };
}

async function testRundown(fixture) {
  const rd = fixture.rundown;
  const [openingId, cameraId, skippedId, brokenId] = rd.cueIds;
  let refreshBody = rd.runningRefresh;
  const rundownQueue = [];
  let rundownFetches = 0;
  let stateFetches = 0;
  const page = await launch(fixture, 'en-US', null, false, {
    onFetch: async (path) => {
      if (path === '/api/v1/rundown') {
        rundownFetches += 1;
        const next = rundownQueue.shift();
        assert.ok(next, 'unexpected /api/v1/rundown fetch');
        return typeof next === 'function' ? next() : { ok: true, json: async () => next };
      }
      if (path === '/api/v1/state?meters=true') {
        stateFetches += 1;
        return { ok: true, json: async () => JSON.parse(refreshBody) };
      }
      return undefined;
    },
  });
  const { $, document, sockets, sent, timers, intervals, viewTabs, select, checkLanguage, catalog } = page;
  const currentSocket = () => sockets.at(-1);
  const popTimer = (delay) => {
    for (const [id, timer] of timers) {
      if (timer.delay === delay) {
        timers.delete(id);
        return timer;
      }
    }
    return undefined;
  };
  const rundownPoll = intervals.find(({ delay }) => delay === 500);
  assert.ok(rundownPoll);
  const rundownTab = viewTabs.find((tab) => tab.dataset.view === 'rundown');
  assert.ok(rundownTab);
  const controlIds = ['rundown-go', 'rundown-hold', 'rundown-skip', 'rundown-auto', 'rundown-stop'];

  currentSocket().onopen();
  sent.shift();
  currentSocket().receive(fixture.snapshot);

  // Empty default rundown state.
  assert.equal($('rundown-name').hidden, true);
  assert.equal($('rundown-status').dataset.state, 'idle');
  assert.equal($('rundown-status').textContent, catalog.en.runIdle);
  assert.equal($('rundown-fault').hidden, true);
  assert.equal($('rundown-go').disabled, true);
  assert.equal($('rundown-hold').disabled, true);
  assert.equal($('rundown-skip').disabled, true);
  assert.equal($('rundown-auto').disabled, false);
  assert.equal($('rundown-stop').disabled, true);
  assert.equal($('rundown-cues').children.length, 0);
  assert.equal($('rundown-empty').hidden, false);
  assert.equal($('rundown-cue-planned').textContent, '—');
  assert.equal($('rundown-cue-elapsed').textContent, '00:00');
  assert.equal($('rundown-cue-remaining').textContent, '—');
  assert.equal($('rundown-show-planned').textContent, '00:00');
  assert.equal($('rundown-show-elapsed').textContent, '00:00');
  assert.equal($('rundown-show-variance').textContent, '00:00');
  assert.equal($('rundown-show-variance-box').dataset.variance, 'even');

  // Real serialized idle rundown with 4 cues (HTML-like text, skipped cue, missing-input fault).
  currentSocket().receive(rd.idle);
  assert.equal($('rundown-name').hidden, false);
  assert.equal($('rundown-name').textContent, '<b>Evening Show</b>');
  assert.equal($('rundown-status').dataset.state, 'idle');
  assert.equal($('rundown-empty').hidden, true);
  assert.equal($('rundown-go').disabled, false);
  assert.equal($('rundown-skip').disabled, false);
  assert.equal($('rundown-hold').disabled, true);
  assert.equal($('rundown-stop').disabled, true);
  assert.equal($('rundown-auto').disabled, false);
  assert.equal($('rundown-auto').attributes.get('aria-pressed'), 'false');
  assert.equal($('rundown-show-planned').textContent, '01:15');
  assert.equal($('rundown-show-elapsed').textContent, '00:00');
  assert.equal($('rundown-show-variance').textContent, '00:00');
  assert.equal($('rundown-cues').children.length, 4);

  const [c0, c1, c2, c3] = $('rundown-cues').children.map(cueParts);
  assert.equal($('rundown-cues').children[0].dataset.cueId, openingId);
  assert.equal($('rundown-cues').children[0].dataset.live, 'false');
  assert.equal($('rundown-cues').children[0].dataset.next, 'true');
  assert.equal(c0.index.textContent, '#1');
  assert.equal(c0.title.textContent, 'Opening <Live>');
  assert.equal(c0.title.title, 'Opening <Live>');
  assert.equal(c0.notes.hidden, false);
  assert.equal(c0.notes.textContent, 'Cue <b>host</b>\nReady');
  assert.equal(c0.liveBadge.hidden, true);
  assert.equal(c0.nextBadge.hidden, false);
  assert.equal(c0.duration.textContent, '00:30');
  assert.equal(c0.action.textContent, catalog.en.runMarker);
  assert.equal(c0.advance.textContent, catalog.en.runAtTime);
  assert.equal(c0.arm.disabled, false);
  assert.equal(c0.arm.attributes.get('aria-pressed'), 'true');

  assert.equal(c1.index.textContent, '#2');
  assert.equal(c1.title.textContent, 'Main Cam');
  assert.equal(c1.notes.hidden, true);
  assert.equal(c1.duration.textContent, '00:45');
  assert.equal(c1.action.textContent, catalog.en.runSwitch + ' · Camera');
  assert.equal(c1.advance.textContent, catalog.en.runAtEnd);
  assert.equal(c1.arm.disabled, false);
  assert.equal(c1.arm.attributes.get('aria-pressed'), 'false');

  assert.equal($('rundown-cues').children[2].dataset.skipped, 'true');
  assert.equal(c2.skippedBadge.hidden, false);
  assert.equal(c2.duration.textContent, '00:15');
  assert.equal(c2.action.textContent, catalog.en.runOverlay + ' · Overlay');
  assert.equal(c2.advance.textContent, catalog.en.runManual);
  assert.equal(c2.arm.disabled, true);

  assert.equal($('rundown-cues').children[3].dataset.fault, 'true');
  assert.equal(c3.faultBadge.hidden, false);
  assert.equal(c3.duration.textContent, '—');
  assert.equal(c3.action.textContent, catalog.en.runMedia);
  assert.equal(c3.advance.textContent, catalog.en.runManual);
  assert.equal(c3.arm.disabled, false);

  // Command error does not schedule a refresh and shows localized notice.
  $('rundown-go').onclick();
  const goCmd = sent.pop();
  assert.equal(goCmd.function, 'RundownGo');
  assert.deepEqual(goCmd.params, {});
  currentSocket().receive(JSON.stringify({
    type: 'error', id: goCmd.id, code: 'CoreConflict', message: 'Rundown busy',
  }));
  assert.equal(popTimer(100), undefined);
  assert.equal($('notice').textContent, catalog.en.errConflict);
  assert.equal($('error-message').textContent, 'Rundown busy');

  // Real WS Rundown* events schedule a refresh and populate active running state.
  for (const frame of rd.goEvents) currentSocket().receive(frame);
  const goRefresh = popTimer(100);
  assert.ok(goRefresh, 'Rundown event without inline payload schedules refresh');
  await goRefresh.handler();
  assert.equal(stateFetches, 1);
  assert.equal($('notice').hidden, true);
  assert.equal($('rundown-status').dataset.state, 'running');
  assert.equal($('rundown-status').textContent, catalog.en.runRunning);
  assert.equal($('rundown-hold').disabled, false);
  assert.equal($('rundown-stop').disabled, false);
  assert.equal($('rundown-cues').children[0].dataset.live, 'true');
  assert.equal($('rundown-cues').children[1].dataset.next, 'true');
  assert.equal($('rundown-cue-planned').textContent, '00:30');
  assert.equal($('rundown-cue-elapsed').textContent, '00:05');
  assert.equal($('rundown-cue-remaining').textContent, '00:25');
  assert.equal($('rundown-cue-remaining-box').dataset.overtime, 'false');
  assert.equal($('rundown-show-elapsed').textContent, '00:05');
  assert.equal($('rundown-show-variance').textContent, '00:00');

  // All operator rundown controls send exact function names and parameters.
  for (const [control, fnName, params] of [
    [$('rundown-hold'), 'RundownHold', {}],
    [$('rundown-skip'), 'RundownSkip', {}],
    [$('rundown-auto'), 'RundownAutoAdvance', {}],
    [$('rundown-stop'), 'RundownStop', {}],
    [cueParts($('rundown-cues').children[3]).arm, 'RundownSelectNext', { Value: brokenId }],
  ]) {
    control.onclick();
    const cmd = sent.pop();
    assert.equal(cmd.function, fnName);
    assert.deepEqual(cmd.params, params);
    currentSocket().receive(JSON.stringify({ type: 'ack', ok: true, id: cmd.id, revision: 1 }));
    const refreshTimer = popTimer(100);
    assert.ok(refreshTimer, fnName + ' ack schedules refresh');
    const previousFetches = stateFetches;
    await refreshTimer.handler();
    assert.equal(stateFetches, previousFetches + 1);
  }

  // Polling is suppressed off-tab and while document.hidden; tab switch & visibility resume poll.
  rundownPoll.handler();
  await new Promise(setImmediate);
  assert.equal(rundownFetches, 0);

  rundownQueue.push(structuredClone(rd.under));
  rundownTab.onclick();
  await new Promise(setImmediate);
  assert.equal($('controller').dataset.view, 'rundown');
  assert.equal(rundownTab.attributes.get('aria-pressed'), 'true');
  for (const tab of viewTabs) {
    if (tab !== rundownTab) assert.equal(tab.attributes.get('aria-pressed'), 'false');
  }
  assert.equal(rundownFetches, 1);
  assert.equal($('rundown-cues').children[1].dataset.live, 'true');
  assert.equal($('rundown-cues').children[3].dataset.next, 'true');
  assert.equal($('rundown-cue-planned').textContent, '00:45');
  assert.equal($('rundown-cue-elapsed').textContent, '00:05');
  assert.equal($('rundown-cue-remaining').textContent, '00:40');
  assert.equal($('rundown-show-elapsed').textContent, '00:25');
  assert.equal($('rundown-show-variance-box').dataset.variance, 'under');
  assert.equal($('rundown-show-variance').textContent, '-00:10');

  document.hidden = true;
  rundownPoll.handler();
  await new Promise(setImmediate);
  assert.equal(rundownFetches, 1);
  document.hidden = false;
  rundownQueue.push({
    ...structuredClone(rd.under),
    cue_elapsed_ms: 10_000,
    cue_remaining_ms: 35_000,
    show_elapsed_ms: 30_000,
  });
  document.dispatch('visibilitychange');
  await new Promise(setImmediate);
  assert.equal(rundownFetches, 2);
  assert.equal($('rundown-cue-elapsed').textContent, '00:10');
  assert.equal($('rundown-cue-remaining').textContent, '00:35');
  assert.equal($('rundown-show-elapsed').textContent, '00:30');

  // In-flight deduplication and stale poll barrier guard.
  const stalePoll = deferred();
  rundownQueue.push(() => stalePoll.promise);
  rundownPoll.handler();
  rundownPoll.handler();
  assert.equal(rundownFetches, 3);
  $('rundown-hold').onclick();
  sent.pop();
  stalePoll.resolve({
    ok: true,
    json: async () => ({ ...structuredClone(rd.under), cue_elapsed_ms: 99_000 }),
  });
  await new Promise(setImmediate);
  assert.equal($('rundown-cue-elapsed').textContent, '00:10');

  // Malformed poll response is ignored cleanly.
  rundownQueue.push({ unexpected: true });
  rundownPoll.handler();
  await new Promise(setImmediate);
  assert.equal(rundownFetches, 4);
  assert.equal($('rundown-cue-elapsed').textContent, '00:10');

  // Inline WS rundown payload updates immediately (no refresh) + stale snapshot revision guard.
  const heldFault = structuredClone(rd.heldFault);
  heldFault.fault.detail = '<b>missing input</b> · ' + heldFault.fault.detail;
  const faultEventKind = JSON.parse(rd.faultEvents[0]).event;
  currentSocket().receive(JSON.stringify({
    type: 'event',
    event: faultEventKind,
    revision: rd.heldFaultRevision,
    rundown_revision: rd.heldFaultRevision + 5,
    rundown: heldFault,
  }));
  assert.equal(popTimer(100), undefined);
  assert.equal($('rundown-status').dataset.state, 'held');
  assert.equal($('rundown-status').textContent, catalog.en.runHeld);
  assert.equal($('rundown-hold').textContent, catalog.en.runResume);
  assert.equal($('rundown-hold').attributes.get('aria-pressed'), 'true');
  assert.equal($('rundown-auto').attributes.get('aria-pressed'), 'true');
  assert.equal($('rundown-fault').hidden, false);
  assert.equal($('rundown-fault').textContent, catalog.en.runFault + ' · ' + heldFault.fault.detail);
  assert.equal($('rundown-cue-planned').textContent, '00:30');
  assert.equal($('rundown-cue-elapsed').textContent, '00:42');
  assert.equal($('rundown-cue-remaining-box').dataset.overtime, 'true');
  assert.equal($('rundown-cue-remaining-label').textContent, catalog.en.runOvertime);
  assert.equal($('rundown-cue-remaining').textContent, '+00:12');
  assert.equal($('rundown-show-elapsed').textContent, '01:59');
  assert.equal($('rundown-show-variance-box').dataset.variance, 'over');
  assert.equal($('rundown-show-variance').textContent, '+00:14');

  const staleSnap = JSON.parse(rd.idle);
  staleSnap.revision = rd.heldFaultRevision + 1;
  staleSnap.snapshot.revision = rd.heldFaultRevision + 1;
  currentSocket().receive(JSON.stringify(staleSnap));
  assert.equal($('rundown-status').dataset.state, 'held');
  assert.equal($('rundown-cue-remaining').textContent, '+00:12');

  // Language switching (pt-BR, es, en) translates all rundown UI and preserves user text without sending commands.
  const sentBeforeLang = sent.length;
  for (const tag of ['pt-BR', 'es', 'en']) {
    select(tag);
    checkLanguage(tag);
    assert.equal($('rundown-status').textContent, catalog[tag].runHeld);
    assert.equal($('rundown-hold').textContent, catalog[tag].runResume);
    assert.equal($('rundown-fault').textContent, catalog[tag].runFault + ' · ' + heldFault.fault.detail);
    assert.equal($('rundown-name').textContent, '<b>Evening Show</b>');
    const cards = $('rundown-cues').children.map(cueParts);
    assert.equal(cards[0].title.textContent, 'Opening <Live>');
    assert.equal(cards[0].notes.textContent, 'Cue <b>host</b>\nReady');
    assert.equal(cards[0].liveBadge.textContent, catalog[tag].runLive);
    assert.equal(cards[0].action.textContent, catalog[tag].runMarker);
    assert.equal(cards[0].advance.textContent, catalog[tag].runAtTime);
    assert.equal(cards[0].arm.textContent, catalog[tag].runArm);
    assert.equal(cards[0].arm.attributes.get('aria-label'), catalog[tag].runArm + ' · #1 Opening <Live>');
    assert.equal(cards[1].action.textContent, catalog[tag].runSwitch + ' · Camera');
    assert.equal(cards[1].advance.textContent, catalog[tag].runAtEnd);
    assert.equal(cards[2].skippedBadge.textContent, catalog[tag].runSkipped);
    assert.equal(cards[2].action.textContent, catalog[tag].runOverlay + ' · Overlay');
    assert.equal(cards[2].advance.textContent, catalog[tag].runManual);
    assert.equal(cards[3].nextBadge.textContent, catalog[tag].runNext);
    assert.equal(cards[3].faultBadge.textContent, catalog[tag].runFault);
    assert.equal(cards[3].action.textContent, catalog[tag].runMedia);
  }
  assert.equal(sent.length, sentBeforeLang);

  // Untimed cue + HH:MM:SS (>= 1h) formatting + end-of-show (no next cue).
  rundownQueue.push({
    ...structuredClone(rd.under),
    status: 'running',
    active_cue_id: brokenId,
    next_cue_id: null,
    cue_planned_ms: 0,
    cue_elapsed_ms: 3_665_000,
    cue_remaining_ms: null,
    show_planned_total_ms: 3_660_000,
    show_elapsed_ms: 3_665_000,
    show_variance_ms: -3_665_000,
    fault: null,
  });
  rundownPoll.handler();
  await new Promise(setImmediate);
  assert.equal($('rundown-cue-planned').textContent, '—');
  assert.equal($('rundown-cue-elapsed').textContent, '01:01:05');
  assert.equal($('rundown-cue-remaining-box').dataset.overtime, 'false');
  assert.equal($('rundown-cue-remaining-label').textContent, catalog.en.runRemaining);
  assert.equal($('rundown-cue-remaining').textContent, '—');
  assert.equal($('rundown-show-planned').textContent, '01:01:00');
  assert.equal($('rundown-show-elapsed').textContent, '01:01:05');
  assert.equal($('rundown-show-variance-box').dataset.variance, 'under');
  assert.equal($('rundown-show-variance').textContent, '-01:01:05');
  assert.equal($('rundown-go').disabled, true);
  assert.equal($('rundown-skip').disabled, true);
  assert.equal($('rundown-hold').disabled, false);
  assert.equal($('rundown-stop').disabled, false);
  select('es');
  checkLanguage('es');
  select('en');
  checkLanguage('en');

  // Lockout 1: socket disconnect disables all rundown controls & cue arming and drops in-flight poll.
  rundownQueue.push(structuredClone(heldFault));
  rundownPoll.handler();
  await new Promise(setImmediate);
  assert.equal($('rundown-go').disabled, false);

  const preClosePoll = deferred();
  rundownQueue.push(() => preClosePoll.promise);
  rundownPoll.handler();
  const fetchesBeforeClose = rundownFetches;
  currentSocket().onclose();
  assert.equal($('connection').dataset.state, 'retry');
  for (const id of controlIds) assert.equal($(id).disabled, true, id + ' disabled on disconnect');
  for (const card of $('rundown-cues').children) {
    assert.equal(cueParts(card).arm.disabled, true);
  }
  const sentBeforeDisconnectClicks = sent.length;
  for (const id of controlIds) $(id).onclick();
  cueParts($('rundown-cues').children[0]).arm.onclick();
  assert.equal(sent.length, sentBeforeDisconnectClicks);
  rundownPoll.handler();
  assert.equal(rundownFetches, fetchesBeforeClose);
  preClosePoll.resolve({
    ok: true,
    json: async () => ({ ...structuredClone(rd.under), cue_elapsed_ms: 88_000 }),
  });
  await new Promise(setImmediate);
  assert.equal($('rundown-cue-elapsed').textContent, '00:42');

  // Reconnect restores controls cleanly.
  const retryTimer = popTimer(500);
  assert.ok(retryTimer);
  await retryTimer.handler();
  await new Promise(setImmediate);
  assert.equal(sockets.length, 2);
  currentSocket().onopen();
  sent.shift();
  currentSocket().receive(rd.runningSnapshot);
  assert.equal($('connection').dataset.state, 'live');
  assert.equal($('rundown-go').disabled, false);
  assert.equal($('rundown-hold').disabled, false);

  // Lockout 2: explicit Lock clears cues/timers, disables controls, and drops in-flight poll.
  const preLockPoll = deferred();
  rundownQueue.push(() => preLockPoll.promise);
  rundownPoll.handler();
  const fetchesBeforeLock = rundownFetches;
  $('lock').onclick();
  assert.equal($('connection').dataset.state, 'offline');
  assert.equal($('lock').textContent, catalog.en.connect);
  assert.equal($('rundown-cues').children.length, 0);
  assert.equal($('rundown-name').hidden, true);
  assert.equal($('rundown-fault').hidden, true);
  assert.equal($('rundown-empty').hidden, true);
  assert.equal($('rundown-status').dataset.state, 'idle');
  assert.equal($('rundown-status').textContent, catalog.en.runIdle);
  for (const id of controlIds) assert.equal($(id).disabled, true, id + ' disabled when locked');
  assert.equal($('rundown-hold').attributes.get('aria-pressed'), 'false');
  assert.equal($('rundown-auto').attributes.get('aria-pressed'), 'false');
  assert.equal($('rundown-cue-planned').textContent, '—');
  assert.equal($('rundown-cue-elapsed').textContent, '00:00');
  assert.equal($('rundown-cue-remaining').textContent, '—');
  assert.equal($('rundown-cue-remaining-box').dataset.overtime, 'false');
  assert.equal($('rundown-show-planned').textContent, '00:00');
  assert.equal($('rundown-show-elapsed').textContent, '00:00');
  assert.equal($('rundown-show-variance').textContent, '00:00');
  assert.equal($('rundown-show-variance-box').dataset.variance, 'even');
  const sentWhileLocked = sent.length;
  for (const id of controlIds) $(id).onclick();
  assert.equal(sent.length, sentWhileLocked);
  rundownPoll.handler();
  assert.equal(rundownFetches, fetchesBeforeLock);
  preLockPoll.resolve({ ok: true, json: async () => structuredClone(rd.under) });
  await new Promise(setImmediate);
  assert.equal($('rundown-cues').children.length, 0);
  assert.equal($('rundown-go').disabled, true);

  // Re-unlocking without auth reconnects and accepts fresh rundown snapshot.
  $('lock').onclick();
  await new Promise(setImmediate);
  assert.equal(sockets.length, 3);
  currentSocket().onopen();
  sent.shift();
  currentSocket().receive(rd.runningSnapshot);
  assert.equal($('rundown-cues').children.length, 4);
  assert.equal($('rundown-go').disabled, false);

  // Lockout 3: bearer auth lockout clears sessionStorage, opens login modal, and handles 401 denial.
  let ticketCalls = 0;
  const authed = await launch(fixture, 'en-US', null, false, {
    auth: { auth_required: true, scheme: 'bearer' },
    sessionAuth: 'Bearer show-secret',
    onFetch: async (path) => {
      if (path === '/api/v1/ws-ticket') {
        ticketCalls += 1;
        if (ticketCalls === 1) return { ok: true, status: 200, json: async () => ({ ticket: 'tok1' }) };
        return { ok: false, status: 401 };
      }
      return undefined;
    },
  });
  assert.equal(authed.sockets.length, 1);
  assert.deepEqual(structuredClone(authed.sockets[0].protocols), ['openmix-v1', 'openmix-ticket.tok1']);
  authed.sockets[0].onopen();
  authed.sockets[0].receive(rd.runningSnapshot);
  assert.equal(authed.$('rundown-go').disabled, false);
  assert.equal(authed.$('rundown-cues').children.length, 4);

  authed.$('lock').onclick();
  assert.equal(authed.sessionStore.has(authKey), false);
  assert.equal(authed.$('rundown-cues').children.length, 0);
  for (const id of controlIds) assert.equal(authed.$(id).disabled, true);
  authed.$('lock').onclick();
  assert.equal(authed.$('login').open, true);
  assert.equal(authed.sockets.length, 1);

  authed.$('secret').value = 'expired-token';
  authed.$('credentials').onsubmit({ preventDefault() {} });
  await new Promise(setImmediate);
  assert.equal(ticketCalls, 2);
  assert.equal(authed.$('login').open, true);
  assert.equal(authed.$('login-error').hidden, false);
  assert.equal(authed.$('login-error').textContent, authed.catalog.en.denied);
  assert.equal(authed.sessionStore.has(authKey), false);
  assert.equal(authed.$('rundown-cues').children.length, 0);
  assert.equal(authed.$('rundown-go').disabled, true);
}

test().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
