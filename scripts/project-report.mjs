const MODES = ['work', 'staged', 'run', 'apply', 'check'];
const STAGES = ['none', 'plan', 'write', 'review', 'commit', 'done', 'failed', 'cancelled'];
const REVIEWS = ['skipped', 'approved', 'rejected', 'none', 'pending'];
const ROLE_NAMES = ['plan', 'write', 'review'];
const PROVIDERS = ['codex', 'claude'];
const MODELS = [
  'gpt-6.3-astra', 'gpt-6.2-astra', 'gpt-6.1-terra', 'gpt-6.3-sol',
  'opus', 'sonnet', 'haiku', 'fable',
  'claude-opus-5-5', 'claude-sonnet-5-5', 'claude-fable-5-2',
];
const EFFORTS = ['none', 'low', 'medium', 'high', 'xhigh', 'max', 'ultra'];
const TOTAL_FIELDS = ['inputTokens', 'cachedInputTokens', 'uncachedInputTokens', 'outputTokens', 'modelMs'];

const pick = (allowed, value) => (allowed.includes(value) ? value : null);
const count = (value) => (Number.isSafeInteger(value) && value >= 0 ? value : null);

function add(a, b) {
  if (a === null || b === null) return null;
  return count(a + b);
}

function percent(cached, total) {
  if (cached === null || total === null || total === 0 || cached > total) return null;
  return Math.round((cached * 10000) / total) / 100;
}

function roleRow(selection, usage) {
  const provider = pick(PROVIDERS, selection?.provider);
  const raw = count(usage?.inputTokens);
  const read = count(usage?.cachedInputTokens);
  const writes = count(usage?.cacheCreationInputTokens);

  // Codex input already includes cache reads; Claude input excludes reads and writes.
  let total = null;
  if (provider === 'codex' && read !== null && raw !== null && read <= raw) total = raw;
  if (provider === 'claude') total = add(add(raw, read), writes);

  return {
    provider,
    model: pick(MODELS, selection?.model),
    effort: pick(EFFORTS, selection?.effort),
    inputTokens: total,
    cachedInputTokens: read,
    cacheCreationInputTokens: writes,
    uncachedInputTokens: total !== null && read !== null && read <= total ? total - read : null,
    outputTokens: count(usage?.outputTokens),
    cacheHitPercent: percent(read, total),
    modelMs: count(usage?.ms),
  };
}

function totalsOf(rows) {
  const sums = Object.fromEntries(TOTAL_FIELDS.map((field) => [
    field,
    rows.length ? rows.reduce((sum, row) => add(sum, row[field]), 0) : null,
  ]));
  return {
    inputTokens: sums.inputTokens,
    cachedInputTokens: sums.cachedInputTokens,
    uncachedInputTokens: sums.uncachedInputTokens,
    outputTokens: sums.outputTokens,
    cacheHitPercent: percent(sums.cachedInputTokens, sums.inputTokens),
    modelMs: sums.modelMs,
  };
}

export function summary(data) {
  const usage = data?.usage ?? {};
  const roles = Object.fromEntries(
    ROLE_NAMES
      .filter((name) => Object.hasOwn(usage, name))
      .map((name) => [name, roleRow(data?.roles?.[name], usage[name])]),
  );
  const checks = Array.isArray(data?.checks)
    ? { passed: data.checks.filter((check) => check?.code === 0).length, total: data.checks.length }
    : null;

  return {
    scope: 'saved-snapshot',
    mode: pick(MODES, data?.mode),
    stage: pick(STAGES, data?.stage),
    review: pick(REVIEWS, data?.review),
    checks,
    roles,
    totals: totalsOf(Object.values(roles)),
  };
}
