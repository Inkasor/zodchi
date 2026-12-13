const filled = (value) => typeof value === 'string' && value.trim() !== '';

export function art(c, file) {
  const gaps = [];

  if (!filled(c?.style)) gaps.push('Не заполнено поле style: нужна непустая строка.');

  for (const field of ['references', 'boards']) {
    const names = c?.[field];
    if (!Array.isArray(names) || names.length === 0) {
      gaps.push(`Не заполнено поле ${field}: нужен непустой список файлов.`);
      continue;
    }
    for (const [index, name] of names.entries()) {
      const label = `${field}[${index}]`;
      if (!filled(name)) {
        gaps.push(`${label}: не указано имя файла.`);
        continue;
      }
      try {
        file(name);
      } catch {
        gaps.push(`${label}: файл «${name}» отсутствует, пуст или небезопасен.`);
      }
    }
  }

  if (!filled(c?.revision)) {
    gaps.push('Не заполнено поле revision: нужна непустая строка.');
  } else if (c.approvals?.art !== c.revision) {
    gaps.push(`Нет согласования approvals.art для ревизии «${c.revision}».`);
  }

  return gaps;
}
