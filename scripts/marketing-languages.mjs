const FIELDS = [
  ['voice', 'озвучки'],
  ['captions', 'субтитров'],
  ['graphics', 'графики'],
];

function canonicalLocale(value) {
  if (typeof value !== 'string' || !value) return null;
  try {
    return Intl.getCanonicalLocales(value)[0];
  } catch {
    return null;
  }
}

export function languages(c, file) {
  const list = c?.languages;
  if (!Array.isArray(list) || list.length === 0) return ['Не указано ни одного языка (languages).'];

  const gaps = [];
  const seen = new Set();
  for (const [index, entry] of list.entries()) {
    const locale = canonicalLocale(entry?.locale);
    const label = locale ?? `№${index + 1}`;
    if (!locale) gaps.push(`Язык ${label}: не указан или некорректен locale.`);
    else if (seen.has(locale)) gaps.push(`Язык ${label}: locale указан повторно.`);
    else seen.add(locale);

    for (const [key, title] of FIELDS) {
      const name = entry?.[key];
      if (typeof name !== 'string' || !name.trim()) {
        gaps.push(`Язык ${label}: не указан файл ${title} (${key}).`);
        continue;
      }
      try {
        if (!file(name)) throw new Error('путь к файлу не получен');
      } catch (error) {
        gaps.push(`Язык ${label}: файл ${title} «${name}» недоступен: ${error?.message ?? error}`);
      }
    }
  }
  return gaps;
}
