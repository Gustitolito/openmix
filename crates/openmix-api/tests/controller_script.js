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

async function launch(fixture, language, stored, blocked = false) {
  const [markup, script] = fixture.html.split('<script>');
  const elements = new Map(Array.from(markup.matchAll(/\bid="([^"]+)"/g), ([, id]) => [id, new Element()]));
  const $ = (id) => elements.get(id);
  const translated = Array.from(markup.matchAll(/<[^>]*\bdata-text="([^"]+)"[^>]*>/g), ([tag, key]) => {
    const element = $(tag.match(/\bid="([^"]+)"/)?.[1]) ?? new Element();
    element.dataset.text = key;
    return element;
  });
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
  const document = {
    getElementById: $,
    createElement: () => new Element(),
    documentElement: new Element(),
    addEventListener: () => {},
    querySelectorAll: selector => selector === '[data-text]'
      ? translated.concat($('notice').dataset.text ? [$('notice')] : []) : [],
  };
  let client;
  const sent = [];
  class WebSocket {
    static OPEN = 1;
    readyState = WebSocket.OPEN;
    constructor() { client = this; }
    send(data) { sent.push(JSON.parse(data)); }
    receive(data) { this.onmessage({ data }); }
  }

  const timers = new Map();
  const storage = new Map([[languageKey, stored]]);
  const window = new Element();
  Object.defineProperty(window, 'localStorage', { get() {
    if (blocked) throw new DOMException('Storage disabled', 'SecurityError');
    return { getItem: key => storage.get(key) ?? null, setItem: (key, value) => storage.set(key, value) };
  } });
  let nextTimer = 0;
  const context = vm.createContext({
    document, WebSocket, URL, AbortSignal,
    Option: class extends Element {
      constructor(text, value) {
        super();
        this.textContent = text;
        this.value = value;
      }
    },
    window, navigator: { language }, performance: { now: () => 100 },
    location: new URL('http://localhost/controller'),
    setInterval: () => {},
    setTimeout: (handler, delay) => {
      timers.set(++nextTimer, { handler, delay });
      return nextTimer;
    },
    clearTimeout: (id) => timers.delete(id),
    fetch: async (path) => {
      if (path === '/api/v1/controller/auth-info') return { ok: true, json: async () => ({ auth_required: false, scheme: 'none' }) };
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
      assert.ok(catalog[tag][item.dataset.text], item.dataset.text);
      assert.equal(item.textContent, catalog[tag][item.dataset.text]);
    }
    assert.equal($('replay-cameras').firstElementChild.textContent, catalog[tag].ptzCamera + ' 1');
    assert.equal($('replay-banks').firstElementChild.textContent, catalog[tag].replayBank + ' 1');
    assert.equal($('replay-speeds').firstElementChild.textContent, tag === 'en' ? '0.25x' : '0,25x');
    assert.equal($('outputs').children[1].textContent, catalog[tag].stream);
  };
  return { $, camera, up, context, sent, timers, client, storage, select, checkLanguage, catalog };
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
  assert.equal(deck.children.length, 4);
  deck.children[3].onclick();
  assert.equal(sent.pop().function, 'OverlayInput4');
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
}

test().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
