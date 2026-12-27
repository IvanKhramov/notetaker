import { AudioPipeline, RATE } from './dsp.js';

const sessions = new Map();

async function start({ recordingId, streamId }) {
  if (sessions.has(recordingId)) throw new Error('Захват уже включён');
  const stream = await navigator.mediaDevices.getUserMedia({
    audio: { mandatory: { chromeMediaSource: 'tab', chromeMediaSourceId: streamId } },
    video: false,
  });
  let context;
  try {
    context = new AudioContext();
    const source = context.createMediaStreamSource(stream);
    source.connect(context.destination);
    await context.resume();
    await context.audioWorklet.addModule('tab-worklet.js');
    const input = new AudioWorkletNode(context, 'notetaker-tab-input');
    const epoch = Date.now() - context.currentTime * 1000;
    const writes = new Set();
    let cutoff = Infinity;
    const pipeline = new AudioPipeline(packet => {
      const length = Math.min(packet.pcm.byteLength / 2, Math.floor((cutoff - packet.ts) * RATE / 1000));
      if (length <= 0) return;
      const write = chrome.runtime.sendMessage({ type: 'packet', recordingId, packet: {
        ...packet, kind: 'audio', trackId: 'tab-mix', latestTs: packet.ts + length * 1000 / RATE,
        pcm: Array.from(new Uint8Array(packet.pcm, 0, length * 2)),
        payload: { streamDelayMs: 0, spans: [{ offsetSamples: 0, source: 'unknown', speaker: null }] },
      } }).then(result => {
        if (!result?.ok) sessions.get(recordingId)?.(Date.now(), true);
      }).catch(() => sessions.get(recordingId)?.(Date.now(), true));
      writes.add(write);
      write.finally(() => writes.delete(write));
    });
    input.port.onmessage = ({ data }) => pipeline.push(data.planes, context.sampleRate, epoch + data.currentTime * 1000);
    source.connect(input).connect(context.destination);
    sessions.set(recordingId, async (ts, discard) => {
      sessions.delete(recordingId);
      input.port.onmessage = null;
      input.port.close();
      cutoff = ts;
      if (!discard) pipeline.flush();
      stream.getTracks().forEach(track => track.stop());
      await context.close();
      if (!discard) await Promise.all(writes);
    });
    stream.getAudioTracks()[0].onended = async () => {
      await sessions.get(recordingId)?.(Date.now(), false);
      await chrome.runtime.sendMessage({ type: 'ended', recordingId });
    };
  } catch (error) {
    stream.getTracks().forEach(track => track.stop());
    await context?.close();
    throw error;
  }
}

chrome.runtime.onMessage.addListener((message, _, reply) => {
  if (message.target !== 'offscreen') return;
  const action = message.type === 'start' ? start(message) :
    sessions.get(message.recordingId)?.(message.ts, message.discard);
  Promise.resolve(action).then(() => reply({ ok: true }), error => reply({ error: error.message }));
  return true;
});
