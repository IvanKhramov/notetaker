(() => {
  let session;

  function probe() {
    return new Promise(resolve => {
      const { port1, port2 } = new MessageChannel();
      const timeout = setTimeout(() => { port1.close(); resolve(null); }, 500);
      port1.onmessage = e => { clearTimeout(timeout); port1.close(); resolve(e.data === true); };
      window.postMessage('notetaker:probe:2', location.origin, [port2]);
    });
  }

  async function start({ recordingId, tabAudio }) {
    await close();
    const { AudioPipeline, rms, THRESHOLD, RATE } = await import(chrome.runtime.getURL('src/dsp.js'));
    const { SlotGraph, Ktalk, SpeakerGuard, readParticipants, absoluteTime } =
      await import(chrome.runtime.getURL('src/attribution.js'));
    const { port1: port, port2 } = new MessageChannel();
    const graph = new SlotGraph();
    const ktalk = new Ktalk();
    const guard = new SpeakerGuard();
    const streams = new Map();
    const pending = new Set();
    const writes = new Set();
    let people = new Map(), remotes = 0, unsupported = false, endTime = Infinity;
    const context = { recordingId, finish };
    session = context;

    function write(type, fields) {
      const request = chrome.runtime.sendMessage({ type, recordingId, ...fields }).then(result => {
        if (!result?.ok && session === context) close(true);
      }).catch(() => { if (session === context) close(true); });
      writes.add(request);
      request.finally(() => writes.delete(request));
    }

    function deliver(stream, packet, cutoff = Infinity) {
      const { trackId, delay } = stream;
      const length = Math.min(packet.pcm.byteLength / 2, Math.floor((cutoff - packet.ts) * RATE / 1000));
      if (length <= 0) return;
      const spans = [];
      for (let i = 0; i < length; i += RATE / 20) {
        const end = Math.min(length, i + RATE / 20);
        const time = absoluteTime(packet.ts, (i + end) / (2 * RATE), delay);
        const owner = graph.owner(trackId, time);
        if (owner.source === 'unknown') {
          const name = people.get(guard.speaker(trackId, time));
          if (name) {
            owner.source = 'dom';
            owner.speaker = name + ' (?)';
          }
        }
        const last = spans.at(-1);
        if (last?.source !== owner.source || last.speaker !== owner.speaker) {
          spans.push({ offsetSamples: i, ...owner });
        }
      }
      write('packet', { packet: {
        ...packet, kind: 'audio', trackId, latestTs: packet.ts + length * 1000 / RATE,
        pcm: Array.from(new Uint8Array(packet.pcm, 0, length * 2)),
        payload: { streamDelayMs: delay, spans },
      } });
    }

    function streamFor(trackId) {
      if (!streams.has(trackId)) {
        const mic = trackId.startsWith('mic-');
        if (mic) graph.set(trackId, 'mic', 'Я', -Infinity);
        const stream = { trackId, delay: 0, mic };
        stream.pipeline = new AudioPipeline(packet => {
          if (mic) return deliver(stream, packet, endTime);
          // Wait for a possible speaker switch or competing track in the future window.
          const item = { stream, packet };
          pending.add(item);
          item.timer = setTimeout(() => {
            pending.delete(item);
            deliver(stream, packet);
          }, 400);
        });
        streams.set(trackId, stream);
      }
      return streams.get(trackId);
    }

    function observe() {
      const now = Date.now();
      const dom = readParticipants(document);
      people = dom.people;
      guard.observe(dom.talking, now);
      // A layout showing one tile does not prove the call has one remote.
      const count = document.querySelector('[data-participant-count]')?.dataset.participantCount;
      if (count === '2' && people.size === 1 && remotes === 1) {
        for (const stream of streams.values()) {
          if (!stream.mic) graph.set(stream.trackId, 'single-remote', [...people.values()][0], now, now + 125);
        }
      }
    }

    port.onmessage = ({ data }) => {
      if (session !== context || !data) return;
      const { trackId, type, planes, rate, ts } = data;
      if (type === 'status') { remotes = data.remotes; return; }
      if (type === 'unsupported') {
        if (!unsupported) write('warning', {});
        unsupported = true;
        return;
      }
      if (type === 'xmpp' || type === 'channel') {
        if (!/(^|\.)ktalk\.ru$/.test(location.hostname) || typeof data.text !== 'string' ||
            data.text.length > 262144) return;
        if (type === 'xmpp') ktalk.xmpp(new DOMParser().parseFromString(data.text, 'application/xml'));
        else {
          try { ktalk.channel(JSON.parse(data.text)); } catch { /* Unrecognised signalling. */ }
        }
        return;
      }
      if (!/^(mic|remote)-\d{1,12}$/.test(trackId) || (tabAudio && trackId.startsWith('remote-'))) return;
      if (type === 'end') {
        if (!data.discard) streams.get(trackId)?.pipeline.flush();
        streams.delete(trackId);
      } else if (type === 'stats' && Array.isArray(data.reports)) {
        streamFor(trackId).delay = ktalk.stats(trackId, data.reports, graph, Date.now());
      } else if (type === 'frame' && Array.isArray(planes) && planes.length && planes.length <= 32 &&
          planes.every(p => p instanceof Float32Array && p.length > 0 && p.length === planes[0].length) &&
          Number.isInteger(rate) && rate >= 8000 && rate <= 384000 && planes[0].length <= rate &&
          Number.isFinite(ts) && Math.abs(ts - Date.now()) < 10000) {
        const stream = streamFor(trackId);
        if (planes.some(p => rms(p) >= THRESHOLD)) {
          guard.audio(trackId, ts - stream.delay, ts - stream.delay + planes[0].length * 1000 / rate);
        }
        stream.pipeline.push(planes, rate, ts);
      }
    };
    window.postMessage('notetaker:connect:2', location.origin, [port2]);
    port.postMessage(tabAudio ? 'tab' : 'tracks');
    const observation = setInterval(observe, 100);
    const heartbeat = setInterval(() => write('heartbeat', {}), 5000);

    async function finish(discard, cutoff) {
      endTime = cutoff ?? Infinity;
      clearInterval(observation);
      clearInterval(heartbeat);
      port.postMessage('close');
      port.close();
      if (!discard) {
        for (const stream of streams.values()) stream.pipeline.flush();
      }
      for (const item of pending) {
        clearTimeout(item.timer);
        if (!discard) deliver(item.stream, item.packet, cutoff);
      }
      if (!discard) await Promise.all(writes);
    }
  }

  async function close(discard = false, cutoff) {
    const current = session;
    session = null;
    await current?.finish(discard, cutoff);
  }

  chrome.runtime.onMessage.addListener((message, _, reply) => {
    if (message.target !== 'content') return;
    const action = async () => {
      if (message.type === 'probe') return { connected: await probe(), recordingId: session?.recordingId,
        documentId: (await chrome.runtime.sendMessage({ type: 'identify' })).documentId };
      if (message.type === 'start') await start(message);
      if (message.type === 'close' && message.recordingId === session?.recordingId) {
        await close(message.discard, message.ts);
      }
      return { ok: true };
    };
    action().then(reply, error => reply({ error: error.message }));
    return true;
  });
  window.addEventListener('pagehide', () => {
    if (session) {
      const recordingId = session.recordingId;
      close(true);
      chrome.runtime.sendMessage({ type: 'detach', recordingId }).catch(() => {});
    }
  });
})();
