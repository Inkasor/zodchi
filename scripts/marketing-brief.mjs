const TEXT_FIELDS = ['audience', 'pain', 'offer', 'action', 'hook'];
const HOOK_LIMIT = 100;

const isText = (value) => typeof value === 'string' && value.trim() !== '';

function researchGaps(research, file) {
  if (!Array.isArray(research) || research.length === 0) {
    return ['Не заполнено поле research: нужен непустой список файлов'];
  }
  // Array.from не пропускает дыры в разреженном массиве
  return Array.from(research).flatMap((name, index) => {
    if (!isText(name)) return [`research[${index}]: не указано имя файла`];
    try {
      file(name);
      return [];
    } catch {
      return [`research[${index}]: файл «${name}» отсутствует, пуст или небезопасен`];
    }
  });
}

export function brief(c, file) {
  const campaign = c ?? {};
  const gaps = TEXT_FIELDS
    .filter((field) => !isText(campaign[field]))
    .map((field) => `Не заполнено поле ${field}`);

  if (isText(campaign.hook) && [...campaign.hook].length > HOOK_LIMIT) {
    gaps.push(`Поле hook длиннее ${HOOK_LIMIT} символов`);
  }
  return [...gaps, ...researchGaps(campaign.research, file)];
}
