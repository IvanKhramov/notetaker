import test from 'node:test';
import assert from 'node:assert/strict';
import { absoluteTime, medianDelayMs, SlotGraph, SpeakerGuard, Ktalk } from '../src/attribution.js';

test('half-open ownership slots, source precedence and changes on a reused track', () => {
  const graph = new SlotGraph();
  const order = ['dom', 'single-remote', 'jingle', 'bridge', 'mic'];
  order.forEach((source, i) => graph.set('r', source, source, 10 * (i + 1), 100));
  assert.equal(graph.owner('r', 9).source, 'unknown');
  order.forEach((source, i) => assert.equal(graph.owner('r', 10 * (i + 1)).source, source));
  assert.equal(graph.owner('r', 10).speaker, 'dom (?)');
  graph.set('r', 'bridge', 'new', 45, 120);
  assert.equal(graph.owner('r', 44).speaker, 'bridge');
  assert.equal(graph.owner('r', 45).speaker, 'new');
  assert.equal(graph.owner('r', 100).speaker, 'new');
  assert.equal(graph.owner('r', 120).source, 'unknown');
  graph.set('share-screen', 'mic', 'Alice', 0);
  assert.equal(graph.owner('share-screen', 1).source, 'unknown');
});

test('median jitter delay in ms excludes invalid counters and compensates absolute word time', () => {
  const values = [2, 4, 1, 70].map(jitterBufferDelay => ({ jitterBufferDelay, jitterBufferEmittedCount: 100 }));
  assert.equal(medianDelayMs([...values, { jitterBufferDelay: 2, jitterBufferEmittedCount: 0 }]), 30);
  assert.equal(medianDelayMs([]), 0);
  assert.equal(absoluteTime(10000, 1.25, 30), 11220);
});

test('DOM lease rejects switches, ambiguous speakers, shares and competing remote audio', () => {
  const guard = new SpeakerGuard();
  guard.observe(['A', 'share-1'], 0);
  guard.observe(['A'], 700);
  guard.observe(['B'], 1000);
  assert.equal(guard.speaker('r', 649), 'A');
  for (const t of [650, 990, 1100, 1350]) assert.equal(guard.speaker('r', t), null);
  assert.equal(guard.speaker('r', 1351), 'B');
  guard.audio('share-video', 1400, 1450);
  guard.audio('r', 1400, 1450);
  guard.audio('other', 1550, 1600);
  assert.equal(guard.speaker('r', 1449), 'B');
  assert.equal(guard.speaker('r', 1450), null);
  assert.equal(guard.speaker('r', 1700), null);
  assert.equal(guard.speaker('r', 1701), 'B');
  assert.equal(guard.speaker('r', 2599), 'B');
  assert.equal(guard.speaker('r', 2600), null);
  guard.observe(['C', 'D'], 2000);
  assert.equal(guard.speaker('r', 2100), null);
});

test('Ktalk maps audio SSRC from Jingle and bridge, excludes video and expires stale evidence', () => {
  const graph = new SlotGraph();
  const signals = new Ktalk();
  const node = {
    closest: () => null, getAttribute: key => ({ ssrc: '123', owner: 'room/alice', type: 'audio' })[key],
    querySelector: () => null,
  };
  signals.xmpp({ querySelectorAll: tag => tag === 'source[ssrc]' ? [node] : [] });
  const reports = [{ type: 'inbound-rtp', kind: 'audio', ssrc: 123, jitterBufferDelay: 1, jitterBufferEmittedCount: 40 },
    { type: 'inbound-rtp', kind: 'video', ssrc: 222 }];
  assert.equal(signals.stats('r', reports, graph, 0), 25);
  assert.equal(graph.owner('r', 0).speaker, 'alice');
  signals.channel({ colibriClass: 'AudioSourcesMap', mappedSources: [{ ssrc: 123, owner: 'bob' }] });
  signals.stats('r', reports, graph, 500);
  assert.equal(graph.owner('r', 500).speaker, 'bob');
  assert.equal(graph.owner('r', 2100).source, 'unknown');
});
