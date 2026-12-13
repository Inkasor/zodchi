import { readFileSync } from 'node:fs';

const isText = (v) => typeof v === 'string' && v.trim() !== '';

export function publish(c, file) {
  const gaps = [];
  const resolve = (name, label) => {
    if (!isText(name)) {
      gaps.push(`${label}: не указано имя файла`);
      return null;
    }
    try {
      return file(name);
    } catch {
      gaps.push(`${label}: файл отсутствует, пуст или небезопасен`);
      return null;
    }
  };

  if (!isText(c?.revision)) gaps.push('Не указана ревизия (revision)');
  else if (c.approvals?.publish !== c.revision) gaps.push('Нет одобрения публикации для текущей ревизии (approvals.publish)');

  resolve(c?.master, 'Мастер-файл (master)');
  resolve(c?.thumbnail, 'Обложка (thumbnail)');
  const path = resolve(c?.metadata, 'Метаданные (metadata)');
  if (!path) return gaps;
  try {
    const meta = JSON.parse(readFileSync(path, 'utf8'));
    if (!isText(meta?.title)) gaps.push('Метаданные: не заполнено название (title)');
    if (!isText(meta?.description)) gaps.push('Метаданные: не заполнено описание (description)');
    if (meta?.privacyStatus !== 'private') gaps.push('Метаданные: privacyStatus должен быть "private"');
  } catch {
    gaps.push('Метаданные: не удалось прочитать JSON');
  }
  return gaps;
}
