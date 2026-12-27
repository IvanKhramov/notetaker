import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';
import '../src/privacy-gate.js';

const isSending = globalThis[Symbol.for('notetaker.isSending')];
function fixture() {
  const track = { readyState: 'live', enabled: true, muted: false, kind: 'audio', id: 'local' };
  const sender = { track, getParameters: () => ({ encodings: [{ active: true }] }) };
  const pc = { connectionState: 'connected' };
  const transceiver = { currentDirection: 'sendrecv', sender };
  return { track, sender, pc, transceiver, allowed: () => isSending(track, sender, pc, transceiver) };
}

test('all four privacy conditions fail closed independently and on replaced track', () => {
  const cases = [
    f => { f.track.readyState = 'ended'; },
    f => { f.track.enabled = false; },
    f => { f.track.muted = true; },
    f => { f.sender.track = {}; },
    f => { f.sender.getParameters = () => ({}); },
    f => { f.sender.getParameters = () => ({ encodings: [] }); },
    f => { f.sender.getParameters = () => ({ encodings: [{ active: false }] }); },
    f => { f.sender.getParameters = () => { throw new Error(); }; },
    f => { f.pc.connectionState = 'connecting'; },
    f => { f.transceiver.currentDirection = 'recvonly'; },
    f => { f.transceiver.currentDirection = null; },
  ];
  for (const change of cases) {
    const f = fixture();
    assert.equal(f.allowed(), true);
    change(f);
    assert.equal(f.allowed(), false);
  }
  const f = fixture();
  f.sender.getParameters = () => ({ encodings: [{ active: false }, {}] });
  f.transceiver.currentDirection = 'sendonly';
  assert.equal(f.allowed(), true);
});

test('MAIN hook drops muted pending read, closes AudioData and stops only the clone', async () => {
  const f = fixture();
  const events = {}, sent = [];
  let stopped = 0, closed = 0, resolveRead;
  const clone = { stop() { stopped++; } };
  Object.assign(f.track, { clone: () => clone, addEventListener() {}, removeEventListener() {} });
  class Peer {
    connectionState = 'connected';
    getTransceivers() { return [f.transceiver]; }
    addEventListener() {}
  }
  class Processor {
    constructor(options) {
      assert.equal(options.track, clone);
      this.readable = { getReader: () => ({
        read: () => new Promise(resolve => { resolveRead = resolve; }), cancel: async () => {},
      }) };
    }
  }
  const sandbox = {
    location: { origin: 'https://meet.google.com', hostname: 'meet.google.com' },
    RTCPeerConnection: Peer, MediaStreamTrackProcessor: Processor,
    setInterval() {}, clearInterval() {}, addEventListener(type, cb) { events[type] = cb; },
  };
  sandbox.window = sandbox;
  const context = vm.createContext(sandbox);
  for (const file of ['privacy-gate', 'page-hook']) {
    vm.runInContext(readFileSync(new URL('../src/' + file + '.js', import.meta.url), 'utf8'), context);
  }
  new sandbox.RTCPeerConnection();
  const port = { postMessage(m) { sent.push(m); } };
  const source = vm.runInContext('window', context);
  events.message({ source, origin: sandbox.location.origin, data: 'notetaker:connect:2', ports: [port] });
  f.track.enabled = false;
  port.onmessage({ data: 'tracks' });
  assert.equal(resolveRead, undefined);
  f.track.enabled = true;
  port.onmessage({ data: 'tracks' });
  f.track.muted = true;
  resolveRead({ value: { close() { closed++; } }, done: false });
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(closed, 1);
  assert.equal(stopped, 1);
  assert.equal(sent.some(m => m.type === 'frame'), false);
  assert.equal(sent.find(m => m.type === 'end').discard, true);
  assert.equal(f.track.enabled, true);
});
