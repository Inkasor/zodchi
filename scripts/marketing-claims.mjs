const isObject = (v) => v !== null && typeof v === 'object' && !Array.isArray(v);
const isText = (v) => typeof v === 'string' && v.trim() !== '';
const isPositive = (v) => Number.isFinite(v) && v > 0;
const isList = (v) => Array.isArray(v) && v.length > 0;


export function claims(c, file) {
  if (!isObject(c)) return ['Кампания отсутствует или не является объектом'];
  const gaps = [];
  const need = (ok, message) => { if (!ok) gaps.push(message); };
  const needFile = (name, where) => {
    if (!isText(name)) return gaps.push(`${where}: не указан файл`);
    try {
      need(isText(file(name)), `${where}: файл «${name}» недоступен`);
    } catch (error) {
      gaps.push(`${where}: файл «${name}» недоступен (${error?.message ?? error})`);
    }
  };

  need(isText(c.revision), 'Не указана revision');
  need(isList(c.claims), 'Нет ни одного утверждения в claims');
  for (const [i, claim] of (isList(c.claims) ? c.claims : []).entries()) {
    const where = `Утверждение ${i + 1}`;
    for (const key of ['label', 'unit', 'scope']) need(isText(claim?.[key]), `${where}: не заполнено поле ${key}`);
    const { before, after, ratio, source } = claim ?? {};
    for (const [key, value] of Object.entries({ before, after, ratio })) {
      need(isPositive(value), `${where}: ${key} должно быть положительным конечным числом`);
    }
    if ([before, after, ratio].every(isPositive)) {
      need(Math.abs(ratio - before / after) <= 0.01 + 1e-9, `${where}: ratio не соответствует before/after`);
    }
    needFile(source, `${where}, source`);
  }
  return gaps;
}
