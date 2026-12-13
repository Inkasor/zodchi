import { openSync, readSync, closeSync } from 'node:fs';
import { createHash } from 'node:crypto';

const filled = v => typeof v === 'string' && v.trim() !== '';

// Читает файл частями, чтобы не держать всё видео в памяти.
function hashFile(path) {
  const hash = createHash('sha256');
  const chunk = Buffer.alloc(1 << 20);
  const fd = openSync(path, 'r');
  try {
    for (let n; (n = readSync(fd, chunk, 0, chunk.length, null)) > 0;) hash.update(chunk.subarray(0, n));
  } finally {
    closeSync(fd);
  }
  return hash.digest('hex');
}

export function review(c, file) {
  const r = c?.review;
  const sources = {
    script: [r?.script],
    boards: Array.isArray(r?.boards) ? Array.from(r.boards) : [],
    motion: [r?.motion?.wide, r?.motion?.vertical],
    edit: [r?.edit],
  };
  const upstream = [];
  const stages = [];
  let blocker = null;

  for (const [name, names] of Object.entries(sources)) {
    const gaps = [];
    if (blocker) gaps.push(`Не принят предыдущий этап: ${blocker}`);
    if (!filled(c?.revision)) gaps.push('Не указана ревизия');
    if (!names.length) gaps.push('Не указаны файлы этапа');

    const files = [];
    for (const source of names) {
      if (!filled(source)) {
        gaps.push('Не указано имя файла');
        continue;
      }
      try {
        files.push([source, hashFile(file(source))]);
      } catch {
        gaps.push(`Файл недоступен: ${source}`);
      }
    }
    const complete = names.length > 0 && files.length === names.length;
    if (name === 'motion' && complete && files[0][1] === files[1][1]) {
      gaps.push('У горизонтальной и вертикальной проб одинаковое содержимое');
    }

    const inputs = [c?.revision, name, upstream, files];
    if (name === 'script' && c && Object.hasOwn(c, 'message')) {
      inputs.push(c.audience, c.pain, c.hook, c.offer, c.action, c.style, c.claims);
      for (const claim of Array.isArray(c.claims) ? c.claims : []) {
        try { inputs.push(hashFile(file(claim?.source))); }
        catch { gaps.push('Недоступно подтверждение тезиса'); }
      }
    }
    const digest = complete && filled(c?.revision) && upstream.every(Boolean)
      ? createHash('sha256').update(JSON.stringify(inputs)).digest('hex')
      : null;
    if (!digest) gaps.push('Невозможно вычислить digest: нет ревизии или исходных файлов этапа либо предыдущих этапов');
    upstream.push(digest);

    const decision = r?.decisions?.[name];
    if (!decision) {
      gaps.push('Нет решения по этапу');
    } else {
      if (digest && decision.digest !== digest) gaps.push('Решение устарело: digest не совпадает');
      if (!filled(decision.by)) gaps.push('Не указано, кто принял решение (by)');
      if (decision.state === 'rejected') {
        gaps.push(filled(decision.note)
          ? `Отклонено${filled(decision.by) ? ` (${decision.by})` : ''}: ${decision.note}`
          : 'Отклонено без обязательного замечания');
      } else if (decision.state !== 'accepted') {
        gaps.push('Недопустимое состояние решения');
      }
    }

    if (gaps.length) blocker ??= name;
    stages.push({ name, digest, gaps });
  }

  return { next: blocker, stages };
}
