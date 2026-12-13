import { win32 } from 'node:path';

const isText = (value) => typeof value === 'string' && value.trim() !== '';

export function presenter(c, file) {
  const gaps = [];
  const requireFile = (name, label) => {
    if (!isText(name)) return gaps.push(`${label}: не указан путь к файлу`);
    if (win32.isAbsolute(name)) return gaps.push(`${label}: путь должен быть относительным`);
    try {
      file(name);
    } catch {
      gaps.push(`${label}: файл отсутствует, пуст или небезопасен (${name})`);
    }
  };

  requireFile(c?.presenter, 'Запись ведущего (presenter)');
  requireFile(c?.editReview, 'Отчёт о проверке монтажа (editReview)');

  if (!isText(c?.revision)) {
    gaps.push('Не указана ревизия (revision)');
  } else if (c.approvals?.edit !== c.revision) {
    gaps.push(`Монтаж не согласован для ревизии ${c.revision} (approvals.edit)`);
  }

  return gaps;
}
