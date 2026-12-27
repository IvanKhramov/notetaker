import test from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { AudioPipeline, RATE } from '../src/dsp.js';
import { medianDelayMs, SlotGraph } from '../src/attribution.js';
import { recording, append, reserve, accept, startPacket, stopPacket } from '../src/outbox.js';

function buildHost() {
  const output = execFileSync('cargo', [
    'build', '-j', '2', '--locked', '--offline', '-p', 'notetaker-cli',
    '--bin', 'notetaker', '--message-format=json-render-diagnostics',
  ], { cwd: new URL('../../../', import.meta.url), encoding: 'utf8', maxBuffer: 16 * 1024 * 1024 });
  const artifact = output.trim().split('\n').map(JSON.parse).find(message =>
    message.reason === 'compiler-artifact' && message.target.name === 'notetaker' && message.executable);
  assert.ok(artifact, 'Cargo must report the compiled notetaker executable');
  return artifact.executable;
}

function frame(message) {
  const body = Buffer.from(JSON.stringify(message));
  const header = Buffer.alloc(4);
  header.writeUInt32LE(body.length);
  return Buffer.concat([header, body]);
}

function serve(binary, library, ...messages) {
  const output = execFileSync(binary, ['browser-host', 'serve', '--library', library], {
    input: Buffer.concat(messages.map(frame)),
  });
  const replies = [];
  for (let pos = 0; pos < output.length;) {
    const size = output.readUInt32LE(pos);
    pos += 4;
    assert.ok(size > 0 && pos + size <= output.length);
    replies.push(JSON.parse(output.toString('utf8', pos, pos + size)));
    pos += size;
  }
  return replies;
}

test('DSP and Outbox through native browser-host: gap, replay, attribution and late Stop', t => {
  const binary = buildHost();
  const version = execFileSync(binary, ['--version'], { encoding: 'utf8' }).trim().split(' ')[1];
  const library = mkdtempSync(join(tmpdir(), 'notetaker-wire-'));
  t.after(() => rmSync(library, { recursive: true, force: true }));
  const started = 1760000000000.1235;
  const r = recording('call-1', 'meet.google.com', 1, 'document', '/room', started);
  const path = name => join(library, '.notetaker', 'browser-inbox', r.recordingId, name);
  const read = name => readFileSync(path(name));
  const rows = name => read(name).toString().trim().split('\n').map(JSON.parse);
  const ack = (ackedOrder, acceptedBytes) => ({
    v: 2, type: 'ack', recordingId: r.recordingId, ackedOrder, acceptedBytes,
  });

  const ts = started + 10.25;
  const trackId = 'remote-1';
  const graph = new SlotGraph();
  const streamDelayMs = medianDelayMs([{ jitterBufferDelay: 0.025, jitterBufferEmittedCount: 2 }]);
  graph.set(trackId, 'bridge', 'Анна', ts - streamDelayMs, ts - streamDelayMs + 50);
  graph.set(trackId, 'single-remote', 'Bob', ts - streamDelayMs + 50);
  const spans = [0, 800].map(offsetSamples => ({
    offsetSamples, ...graph.owner(trackId, ts + offsetSamples / 16 - streamDelayMs),
  }));
  assert.deepEqual(spans.map(span => span.speaker), ['Анна', 'Bob']);
  const queue = [append(r, [r], startPacket(started))];
  const pipeline = new AudioPipeline(packet => queue.push(append(r, [r], {
    ...packet, kind: 'audio', trackId, payload: { spans, streamDelayMs },
  })));
  pipeline.push([new Float32Array(1601).fill(0.5)], RATE, ts);
  pipeline.flush();
  queue.push(append(r, [r], {
    kind: 'quality', trackId: '', ts, latestTs: ts, sampleRate: 0,
    payload: { reason: 'track-unavailable' },
  }));
  const batch = reserve(r, queue, ts);
  const [start, audio, quality] = batch.packets;
  const gap = { ...batch, packets: [quality, start] };
  const replies = serve(binary, library, { v: 2, type: 'ping' }, gap, gap);
  assert.deepEqual(replies, [
    { v: 2, type: 'pong', version, status: 'ok' }, ack(1, 0), ack(1, 0),
  ]);
  assert.ok(!existsSync(path('quality.ndjson')));
  assert.ok(accept(r, replies[1], queue.splice(0, 1), ts));
  const retry = reserve(r, queue, ts);
  assert.deepEqual(retry.packets, [audio, quality]);
  const full = serve(binary, library, retry, batch);
  assert.deepEqual(full, [ack(3, 3202), ack(3, 3202)]);
  assert.ok(accept(r, full[0], queue, ts));
  assert.deepEqual(read(trackId + '.pcm'), Buffer.alloc(3202, Buffer.from([0, 64])));
  const index = { order: 2, ts, latest_ts: ts + 1601 / 16, sample_offset: 0, samples: 1601,
    payload: { spans, streamDelayMs } };
  assert.deepEqual(rows(trackId + '.idx.ndjson'), [index]);
  assert.deepEqual(rows('events.ndjson'), [start]);
  assert.deepEqual(rows('quality.ndjson'), [quality]);

  const cutoff = ts + 50.03125;
  const stop = reserve(r, [append(r, [r], stopPacket(cutoff))], ts + 200);
  assert.deepEqual(serve(binary, library, stop, stop, batch), [ack(4, 3202), ack(4, 3202), ack(4, 3202)]);
  assert.deepEqual(read(trackId + '.pcm'), Buffer.alloc(1600, Buffer.from([0, 64])));
  assert.deepEqual(rows(trackId + '.idx.ndjson'), [{
    ...index, samples: 800, latest_ts: ts + 50, payload: { spans: [spans[0]], streamDelayMs },
  }]);
  const state = JSON.parse(read('.browser.json'));
  assert.equal(state.started_at_ms, started);
  assert.equal(state.stopped_at_ms, cutoff);
  assert.equal(state.packet_count, 4);
});
