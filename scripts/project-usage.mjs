import path from 'node:path';
import {spawnSync} from 'node:child_process';

const TOKENS = ['inputTokens', 'outputTokens', 'cachedInputTokens', 'cacheCreationInputTokens'];

function time(value) {
  if (Number.isSafeInteger(value) && value > 0) return value < 1e11 ? value * 1000 : value;
  if (typeof value === 'string' && /^\d{4}-\d{2}-\d{2}T/.test(value)) return Date.parse(value);
  return NaN;
}

function argument(value) {
  return typeof value === 'string' && value !== '' && !value.startsWith('--');
}

function count(value) {
  return Number.isSafeInteger(value) && value >= 0;
}

export function usage(context, key, gateway) {
  if (![context, key, gateway].every(argument) || !path.isAbsolute(gateway)) return null;

  let job;
  try {
    const child = spawnSync(gateway, ['status', '--context', path.resolve(context), '--key', key], {
      encoding: 'utf8',
      shell: false,
      windowsHide: true,
      timeout: 60_000,
      maxBuffer: 16 << 20,
    });
    if (child.error || child.status !== 0) return null;
    job = JSON.parse(child.stdout);
  } catch {
    return null;
  }
  if (job === null || typeof job !== 'object' || job.key !== key) return null;

  const result = {};
  for (const name of TOKENS) {
    const value = job.tokens?.[name];
    if (count(value)) result[name] = value;
  }
  const ms = time(job.finishedAt) - time(job.startedAt);
  if (count(ms)) result.ms = ms;

  return Object.keys(result).length ? result : null;
}
