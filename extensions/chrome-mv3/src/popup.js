const byId = id => document.getElementById(id);
const sources = { bridge: 'Контур.Толк · мост', jingle: 'Контур.Толк · Jingle',
  'single-remote': 'Один собеседник', dom: 'Интерфейс (?)', unknown: 'Не определены' };
const labels = { live: 'Идёт запись', paused: 'Запись на паузе', detached: 'Звонок прерван' };
const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
let busy = false, error = '', revision = 0;

function note(text) {
  byId('notice').textContent = text || '';
  byId('notice').hidden = !text;
}

async function refresh() {
  if (busy) return;
  const request = ++revision;
  try {
    const s = await chrome.runtime.sendMessage({ type: 'status', tabId: tab.id });
    if (request !== revision) return;
    if (s.error) throw new Error(s.error);
    byId('status').textContent = labels[s.state] || (s.connected ? 'Звонок активен' : 'Запись выключена');
    byId('call').textContent = s.host ? s.host + (s.connected ? ' · звонок активен' : ' · звонок не обнаружен') :
      'Откройте Контур.Толк, Google Meet или Яндекс Телемост';
    byId('source').textContent = s.tabAudio ? 'Общий звук вкладки' : (sources[s.source] || 'Нет данных');
    byId('queue').textContent = s.pending + ' пак.';
    byId('connection').textContent = s.online ? 'Подключено' : s.pending || s.state ? 'Нет связи' : 'Ожидание';
    byId('connection').classList.toggle('online', s.online);
    byId('start').hidden = !s.ready || !!s.state;
    byId('resume').hidden = !s.ready || !s.canResume || !['paused', 'detached'].includes(s.state);
    byId('pause').hidden = s.state !== 'live';
    byId('stop').hidden = !s.canStop;
    byId('tab').hidden = byId('hint').hidden = !s.ready || s.tabAudio || ['paused', 'detached'].includes(s.state);
    byId('retry').hidden = !s.pending || (s.online && !s.expired);
    note(error || (s.host && !s.ready && 'Обновите вкладку после установки расширения.') ||
      (s.expired && 'Автоотправка приостановлена. Пакеты сохранены на устройстве.') || s.warning);
  } catch (e) { note(e.message); }
}

const buttons = document.querySelectorAll('button');
for (const button of buttons) {
  button.addEventListener('click', async event => {
    const ts = Math.round(performance.timeOrigin + event.timeStamp);
    busy = true;
    revision++;
    error = '';
    for (const b of buttons) b.disabled = true;
    try {
      const result = await chrome.runtime.sendMessage({ type: button.id, tabId: tab.id, ts });
      if (!result?.ok) error = result?.error || 'Не удалось выполнить действие';
    } catch (e) { error = e.message; }
    busy = false;
    for (const b of buttons) b.disabled = false;
    await refresh();
  });
}
await refresh();
setInterval(refresh, 1500);
