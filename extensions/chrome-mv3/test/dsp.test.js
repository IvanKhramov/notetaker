import test from 'node:test';
import assert from 'node:assert/strict';
import { AudioPipeline, downmix, SoftGate, THRESHOLD } from '../src/dsp.js';

const samples = (length, value = 0.5) => new Float32Array(length).fill(value);

test('downmix averages all channels and clamps s16le with signed endpoints', () => {
  assert.deepEqual([...downmix([[1, -1], [-1, 0]])], [0, -0.5]);
  const packets = [];
  const pipeline = new AudioPipeline(p => packets.push(p));
  pipeline.push([[1, -1, 0.5, -2]], 16000, 500);
  pipeline.flush();
  assert.deepEqual([...new Uint8Array(packets[0].pcm)], [255, 127, 0, 128, 0, 64, 0, 128]);
  assert.equal(packets[0].latestTs, 500.25);
});

test('44.1 kHz fractional box average carries boundary weights across input frames', () => {
  const packets = [];
  const pipeline = new AudioPipeline(p => packets.push(p));
  pipeline.push([[0, 0, 1]], 44100, 0);
  pipeline.push([[0, 0, 0]], 44100, 3 * 1000 / 44100);
  pipeline.flush();
  const pcm = new DataView(packets[0].pcm);
  assert.equal(pcm.getInt16(0, true), Math.round(32768 * 121 / 441));
  assert.equal(pcm.getInt16(2, true), Math.round(32768 * 39 / 441));
});

for (const rate of [44100, 48000]) {
  test(rate + ' Hz emits exact 1s packets across irregular input sizes', () => {
    const packets = [];
    const pipeline = new AudioPipeline(packet => packets.push(packet));
    for (let i = 0; i < rate * 3; i += 127) {
      pipeline.push([samples(Math.min(127, rate * 3 - i))], rate, 1000 + i * 1000 / rate);
    }
    pipeline.flush();
    assert.deepEqual(packets.map(p => [p.ts, p.latestTs, p.pcm.byteLength]), [
      [1000, 2000, 32000], [2000, 3000, 32000], [3000, 4000, 32000],
    ]);
  });
}

test('clock jump flushes a partial packet only beyond ±40 ms', () => {
  const packets = [];
  const pipeline = new AudioPipeline(p => packets.push(p));
  pipeline.push([samples(1600)], 16000, 100);
  pipeline.push([samples(1600)], 16000, 240);
  assert.equal(packets.length, 0);
  pipeline.push([samples(1600)], 16000, 341);
  pipeline.push([samples(1600)], 16000, 400);
  pipeline.flush();
  assert.deepEqual(packets.map(p => [p.ts, p.latestTs]), [[100, 300], [341, 441], [400, 500]]);
});

test('soft gate admits threshold, retains just one pre-roll and clears on digital mute', () => {
  const gate = new SoftGate();
  const quiet = { pcm: Int16Array.of(0, 32).buffer };
  const nearby = { pcm: Int16Array.of(103).buffer };
  const speech = { pcm: Int16Array.of(104).buffer };
  assert.deepEqual(gate.push(quiet, 0.001), []);
  assert.deepEqual(gate.push(nearby, 0.00315), []);
  assert.deepEqual(gate.push(speech, THRESHOLD), [nearby, speech]);
  gate.push(quiet, 0.001);
  assert.deepEqual(gate.push({ pcm: new ArrayBuffer(2) }, 0), []);
  assert.deepEqual(gate.push(speech, 0.01), [speech]);
  const packets = [];
  const pipeline = new AudioPipeline(p => packets.push(p));
  pipeline.push([samples(16000, -0.001)], 16000, 0);
  pipeline.push([samples(16000, 0)], 16000, 1000);
  pipeline.push([samples(16000)], 16000, 2000);
  assert.deepEqual(packets.map(p => p.ts), [2000]);
});

test('sub-quantization noise cannot become an all-zero pre-roll before speech', () => {
  const packets = [];
  const pipeline = new AudioPipeline(p => packets.push(p));
  pipeline.push([samples(16000, 1e-6)], 16000, 0);
  pipeline.push([samples(16000)], 16000, 1000);
  assert.deepEqual(packets.map(p => p.ts), [1000]);
});
