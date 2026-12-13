import { readFileSync } from 'node:fs';
import { validate } from './marketing-plan.mjs';

const isText = value => typeof value === 'string' && value.trim() !== '';
const isShare = value => Number.isFinite(value) && value > 0 && value < 1;

export function story(c, file) {
  const gaps = [];
  const resolve = (name, label) => {
    if (!isText(name)) return void gaps.push(`${label}: не указан путь к файлу`);
    try {
      return file(name);
    } catch (error) {
      gaps.push(`${label}: файл недоступен (${error.message})`);
    }
  };

  if (!isText(c?.revision)) gaps.push('Не указана ревизия (revision)');
  else if (c.approvals?.script !== c.revision) gaps.push('Сценарий не согласован для текущей ревизии (approvals.script)');

  const shots = Array.isArray(c?.shots) ? c.shots : [];
  if (!shots.length) gaps.push('Нет кадров (shots)');
  let total = 0;
  shots.forEach((shot, index) => {
    const label = `Кадр ${index + 1}`;
    resolve(shot?.file, label);
    if (Number.isInteger(shot?.seconds) && shot.seconds > 0) total += shot.seconds;
    else gaps.push(`${label}: длительность (seconds) должна быть целым положительным числом`);
  });

  const path = resolve(c?.plan, 'План (plan)');
  if (!path) return gaps;
  try {
    const plan = JSON.parse(readFileSync(path, 'utf8'));
    const duration = validate(plan);

    const { right, bottom } = plan.safeArea ?? {};
    if (!isShare(right) || !isShare(bottom)) gaps.push('В плане не задана корректная safeArea (right и bottom от 0 до 1)');
    if (total !== duration) gaps.push(`Длительность кадров (${total} с) не совпадает с планом (${duration} с)`);
  } catch (error) {
    gaps.push(`План не прошёл проверку: ${error.message}`);
  }
  return gaps;
}
