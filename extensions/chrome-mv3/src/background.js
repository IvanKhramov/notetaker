import { outbox, recording, stopPacket, autoStop, LIMIT, available } from './outbox.js';

const HOST = 'com.notetaker.browser_bridge';
const offscreenUrl = chrome.runtime.getURL('src/offscreen.html');
const popupUrl = chrome.runtime.getURL('src/popup.html');
const expired = r => r.state === 'stopped' && Date.now() >= r.deadline;
const pending = r => r.nextOrder - r.ackedOrder - 1;
const active = r => r.state !== 'stopped';
const errorText = e => e?.message || 'Ошибка расширения';
const notice = text => chrome.storage.session.set({ notice: text });
const fail = error => notice(errorText(error));

function site(url) {
  if (!url) return null;
  const { protocol, hostname, pathname } = new URL(url);
  if (protocol !== 'https:' ||
      !(/(^|\.)ktalk\.ru$/.test(hostname) || ['meet.google.com', 'telemost.yandex.ru'].includes(hostname))) return null;
  return { host: hostname, room: pathname };
}

async function badge(rows) {
  const text = rows.some(r => r.state === 'live') ? 'REC' :
    rows.some(active) ? 'Ⅱ' : rows.length ? String(rows.reduce((n, r) => n + pending(r), 0)) : '';
  await chrome.action.setBadgeBackgroundColor({ color: text === 'REC' ? '#A7372A' : '#465D4F' });
  await chrome.action.setBadgeText({ text });
}

async function content(r, type, fields = {}) {
  const result = await chrome.tabs.sendMessage(r.tabId, {
    target: 'content', type, recordingId: r.recordingId, tabAudio: r.tabAudio, ...fields,
  }, { documentId: r.documentId });
  if (!result?.ok) throw new Error(result?.error || 'Обновите вкладку звонка');
}

let creating;
async function offscreen(r, type, fields) {
  if (!(await chrome.runtime.getContexts({ documentUrls: [offscreenUrl] })).length) {
    if (type === 'close') return;
    creating ??= chrome.offscreen.createDocument({
      url: 'src/offscreen.html', reasons: ['USER_MEDIA'],
      justification: 'Запись звука вкладки по кнопке и воспроизведение в наушниках',
    }).finally(() => { creating = null; });
    await creating;
  }
  const result = await chrome.runtime.sendMessage({ target: 'offscreen', type, recordingId: r.recordingId, ...fields });
  if (!result?.ok) throw new Error(result?.error || 'Ошибка захвата вкладки');
}

async function closeInputs(r, ts, discard = false) {
  const calls = [content(r, 'close', { ts, discard })];
  if (r.tabAudio) calls.push(offscreen(r, 'close', { ts, discard }));
  const results = await Promise.allSettled(calls);
  if (results.some(result => result.status === 'rejected') && !discard) {
    await notice('Связь с вкладкой потеряна. Последний фрагмент мог не сохраниться.');
  }
}

function event(name, ts) {
  return { kind: 'event', trackId: '', ts, latestTs: ts, sampleRate: 0, payload: { event: name } };
}

async function finish(r, ts, discard = false) {
  await closeInputs(r, ts, discard);
  await outbox.update(r.recordingId, (rec, add) => {
    if (active(rec)) add(stopPacket(ts));
  });
  drain();
}

async function detach(r) {
  if (r.state === 'detached' || !active(r)) return;
  await closeInputs(r, Date.now(), true);
  await outbox.update(r.recordingId, rec => {
    if (!active(rec) || rec.documentId !== r.documentId) return;
    if (rec.state === 'paused') rec.lastSeen = Date.now();
    rec.state = 'detached';
    rec.tabAudio = false;
  });
  drain();
}

let port, online = false, lastPing = 0, awaitingPong = false, retryAfter = 0, timer;
function connect(now) {
  if (now < retryAfter) return;
  if (port && awaitingPong && now - lastPing >= 10000) {
    port.disconnect();
    port = null;
    online = false;
    notice('Notetaker не отвечает');
  }
  if (!port) {
    const native = chrome.runtime.connectNative(HOST);
    port = native;
    native.onDisconnect.addListener(() => {
      const reason = chrome.runtime.lastError?.message;
      if (port !== native) return;
      port = null;
      online = false;
      retryAfter = Date.now() + 10000;
      notice(reason ? 'Notetaker недоступен. Проверьте установку Native Messaging Host.' : 'Связь с Notetaker прервана.');
      drain();
    });
    native.onMessage.addListener(message => {
      if (native !== port || message?.v !== 2) return;
      if (message.type === 'pong') {
        awaitingPong = false;
        online = message.status === 'ok' || message.status === 'ready';
        notice(online ? '' : 'Notetaker не готов к записи');
        if (online) refreshLease().then(drain).catch(fail);
      } else if (message.type === 'ack') {
        outbox.ack(message, Date.now()).then(changed => {
          if (changed) drain();
        }).catch(fail);
      }
    });
    lastPing = 0;
  }
  if (now - lastPing >= 30000) {
    awaitingPong = true;
    port.postMessage({ v: 2, type: 'ping' });
    lastPing = now;
  }
}

async function refreshLease() {
  const now = Date.now();
  for (const r of await outbox.list()) {
    if (active(r)) await outbox.update(r.recordingId, rec => { rec.lastOnline = now; });
  }
}

let draining = false, again = false;
async function drain() {
  if (draining) { again = true; return; }
  draining = true;
  clearTimeout(timer);
  try {
    const rows = await outbox.list();
    const now = Date.now();
    await badge(rows);
    if (!rows.some(r => !expired(r))) {
      port?.disconnect();
      port = null;
      online = false;
      return;
    }
    timer = setTimeout(drain, 10000);
    for (const r of rows) {
      const end = autoStop(r, now);
      if (end !== null) await finish(r, end, true);
      else if (r.state === 'live' && now - r.lastSeen > 30000) await detach(r);
    }
    connect(now);
    if (!online || !port) return;
    for (const r of rows) {
      if (!available(r, now)) continue;
      const batch = await outbox.batch(r.recordingId, now);
      if (batch) port?.postMessage(batch);
    }
  } catch (e) {
    await fail(e);
  } finally {
    draining = false;
    if (again) { again = false; drain(); }
  }
}

const cutoffs = new Map();

async function receive(message, sender) {
  const { recordingId, type, packet } = message;
  const fromTab = sender.url === offscreenUrl;
  const origin = site(sender.url);
  if (type === 'identify' && origin && sender.frameId === 0) return { documentId: sender.documentId };
  const now = Date.now();
  let authorized = false;
  try {
    const row = await outbox.update(recordingId, (r, add) => {
      if (!active(r) || (fromTab ? !r.tabAudio :
        !origin || sender.tab?.id !== r.tabId || sender.frameId !== 0 || r.documentId !== sender.documentId ||
        origin.host !== r.host || origin.room !== r.room)) throw new Error('Сеанс завершён');
      authorized = true;
      if (type === 'detach' || type === 'ended') return;
      if (r.state !== 'live' || autoStop(r, now) !== null) throw new Error('Приём остановлен');
      if (!fromTab) r.lastSeen = now;
      if (type === 'heartbeat') return;
      if (type === 'warning') {
        r.warning = 'Браузер не отдаёт часть дорожек. Доступен захват вкладки.';
        add({ kind: 'quality', trackId: '', ts: now, latestTs: now, sampleRate: 0,
          payload: { reason: 'track-unavailable' } });
        return;
      }
      if (type !== 'packet' || packet?.kind !== 'audio' || packet.sampleRate !== 16000 ||
          !Array.isArray(packet.pcm) || !packet.pcm.length || packet.pcm.length > 32000 ||
          packet.pcm.length % 2 || !Number.isFinite(packet.ts) || !Number.isFinite(packet.latestTs) ||
          (fromTab ? packet.trackId !== 'tab-mix' : !/^(mic|remote)-\d+$/.test(packet.trackId) ||
            (r.tabAudio && packet.trackId.startsWith('remote-')))) throw new Error('Некорректные аудиоданные');
      const cutoff = cutoffs.get(r.recordingId);
      if (cutoff !== undefined && packet.latestTs > cutoff) {
        const count = Math.floor((cutoff - packet.ts) * 16);
        if (count <= 0) return;
        packet.pcm = packet.pcm.slice(0, count * 2);
        packet.latestTs = packet.ts + count / 16;
        packet.payload.spans = packet.payload.spans.filter(s => s.offsetSamples < count);
      }
      const pcm = Uint8Array.from(packet.pcm).buffer;
      add({ ...packet, pcm });
      if (!packet.trackId.startsWith('mic-')) r.source = packet.payload.spans.at(-1).source;
    });
    if (!row) throw new Error('Сеанс завершён');
    if (type === 'detach' || type === 'ended') await detach(row);
    drain();
    return { ok: true };
  } catch (error) {
    if (authorized && (type === 'packet' || type === 'warning')) {
      const row = (await outbox.list()).find(r => r.recordingId === recordingId);
      if (row?.state === 'live') await finish(row, autoStop(row, now) ?? now, true);
    }
    throw error;
  }
}

async function inspect(tabId) {
  const tab = await chrome.tabs.get(tabId);
  const origin = site(tab.url);
  const probe = origin && await chrome.tabs.sendMessage(tabId, { target: 'content', type: 'probe' },
    { frameId: 0 }).catch(() => null);
  const rows = await outbox.list();
  const current = rows.find(r => active(r) && r.tabId === tabId);
  const sameRoom = current && current.host === origin?.host && current.room === origin?.room;
  const rejoin = !current && origin && rows.find(r => r.state === 'detached' &&
    r.host === origin.host && r.room === origin.room && Date.now() - r.lastSeen < LIMIT.rejoin);
  return { origin, probe, rows, current, sameRoom, rejoin };
}

async function popup({ type, tabId, ts }) {
  if (type === 'retry') {
    for (const r of await outbox.list()) {
      if (expired(r)) await outbox.update(r.recordingId, rec => { rec.deadline = Date.now() + LIMIT.grace; });
    }
    retryAfter = 0;
    drain();
    return { ok: true };
  }
  if (type === 'stop' || type === 'pause') {
    const rows = await outbox.list();
    const current = rows.find(r => active(r) && r.tabId === tabId);
    if (!current) throw new Error('Запись уже завершена');
    const id = current.recordingId;
    cutoffs.set(id, ts);
    try {
      if (type === 'stop') await finish(current, ts);
      else if (current.state === 'live') {
        await closeInputs(current, ts);
        await outbox.update(id, (r, add) => {
          add(event('pause', ts));
          r.state = 'paused';
          r.tabAudio = false;
        }).catch(async error => { await finish(current, ts, true); throw error; });
        drain();
      }
    } finally {
      cutoffs.delete(id);
    }
    return { ok: true };
  }
  const { origin, probe, rows, current, sameRoom, rejoin } = await inspect(tabId);
  if (type === 'status') {
    return {
      host: origin?.host, connected: probe?.connected, ready: !!probe?.documentId,
      state: current?.state || (rejoin && 'detached'), source: current?.source,
      canResume: !!(sameRoom || rejoin), canStop: !!current, tabAudio: current?.tabAudio, online,
      pending: rows.reduce((n, r) => n + pending(r), 0), expired: rows.some(expired),
      warning: current?.warning || (await chrome.storage.session.get('notice')).notice,
    };
  }
  if (['start', 'resume', 'tab'].includes(type)) {
    if (!origin || !probe?.documentId || (current && !sameRoom)) throw new Error('Обновите вкладку звонка');
    let r = current || (type === 'resume' && rejoin);
    if (type === 'resume' && (!r || autoStop(r, Date.now()) !== null)) throw new Error('Время возврата истекло');
    const tabAudio = type === 'tab';
    const streamId = tabAudio && await chrome.tabCapture.getMediaStreamId({ targetTabId: tabId })
      .catch(() => { throw new Error('Откройте расширение кнопкой на панели вкладки звонка и повторите захват.'); });
    if (r) {
      if (r.state === 'live') await closeInputs(r, ts);
      r = await outbox.update(r.recordingId, (rec, add) => {
        add(event(tabAudio ? 'tab' : 'resume', ts));
        if (rec.state === 'detached') rec.lastOnline = ts;
        Object.assign(rec, { tabId, documentId: probe.documentId, state: 'live', lastSeen: ts,
          source: 'unknown', warning: '', tabAudio });
      });
    } else {
      r = recording(crypto.randomUUID(), origin.host, tabId, probe.documentId, origin.room, ts);
      r.tabAudio = tabAudio;
      await outbox.start(r);
    }
    try {
      if (tabAudio) await offscreen(r, 'start', { streamId });
      await content(r, 'start');
    } catch (error) {
      await finish(r, Date.now(), true);
      throw error;
    }
  } else throw new Error('Запись уже изменилась. Обновите окно.');
  drain();
  return { ok: true };
}

chrome.runtime.onMessage.addListener((message, sender, reply) => {
  if (message.target === 'offscreen' || sender.id !== chrome.runtime.id) return;
  const action = sender.url === popupUrl ? popup(message) : receive(message, sender);
  action.then(reply, error => {
    fail(error);
    reply({ error: errorText(error) });
  });
  return true;
});
function leave(tabId) {
  outbox.list().then(rows => Promise.all(rows.filter(r => r.tabId === tabId && active(r)).map(detach))).catch(fail);
}
chrome.tabs.onRemoved.addListener(leave);
chrome.tabs.onUpdated.addListener((tabId, change) => {
  if (change.status === 'loading') leave(tabId);
});
chrome.alarms.onAlarm.addListener(alarm => { if (alarm.name === 'outbox') drain(); });
chrome.alarms.create('outbox', { periodInMinutes: 1 });
drain();
