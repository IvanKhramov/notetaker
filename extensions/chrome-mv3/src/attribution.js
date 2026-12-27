export const PRIORITY = Object.freeze({
  mic: 5, bridge: 4, jingle: 3, 'single-remote': 2, dom: 1, unknown: 0,
});

export function medianDelayMs(reports) {
  const delays = [];
  for (const report of reports) {
    if (report.jitterBufferEmittedCount > 0 && Number.isFinite(report.jitterBufferDelay) &&
        report.jitterBufferDelay >= 0) {
      delays.push(1000 * report.jitterBufferDelay / report.jitterBufferEmittedCount);
    }
  }
  if (!delays.length) return 0;
  delays.sort((a, b) => a - b);
  const mid = Math.floor(delays.length / 2);
  return (delays[mid] + delays[(delays.length - 1) >> 1]) / 2;
}

export function absoluteTime(wavStartMs, wordSec, streamDelayMs) {
  return wavStartMs + wordSec * 1000 - streamDelayMs;
}

const share = id => /^share-/i.test(id);
const unknown = { source: 'unknown', speaker: null };

// SlotOwner intervals are half-open. New evidence supersedes only its own source.
export class SlotGraph {
  slots = new Map();

  set(trackId, source, speaker, from, until = Infinity) {
    if (!Object.hasOwn(PRIORITY, source) || !speaker || share(trackId) || share(speaker)) return;
    const slots = this.slots.get(trackId) || [];
    const last = slots.findLast(s => s.source === source);
    if (last && last.from <= from && last.until >= from) {
      if (last.speaker === speaker) {
        last.until = until;
        return;
      }
      last.until = from;
    }
    slots.push({ source, speaker, from, until });
    this.slots.set(trackId, slots);
  }

  owner(trackId, time) {
    let best = unknown;
    for (const slot of this.slots.get(trackId) || []) {
      if (slot.from <= time && time < slot.until && PRIORITY[slot.source] >= PRIORITY[best.source]) {
        best = slot;
      }
    }
    return { source: best.source, speaker: best.source === 'dom' ? best.speaker + ' (?)' : best.speaker };
  }
}

export class SpeakerGuard {
  leases = [];
  changes = [];
  activity = [];

  observe(names, now) {
    const speakers = new Set(names.filter(n => n && !share(n)));
    const name = speakers.size === 1 ? [...speakers][0] : null;
    const last = this.leases.at(-1);
    if (last && last.until >= now && last.name === name) {
      last.until = now + 1600;
    } else if (name || (speakers.size > 1 && last && last.until >= now)) {
      if (last) last.until = Math.min(last.until, now);
      this.changes.push(now);
      this.leases.push({ name, from: now, until: now + 1600 });
    }
    this.leases = this.leases.filter(s => s.until >= now - 5000);
    this.changes = this.changes.filter(t => t >= now - 5000);
    this.activity = this.activity.filter(a => a.until >= now - 5000);
  }

  audio(trackId, from, until) {
    if (!share(trackId)) this.activity.push({ trackId, from, until });
  }

  speaker(trackId, at) {
    if (share(trackId) || this.changes.some(t => Math.abs(t - at) <= 350) ||
        this.activity.some(a => a.trackId !== trackId && a.from <= at + 100 && a.until >= at - 100)) return null;
    return this.leases.findLast(s => s.from <= at && at < s.until)?.name || null;
  }
}

export function readParticipants(doc) {
  const people = new Map();
  const talking = [];
  for (const tile of doc.querySelectorAll('[data-participant-id], [data-endpoint-id], [data-user-id]')) {
    const id = tile.dataset.participantId || tile.dataset.endpointId || tile.dataset.userId;
    if (!id || share(id) || tile.hidden || tile.getAttribute('aria-hidden') === 'true' ||
        !tile.getClientRects().length || tile.dataset.isSelf === 'true' || tile.dataset.selfName) continue;
    const name = (tile.dataset.displayName || tile.dataset.participantName ||
      tile.querySelector('[data-self-name], [data-display-name], [data-testid="participant-name"]')?.textContent || '')
      .trim().slice(0, 128);
    if (!name || share(name)) continue;
    people.set(id, name);
    const selector = '[data-is-speaking="true"], [data-speaking="true"], [data-active-speaker="true"], ' +
      '[aria-label="Speaking"], [aria-label="Говорит"]';
    if (tile.matches(selector) || tile.querySelector(selector)) talking.push(id);
  }
  return { people, talking };
}

function endpoint(value) {
  return typeof value === 'string' ? value.split('/').at(-1).trim().slice(0, 128) : '';
}

// Retain only identity and audio mappings, never raw conference signalling.
export class Ktalk {
  names = new Map();
  bridge = new Map();
  jingle = new Map();

  xmpp(xml) {
    for (const presence of xml.querySelectorAll('presence')) {
      const id = endpoint(presence.getAttribute('from'));
      const name = presence.querySelector('nick, displayname')?.textContent.trim().slice(0, 128);
      if (id && name) this.names.set(id, name);
      if (presence.getAttribute('type') === 'unavailable') this.names.delete(id);
    }
    for (const node of xml.querySelectorAll('source[ssrc]')) {
      const media = node.closest('description')?.getAttribute('media') || node.getAttribute('type');
      if (media && media !== 'audio') continue;
      const ssrc = node.getAttribute('ssrc');
      const id = endpoint(node.querySelector('ssrc-info')?.getAttribute('owner') ||
        node.getAttribute('owner') || node.closest('presence')?.getAttribute('from'));
      if (node.closest('jingle')?.getAttribute('action') === 'source-remove') this.jingle.delete(ssrc);
      else if (id && !share(id)) this.jingle.set(ssrc, id);
    }
  }

  channel(message) {
    if (message?.colibriClass !== 'AudioSourcesMap' || !Array.isArray(message.mappedSources)) return;
    this.bridge.clear();
    for (const source of message.mappedSources) {
      const id = endpoint(source?.owner || source?.endpoint);
      if (id && !share(id) && source.ssrc != null && !share(source.sourceName)) {
        this.bridge.set(String(source.ssrc), id);
      }
    }
  }

  stats(trackId, reports, graph, now) {
    const audio = reports.filter(s => s.type === 'inbound-rtp' && s.kind === 'audio');
    const owners = new Map();
    for (const [source, map] of [['bridge', this.bridge], ['jingle', this.jingle]]) {
      owners.clear();
      for (const s of audio) {
        const id = map.get(String(s.ssrc));
        if (id) owners.set(id, this.names.get(id) || id);
      }
      if (owners.size === 1) graph.set(trackId, source, [...owners.values()][0], now, now + 1600);
    }
    return medianDelayMs(audio);
  }
}
