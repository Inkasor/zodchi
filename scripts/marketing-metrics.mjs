
const HOSTS = new Set(['youtube.com', 'www.youtube.com', 'm.youtube.com', 'youtu.be']);

const isObject = (v) => v !== null && typeof v === 'object' && !Array.isArray(v);
const isText = (v) => typeof v === 'string' && v.trim() !== '';

function isYouTube(value) {
  if (!isText(value) || !URL.canParse(value)) return false;
  const { protocol, hostname, pathname } = new URL(value);
  return protocol === 'https:' && HOSTS.has(hostname) && pathname !== '/';
}

export function metrics(c, file) {
  const gaps = [];
  const need = (ok, message) => { if (!ok) gaps.push(message); };

  need(isText(c?.revision), 'Не указана ревизия (revision).');
  const m = c?.metrics;
  if (!isObject(m)) return [...gaps, 'Нет метрик (metrics).'];
  need(isYouTube(m.url), 'Нужна HTTPS-ссылка на видео YouTube (url).');
  need(Number.isSafeInteger(m.views) && m.views > 0, 'Число просмотров (views) должно быть целым и больше 0.');
  need(Number.isFinite(m.retention30) && m.retention30 >= 0 && m.retention30 <= 100, 'Удержание (retention30) должно быть числом от 0 до 100.');
  need(Number.isFinite(m.watchMinutes) && m.watchMinutes > 0, 'Время просмотра (watchMinutes) должно быть больше 0.');
  need(Array.isArray(m.variants) && m.variants.length > 0, 'Нет вариантов (variants).');
  const names = new Set();
  for (const [i, v] of (Array.isArray(m.variants) ? m.variants : []).entries()) {
    const name = isText(v?.name) ? v.name.trim() : '';
    need(name && !names.has(name), `Вариант ${i + 1}: название (name) пустое или повторяется.`);
    need(Number.isFinite(v?.watchMinutes) && v.watchMinutes >= 0, `Вариант ${i + 1}: watchMinutes должно быть числом не меньше 0.`);
    names.add(name);
  }
  return gaps;
}
