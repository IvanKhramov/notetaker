const MiB = 1024 * 1024;
export const LIMIT = Object.freeze({
  call: 128 * MiB, profile: 256 * MiB, batch: 768 * 1024, packets: 32,
  flight: 10000, offline: 180000, rejoin: 600000, grace: 900000,
});
const encoder = new TextEncoder();
const jsonSize = value => encoder.encode(JSON.stringify(value)).byteLength;
const stopReserve = 512;

export function recording(id, host, tabId, documentId, room, now) {
  return {
    recordingId: id, host, tabId, documentId, room, startedAtMs: now,
    state: 'live', lastSeen: now, lastOnline: now, nextOrder: 1,
    ackedOrder: 0, sentOrder: 0, bytes: 0, lifetimePcmBytes: 0,
    flight: null, source: 'unknown', tabAudio: false,
  };
}

export function append(r, all, packet) {
  if (r.state === 'stopped') throw new Error('Запись уже завершена');
  const { pcm, ...meta } = packet;
  const unscoped = packet.trackId === '' && ['event', 'quality', 'stop'].includes(packet.kind);
  if (!unscoped && (typeof packet.trackId !== 'string' || !/^[A-Za-z0-9_-]{1,96}$/.test(packet.trackId))) {
    throw new Error('Некорректный идентификатор дорожки');
  }
  const order = r.nextOrder;
  const pcmBytes = pcm?.byteLength || 0;
  const bytes = jsonSize({ ...meta, order }) + pcmBytes;
  // Older queues have only the stored size. Count it conservatively until the next recording.
  const lifetimePcmBytes = (r.lifetimePcmBytes ?? r.bytes) + pcmBytes;
  if (pcmBytes && lifetimePcmBytes > LIMIT.call) {
    throw new Error('Достигнут лимит аудио на запись (128 МиБ).');
  }
  const reserve = rec => rec.state === 'stopped' ||
    (rec.recordingId === r.recordingId && packet.kind === 'stop') ? 0 : stopReserve;
  const profile = all.reduce((sum, rec) => sum + rec.bytes + reserve(rec), 0);
  if (r.bytes + bytes + reserve(r) > LIMIT.call || profile + bytes > LIMIT.profile) {
    throw new Error('В очереди нет места. Проверьте подключение Notetaker.');
  }
  r.bytes += bytes;
  r.lifetimePcmBytes = lifetimePcmBytes;
  r.nextOrder++;
  if (packet.kind === 'stop') {
    r.state = 'stopped';
    r.tabAudio = false;
    r.stoppedAtMs = packet.ts;
    r.deadline = packet.ts + LIMIT.grace;
  }
  return { recordingId: r.recordingId, order, bytes, ...packet };
}

function wire({ recordingId, bytes, pcm, ...packet }) {
  if (pcm) {
    const data = new Uint8Array(pcm);
    let raw = '';
    for (let i = 0; i < data.length; i += 8192) raw += String.fromCharCode(...data.subarray(i, i + 8192));
    packet.pcmBase64 = btoa(raw);
  }
  return packet;
}

export function available(r, now) {
  return r.nextOrder > r.ackedOrder + 1 && (!r.flight || now >= r.flight.until) &&
    (r.state !== 'stopped' || now < r.deadline);
}

export function reserve(r, rows, now) {
  if (!available(r, now)) return null;
  const { recordingId, host, startedAtMs } = r;
  const batch = { v: 2, type: 'batch', recordingId, host, startedAtMs, packets: [] };
  let size = jsonSize(batch);
  for (const row of rows) {
    if (batch.packets.length === LIMIT.packets) break;
    if (row.recordingId !== recordingId || row.order !== r.ackedOrder + batch.packets.length + 1) {
      throw new Error('Нарушен порядок пакетов');
    }
    const packet = wire(row);
    size += jsonSize(packet) + Number(batch.packets.length > 0);
    if (size > LIMIT.batch) break;
    batch.packets.push(packet);
  }
  if (!batch.packets.length) throw new Error('Пакет превышает размер отправки');
  const last = batch.packets.at(-1).order;
  r.flight = { last, until: now + LIMIT.flight };
  r.sentOrder = Math.max(last, r.sentOrder);
  return batch;
}

export function accept(r, ack, rows, now) {
  if (!r || ack?.type !== 'ack' || ack.v !== 2 || ack.recordingId !== r.recordingId ||
      !Number.isSafeInteger(ack.acceptedBytes) || ack.acceptedBytes < 0 ||
      !Number.isSafeInteger(ack.ackedOrder) || ack.ackedOrder <= r.ackedOrder ||
      ack.ackedOrder > r.sentOrder) return false;
  if (rows.length !== ack.ackedOrder - r.ackedOrder ||
      rows.some((p, i) => p.recordingId !== r.recordingId || p.order !== r.ackedOrder + i + 1)) {
    throw new Error('Подтверждение не совпадает с очередью');
  }
  r.ackedOrder = ack.ackedOrder;
  r.bytes -= rows.reduce((total, p) => total + p.bytes, 0);
  r.lifetimePcmBytes ??= ack.acceptedBytes + r.bytes;
  r.lastOnline = now;
  r.flight = null;
  return true;
}

export function startPacket(ts) {
  return { kind: 'event', trackId: '', ts, latestTs: ts, sampleRate: 0, payload: { event: 'start' } };
}

export function stopPacket(ts) {
  return { kind: 'stop', trackId: '', ts, latestTs: ts, sampleRate: 0 };
}

export function autoStop(r, now) {
  if (r.state === 'stopped') return null;
  if (r.state === 'detached') return now >= r.lastSeen + LIMIT.rejoin ? r.lastSeen : null;
  if (now >= r.lastOnline + LIMIT.offline) return r.lastOnline + LIMIT.offline;
  return null;
}

function request(req) {
  return new Promise((resolve, reject) => {
    req.onsuccess = () => resolve(req.result);
    req.onerror = () => reject(req.error);
  });
}

let db;
function open() {
  if (!db) {
    const req = indexedDB.open('notetaker', 2);
    req.onupgradeneeded = () => {
      const database = req.result;
      if (!database.objectStoreNames.contains('recordings')) {
        database.createObjectStore('recordings', { keyPath: 'recordingId' });
      }
      if (!database.objectStoreNames.contains('packets')) {
        database.createObjectStore('packets', { keyPath: ['recordingId', 'order'] });
      }
    };
    db = request(req).catch(error => { db = null; throw error; });
  }
  return db;
}

// Keep all decisions, including profile accounting, inside the same IDB transaction.
// Only await IDB requests here. Native Messaging runs after oncomplete.
async function transact(fn, mode = 'readwrite') {
  const database = await open();
  const tx = database.transaction(['recordings', 'packets'], mode);
  const done = new Promise((resolve, reject) => {
    tx.oncomplete = resolve;
    tx.onabort = () => reject(tx.error || new Error('Операция очереди отменена'));
  });
  try {
    const records = tx.objectStore('recordings');
    const result = await fn(records, tx.objectStore('packets'), await request(records.getAll()));
    await done;
    return result;
  } catch (error) {
    try { tx.abort(); } catch { /* already closed */ }
    await done.catch(() => {});
    throw error;
  }
}

const range = (id, end = Number.MAX_SAFE_INTEGER) => IDBKeyRange.bound([id, 1], [id, end]);

export const outbox = {
  list: () => transact((_, __, all) => all, 'readonly'),

  update(id, edit) {
    return transact((records, packets, all) => {
      const r = all.find(rec => rec.recordingId === id);
      if (!r) return;
      edit(r, packet => packets.add(append(r, all, packet)));
      records.put(r);
      return r;
    });
  },

  start(r) {
    return transact((records, packets, all) => {
      if (all.some(rec => rec.state !== 'stopped' && rec.tabId === r.tabId)) {
        throw new Error('В этой вкладке уже есть запись');
      }
      records.add(r);
      packets.add(append(r, [...all, r], startPacket(r.startedAtMs)));
      records.put(r);
      return r;
    });
  },

  batch(id, now) {
    return transact(async (records, packets, all) => {
      const r = all.find(rec => rec.recordingId === id);
      if (!r || !available(r, now)) return null;
      const batch = reserve(r, await request(packets.getAll(range(id), LIMIT.packets)), now);
      records.put(r);
      return batch;
    });
  },

  ack(ack, now) {
    return transact(async (records, packets, all) => {
      const r = all.find(rec => rec.recordingId === ack.recordingId);
      if (!r || !Number.isSafeInteger(ack.ackedOrder) ||
          ack.ackedOrder <= r.ackedOrder || ack.ackedOrder > r.sentOrder) return false;
      const keys = range(r.recordingId, ack.ackedOrder);
      if (!accept(r, ack, await request(packets.getAll(keys)), now)) return false;
      packets.delete(keys);
      if (r.state === 'stopped' && r.ackedOrder === r.nextOrder - 1) records.delete(r.recordingId);
      else records.put(r);
      return true;
    });
  },
};
