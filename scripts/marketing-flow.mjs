import { createHash } from 'node:crypto';
import { createReadStream, mkdirSync, readFileSync, realpathSync, statSync } from 'node:fs';
import { writeFile } from 'node:fs/promises';
import path from 'node:path';
import { brief } from './marketing-brief.mjs';
import { message } from './marketing-message.mjs';
import { claims } from './marketing-claims.mjs';
import { review } from './marketing-review.mjs';
import { art } from './marketing-art.mjs';
import { story } from './marketing-story.mjs';
import { presenter } from './marketing-presenter.mjs';
import { languages } from './marketing-languages.mjs';
import { publish } from './marketing-publish.mjs';
import { metrics } from './marketing-metrics.mjs';
import { assemble } from './marketing-assemble.mjs';

const isObject = (value) => value !== null && typeof value === 'object' && !Array.isArray(value);
const isOutside = (base, target) => {
  const rel = path.relative(base, target);
  return rel === '..' || rel.startsWith(`..${path.sep}`) || path.isAbsolute(rel);
};

function fileResolver(base, used) {
  return (name) => {
    if (typeof name !== 'string' || !name.trim() || name.includes('\0')) throw new Error('Не указано имя файла');
    const target = path.resolve(base, name);
    if (path.isAbsolute(name) || /^[a-z]:/i.test(name) || isOutside(base, target)) {
      throw new Error(`Небезопасный путь: ${name}`);
    }
    let real, stats;
    try {
      real = realpathSync.native(target);
      stats = statSync(real);
    } catch (cause) {
      throw new Error(`Файл не найден или недоступен: ${name}`, { cause });
    }
    if (isOutside(base, real)) throw new Error(`Ссылка ведёт за пределы кампании: ${name}`);
    if (!stats.isFile() || !stats.size) throw new Error(`Нужен непустой обычный файл: ${name}`);
    used.add(real);
    return real;
  };
}


function production(c, file) {
  const gaps = [];
  const check = (label, name) => {
    try { file(name); } catch (error) { gaps.push(`${label}: ${error.message}`); }
  };
  if (!c.shots.length) gaps.push('Нет ни одного кадра');
  c.shots.forEach((shot, i) => {
    const label = `Кадр ${i + 1}`;
    if (!Number.isInteger(shot?.seconds) || shot.seconds <= 0) {
      gaps.push(`${label}: seconds должно быть положительным целым числом`);
    }
    check(label, shot?.file);
  });
  check('Аудио', c.audio);
  return gaps;
}

const checks = Object.entries({ brief, claims, art, story, production, presenter, languages, publish, metrics });

function runStage([name, check], c, file) {
  try {
    const gaps = check(c, file);
    if (!Array.isArray(gaps)) throw new Error('Проверка не вернула список пробелов');
    return { name, gaps };
  } catch (error) {
    return { name, gaps: [`Ошибка проверки: ${error?.message ?? error}`] };
  }
}

async function sha256(filename) {
  const hash = createHash('sha256');
  for await (const chunk of createReadStream(filename)) hash.update(chunk);
  return hash.digest('hex');
}

const hashAll = (base, files) => Promise.all([...files].sort().map(async (filename) => ({
  file: path.relative(base, filename).replaceAll('\\', '/'),
  sha256: await sha256(filename),
})));

export async function flow(action, input, out) {
  if (!['status', 'preview'].includes(action)) throw new Error(`Неизвестное действие: ${action}`);
  if (action === 'status' && out !== undefined) throw new Error('Для status выходной каталог не нужен');
  if (action === 'preview' && !out) throw new Error('Для preview укажите новый выходной каталог');

  const campaign = path.resolve(input);
  const bytes = readFileSync(campaign);
  const c = JSON.parse(bytes.toString('utf8').replace(/^\uFEFF/, ''));
  if (!isObject(c) || typeof c.revision !== 'string' || !c.revision.trim() || !isObject(c.approvals) || !Array.isArray(c.shots)) {
    throw new Error('Кампания должна содержать строку revision, объект approvals и массив shots');
  }
  const base = realpathSync.native(path.dirname(campaign));
  const used = new Set();
  const file = fileResolver(base, used);
  const stages = checks.map((entry) => runStage(entry, c, file));
  const guided = Object.hasOwn(c, 'message');
  if (guided) stages.splice(2, 0, runStage(['message', message], c, file));
  const status = { revision: c.revision, stages, next: stages.find((s) => s.gaps.length)?.name ?? null };
  if (Object.hasOwn(c, 'review')) {
    status.review = review(c, file);
    const pending = status.review.next;
    const publish = stages.find(s => s.name === 'publish');
    if (pending) publish.gaps.push(`Не завершена художественная приёмка — ${pending}`);
    if (c.review?.edit !== c.master) publish.gaps.push('Для публикации укажите тот же файл, что и для приёмки монтажа');
    if (!['brief', 'claims', 'message'].includes(status.next)) {
      status.next = pending ? 'review.' + pending : stages.find(s => s.gaps.length)?.name ?? null;
    }
  }
  if (guided) {
    const stop = ['brief','claims','message'].includes(status.next) ||
      !status.review || ['script','boards'].includes(status.review.next);
    if (stop) {
      const reason = 'Сначала проверьте посыл и утвердите сценарий и кадры — ' + status.next;
      stages.find(s => s.name === 'publish').gaps.push(reason);
      if (action === 'preview') throw new Error(reason);
    }
  }
  if (action === 'status') return status;

  const dir = path.resolve(out);
  try {
    mkdirSync(dir);
  } catch (cause) {
    throw new Error(`Не удалось создать новый каталог (он не должен существовать): ${dir}`, { cause });
  }
  const result = await assemble(c, file, dir);
  const produced = [path.join(dir, 'preview.mp4')];
  const report = {
    ...status,
    result: result ?? null,
    timestamp: new Date().toISOString(),
    hashes: {
      campaign: createHash('sha256').update(bytes).digest('hex'),
      media: await hashAll(base, used),
      preview: await hashAll(dir, produced),
    },
  };
  await writeFile(path.join(dir, 'report.json'), `${JSON.stringify(report, null, 2)}\n`, { flag: 'wx' });
  return report;
}
