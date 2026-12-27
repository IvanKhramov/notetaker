import test from 'node:test';
import assert from 'node:assert/strict';
import { LIMIT, recording, append, available, reserve, accept, autoStop, stopPacket } from '../src/outbox.js';

const fresh = id => recording(id, 'meet.google.com', 1, 'document', '/room', 1000);
const audio = length => ({
  kind: 'audio', trackId: 'mic-1', ts: 1000, latestTs: 2000, sampleRate: 16000,
  pcm: new Uint8Array(length).fill(123).buffer,
});
const ack = (id, n) => ({ v: 2, type: 'ack', recordingId: id, ackedOrder: n, acceptedBytes: 0 });

test('ACK frees queue storage but never replenishes the lifetime PCM budget', () => {
  const r = fresh('a');
  r.lifetimePcmBytes = LIMIT.call - 8;
  const rows = [append(r, [r], audio(8))];
  reserve(r, rows, 2000);
  assert.ok(accept(r, { ...ack('a', 1), acceptedBytes: LIMIT.call }, rows, 2001));
  assert.equal(r.bytes, 0);
  assert.equal(r.lifetimePcmBytes, LIMIT.call);
  assert.throws(() => append(r, [r], audio(2)), /128 МиБ/);
  assert.equal(append(r, [r], { ...stopPacket(2002), kind: 'quality' }).order, 2);
  assert.equal(append(r, [r], stopPacket(2003)).order, 3);
  assert.equal(r.lifetimePcmBytes, LIMIT.call);
});

test('only controls may omit the track name', () => {
  const r = fresh('a');
  for (const trackId of ['', 'a.b', 'x'.repeat(97), null]) {
    assert.throws(() => append(r, [r], { ...audio(2), trackId }), /дорожки/);
  }
  assert.throws(() => append(r, [r], { ...stopPacket(2000), trackId: '../' }), /дорожки/);
  assert.equal(append(r, [r], { ...stopPacket(2000), trackId: 'a_B-1' }).order, 1);
});

test('call and profile caps leave room for Stop without advancing rejected cursor', () => {
  const a = fresh('a'), b = fresh('b'), c = fresh('c');
  a.bytes = LIMIT.call - 512;
  assert.throws(() => append(a, [a], audio(2)), /очереди/);
  assert.equal(a.nextOrder, 1);
  b.bytes = LIMIT.call - 1024;
  assert.throws(() => append(c, [a, b, c], audio(2)), /очереди/);
  assert.equal(c.nextOrder, 1);
  const stop = append(a, [a, b, c], stopPacket(2987));
  assert.equal(stop.order, 1);
  assert.equal(stop.ts, 2987);
  assert.equal(stop.latestTs, 2987);
  assert.equal(a.stoppedAtMs, 2987);
  assert.ok(a.bytes < LIMIT.call);
  assert.throws(() => append(a, [a], audio(2)), /завершена/);
});

test('batch uses binary storage, wire-only base64, UTF-8 JSON byte cap and count cap', () => {
  for (const length of [8, 32000]) {
    const a = fresh('a');
    const rows = Array.from({ length: 40 }, () => append(a, [a], {
      ...audio(length), payload: { speaker: 'Участник' },
    }));
    const batch = reserve(a, rows, 1000);
    assert.deepEqual(Object.keys(batch), ['v', 'type', 'recordingId', 'host', 'startedAtMs', 'packets']);
    assert.equal(batch.v, 2);
    assert.equal(batch.type, 'batch');
    assert.equal(batch.packets.length, length === 8 ? 32 : 18);
    assert.ok(Buffer.byteLength(JSON.stringify(batch)) <= 768 * 1024);
    assert.equal(rows[0].pcmBase64, undefined);
    assert.ok(rows[0].pcm instanceof ArrayBuffer);
    assert.equal(batch.packets[0].pcm, undefined);
    assert.equal(batch.packets[0].bytes, undefined);
    assert.deepEqual(Buffer.from(batch.packets[0].pcmBase64, 'base64'), Buffer.from(rows[0].pcm));
  }
});

test('independent flights, exact timeout, ordered retry and stale ACK protection', () => {
  const a = fresh('a'), b = fresh('b');
  const rows = [append(a, [a], audio(8)), append(a, [a], audio(12))];
  const first = reserve(a, rows, 2000);
  assert.equal(reserve(a, rows, 11999), null);
  assert.ok(reserve(b, [append(b, [b], audio(2))], 3000));
  assert.deepEqual(reserve(a, rows, 12000), first);
  assert.equal(accept(a, ack('b', 1), rows, 12001), false);
  assert.equal(accept(a, ack('a', 3), rows, 12001), false);
  assert.equal(accept(a, ack('a', 1), [rows[0]], 12002), true);
  assert.equal(a.bytes, rows[1].bytes);
  const second = reserve(a, rows.slice(1), 12003);
  assert.equal(second.packets[0].order, 2);
  assert.equal(accept(a, ack('a', 1), [], 12004), false);
  assert.equal(available(a, 12005), false);
  assert.equal(accept(a, ack('a', 2), [rows[1]], 12006), true);
  assert.equal(a.bytes, 0);
  assert.equal(accept(a, ack('a', 2), [], 12007), false);
  assert.equal(b.ackedOrder, 0);
});

test('offline, rejoin and delivery deadlines are independent of timer wakeup delay', () => {
  const a = fresh('a');
  assert.equal(autoStop(a, 180999), null);
  assert.equal(autoStop(a, 183000), 181000);
  a.state = 'detached';
  assert.equal(autoStop(a, 600999), null);
  assert.equal(autoStop(a, 605000), 1000);
  append(a, [a], stopPacket(1000));
  assert.equal(autoStop(a, 700000), null);
  assert.equal(available(a, 900999), true);
  assert.equal(available(a, 901000), false);
});
