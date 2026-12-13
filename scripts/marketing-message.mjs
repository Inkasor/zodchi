import { readFileSync } from 'node:fs';
import { posix, win32 } from 'node:path';

const INTENTS = ['pain', 'benefit', 'proof', 'method', 'action'];

const isObject = (value) => value !== null && typeof value === 'object' && !Array.isArray(value);
const isText = (value) => typeof value === 'string' && value.trim() !== '';

export function message(c, file) {
  try {
    if (!isObject(c) || !Object.hasOwn(c, 'message')) return [];
    return check(c, file);
  } catch {
    return ['Сообщение: не удалось проверить из-за некорректных данных.'];
  }
}

function check(c, file) {
  const path = c.message;
  if (!isText(path) || posix.isAbsolute(path) || win32.isAbsolute(path)) {
    return ['Сообщение: поле message должно быть относительным путём к JSON-файлу.'];
  }

  let script;
  try {
    script = JSON.parse(readFileSync(file(path), 'utf8').replace(/^\uFEFF/, ''));
  } catch {
    return ['Сообщение: файл сценария недоступен или содержит некорректный JSON.'];
  }
  if (!isObject(script)) return ['Сообщение: сценарий должен быть JSON-объектом.'];

  const gaps = [];

  for (const [key, source] of [['promise', 'offer'], ['style', 'style'], ['action', 'action']]) {
    if (!isText(script[key])) {
      gaps.push(`Сценарий: поле ${key} должно быть непустой строкой.`);
    } else if (script[key] !== c[source]) {
      gaps.push(`Сценарий: поле ${key} не совпадает с полем ${source}.`);
    }
  }

  const review = isObject(c.review) ? c.review : {};
  if (review.script !== path) {
    gaps.push('Проверка: review.script не совпадает с message.');
  }

  const frames = Array.isArray(script.frames) ? Array.from(script.frames) : [];
  if (frames.length === 0) {
    gaps.push('Сценарий: frames должен быть непустым массивом.');
  }

  const boards = Array.isArray(c.boards) ? Array.from(c.boards) : [];
  const reviewed = Array.isArray(review.boards) ? Array.from(review.boards) : [];

  if (boards.length === 0 || !boards.every(isText)) {
    gaps.push('Раскадровка: boards должен быть непустым массивом непустых имён.');
  }
  if (reviewed.length === 0 || !reviewed.every(isText)) {
    gaps.push('Проверка: review.boards должен быть непустым массивом непустых имён.');
  }
  if (boards.length !== reviewed.length || boards.some((board, i) => board !== reviewed[i])) {
    gaps.push('Проверка: review.boards не совпадает с boards по составу или порядку.');
  }
  if (boards.length !== frames.length || boards.some((board, i) => board !== frames[i]?.board)) {
    gaps.push('Раскадровка: boards не соответствует frames[].board по количеству или порядку.');
  }
  if (new Set(boards).size !== boards.length) {
    gaps.push('Раскадровка: имена в boards должны быть уникальными.');
  }

  const names = new Set([...boards, ...reviewed, ...frames.map((frame) => frame?.board)].filter(isText));
  for (const name of names) {
    try {
      file(name);
    } catch {
      gaps.push(`Раскадровка: файл «${name}» недоступен.`);
    }
  }

  const claims = Array.isArray(c.claims) ? c.claims : [];
  const labels = new Set(claims.map((claim) => claim?.label).filter(isText));

  frames.forEach((frame, i) => {
    const title = `Кадр ${i + 1}`;
    if (!isObject(frame)) {
      gaps.push(`${title}: должен быть объектом.`);
      return;
    }
    for (const key of ['intent', 'benefit', 'visible', 'board']) {
      if (!isText(frame[key])) gaps.push(`${title}: поле ${key} должно быть непустой строкой.`);
    }
    if (!INTENTS.includes(frame.intent)) {
      gaps.push(`${title}: intent должен быть одним из: ${INTENTS.join(', ')}.`);
    }
    if (frame.intent === 'proof' && !Object.hasOwn(frame, 'claim')) {
      gaps.push(`${title}: для proof требуется поле claim.`);
    } else if (Object.hasOwn(frame, 'claim') && !labels.has(frame.claim)) {
      gaps.push(`${title}: claim не соответствует ни одному claims[].label.`);
    }
  });

  if (frames.length > 0) {
    const intents = frames.map((frame) => frame?.intent);
    if (intents[0] !== 'pain') gaps.push('Сценарий: первый кадр должен иметь intent pain.');
    if (intents.at(-1) !== 'action') gaps.push('Сценарий: последний кадр должен иметь intent action.');

    const proof = intents.indexOf('proof');
    if (proof === -1) {
      gaps.push('Сценарий: нужен хотя бы один кадр proof.');
    } else if (!intents.slice(0, proof).includes('benefit')) {
      gaps.push('Сценарий: перед первым proof нужен хотя бы один кадр benefit.');
    }
  }

  return gaps;
}
