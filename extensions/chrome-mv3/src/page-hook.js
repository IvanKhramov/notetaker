// Runs in MAIN at document_start so calls created before the user clicks Record
// can be found. No reads or clones until the isolated script opens a port.
(() => {
  const isSending = globalThis[Symbol.for('notetaker.isSending')];
  const peers = new Set();
  const readers = new Map();
  const shared = new WeakSet();
  let unsupported = new WeakSet();
  const ktalk = /(^|\.)ktalk\.ru$/.test(location.hostname);
  let port, timer, tabAudio, serial = 0, tick = 0;

  function send(message, transfer = []) {
    port?.postMessage(message, transfer);
  }

  function signal(event) {
    if (!port || typeof event.data !== 'string' || event.data.length > 256 * 1024) return;
    const text = event.data.trim();
    if (text.startsWith('<') && /<(?:presence|jingle)\b/.test(text)) {
      send({ type: 'xmpp', text });
    } else if (text.startsWith('{') && text.includes('AudioSourcesMap')) {
      send({ type: 'channel', text });
    }
  }

  function observeConstructor(key, observe) {
    const Original = window[key];
    if (!Original) return;
    window[key] = new Proxy(Original, {
      construct(target, args, constructor) {
        const instance = Reflect.construct(target, args, constructor);
        observe(instance);
        return instance;
      },
    });
  }

  if (ktalk) {
    observeConstructor('WebSocket', socket => socket.addEventListener('message', signal));
    const create = RTCPeerConnection.prototype.createDataChannel;
    RTCPeerConnection.prototype.createDataChannel = function (...args) {
      const channel = create.apply(this, args);
      channel.addEventListener('message', signal);
      return channel;
    };
  }
  observeConstructor('RTCPeerConnection', pc => {
    peers.add(pc);
    if (ktalk) pc.addEventListener('datachannel', e => e.channel.addEventListener('message', signal));
    pc.addEventListener('track', e => {
      if (e.streams.some(s => /^share-/i.test(s.id))) shared.add(e.track);
      scan();
    });
    pc.addEventListener('connectionstatechange', () => {
      if (pc.connectionState === 'closed') peers.delete(pc);
      scan();
    });
  });

  function release(entry, discard) {
    if (readers.get(entry.endpoint) !== entry) return;
    readers.delete(entry.endpoint);
    entry.track.removeEventListener('mute', entry.onMute);
    entry.clone.stop();
    entry.reader.cancel().catch(() => {});
    send({ type: 'end', trackId: entry.id, discard });
  }

  async function consume(entry) {
    const { reader, id: trackId, allowed } = entry;
    let offset;
    try {
      while (readers.get(entry.endpoint) === entry) {
        // Check before queueing a read, after the await, and before forwarding.
        if (!allowed()) break;
        const { value: frame, done } = await reader.read();
        if (done) break;
        try {
          if (!allowed() || readers.get(entry.endpoint) !== entry) break;
          const planes = [];
          for (let i = 0; i < frame.numberOfChannels; i++) {
            const plane = new Float32Array(frame.numberOfFrames);
            frame.copyTo(plane, { planeIndex: i, format: 'f32-planar' });
            planes.push(plane);
          }
          const time = frame.timestamp / 1000;
          offset ??= Date.now() - time - 1000 * frame.numberOfFrames / frame.sampleRate;
          if (!allowed()) break;
          send({ type: 'frame', trackId, planes, rate: frame.sampleRate, ts: offset + time },
            planes.map(p => p.buffer));
        } finally {
          frame.close();
        }
      }
    } catch {
      if (readers.get(entry.endpoint) === entry) {
        unsupported.add(entry.track);
        send({ type: 'unsupported' });
      }
    } finally {
      release(entry, !allowed());
    }
  }

  function attach(endpoint, mic, pc, transceiver) {
    const track = endpoint?.track;
    if (track?.kind !== 'audio' || shared.has(track) || /^share-/i.test(track.id) ||
        track.getSettings?.().displaySurface) return;
    const allowed = () => mic ? isSending(track, endpoint, pc, transceiver) :
      !tabAudio && track.readyState === 'live' && !track.muted && track.enabled !== false &&
      pc.connectionState === 'connected' && ['sendrecv', 'recvonly'].includes(transceiver.currentDirection);
    if (readers.has(endpoint) || !allowed()) return;
    if (unsupported.has(track)) return;
    let clone;
    try {
      clone = track.clone();
      const reader = new MediaStreamTrackProcessor({ track: clone, maxBufferSize: 1 }).readable.getReader();
      const id = (mic ? 'mic-' : 'remote-') + (++serial);
      const entry = { track, clone, reader, endpoint, allowed, id, mic };
      entry.onMute = () => release(entry, true);
      readers.set(endpoint, entry);
      track.addEventListener('mute', entry.onMute);
      consume(entry);
    } catch {
      clone?.stop();
      unsupported.add(track);
      send({ type: 'unsupported' });
    }
  }

  async function stats(entry) {
    try {
      const reports = [];
      for (const s of (await entry.endpoint.getStats()).values()) {
        if (s.type === 'inbound-rtp' && s.kind === 'audio') {
          const { type, kind, ssrc, jitterBufferDelay, jitterBufferEmittedCount } = s;
          reports.push({ type, kind, ssrc, jitterBufferDelay, jitterBufferEmittedCount });
        }
      }
      if (readers.get(entry.endpoint) === entry) send({ type: 'stats', trackId: entry.id, reports });
    } catch { /* No stats means no timing or bridge evidence. */ }
  }

  function scan() {
    if (!port) return;
    const active = new Set();
    for (const pc of peers) {
      for (const t of pc.getTransceivers()) {
        active.add(t.sender);
        active.add(t.receiver);
        attach(t.sender, true, pc, t);
        if (!tabAudio) attach(t.receiver, false, pc, t);
      }
    }
    for (const entry of readers.values()) {
      if (!active.has(entry.endpoint) || entry.track !== entry.endpoint.track || !entry.allowed()) {
        release(entry, true);
      } else if (!entry.mic && tick % 4 === 0) stats(entry);
    }
    if (tick++ % 4 === 0) send({ type: 'status', peers: [...peers].filter(p => p.connectionState === 'connected').length,
      remotes: [...readers.values()].filter(e => !e.mic).length });
  }

  function close() {
    clearInterval(timer);
    for (const entry of readers.values()) release(entry, true);
    port?.close();
    port = null;
  }

  window.addEventListener('message', event => {
    if (event.source !== window || event.origin !== location.origin ||
        !event.ports[0]) return;
    if (event.data === 'notetaker:probe:2') {
      event.ports[0].postMessage([...peers].some(p => p.connectionState === 'connected'));
      event.ports[0].close();
      return;
    }
    if (event.data !== 'notetaker:connect:2') return;
    close();
    port = event.ports[0];
    unsupported = new WeakSet();
    port.onmessage = ({ data }) => {
      if (data === 'close') return close();
      if (data !== 'tab' && data !== 'tracks') return;
      tabAudio = data === 'tab';
      clearInterval(timer);
      timer = setInterval(scan, 250);
      scan();
    };
  });
  window.addEventListener('pagehide', close);
})();
