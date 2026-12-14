const MODES = ['work', 'staged', 'run', 'apply', 'check'];
const STAGES = ['none', 'plan', 'approval', 'write', 'review', 'commit', 'done', 'failed', 'cancelled'];
const REVIEWS = ['skipped', 'approved', 'rejected', 'none', 'pending'];
const ROLE_NAMES = ['plan', 'write', 'review'];
const PROVIDERS = ['codex', 'claude'];
const MODELS = [
  'gpt-6.3-astra', 'gpt-6.2-astra', 'gpt-6.1-terra', 'gpt-6.3-sol',
  'opus', 'sonnet', 'haiku', 'fable',
  'claude-opus-5-5', 'claude-sonnet-5-5', 'claude-fable-5-2',
];
const EFFORTS = ['none', 'low', 'medium', 'high', 'xhigh', 'max', 'ultra'];
const CODEX_EFFORTS = [...EFFORTS, 'persistent'];
const TOTAL_FIELDS = ['inputTokens', 'cachedInputTokens', 'uncachedInputTokens', 'outputTokens', 'modelMs'];
const SUM_FIELDS = [...TOTAL_FIELDS, 'cacheCreationInputTokens'];
const KINDS = ['baseline', 'plan', 'write', 'review', 'apply', 'check'];
const LOCAL_KINDS = ['baseline', 'apply', 'check'];
const TIMING_FIELDS = ['prepareMs', 'checksMs', 'cleanupMs', 'elapsedMs', 'dependenciesMs'];
const USAGE_FIELDS = ['inputTokens', 'cachedInputTokens', 'cacheCreationInputTokens', 'outputTokens', 'ms'];
const FAILURES = [
  'checks', 'model', 'patch', 'review', 'timeout', 'cancelled',
  'input', 'prepare', 'preflight', 'dependencies', 'navigation', 'propose', 'edit', 'proof',
  'integrity', 'verify', 'land', 'save-patch', 'receipt', 'baseline', 'apply', 'state',
];

// Reference Standard API prices with short cache retention; not a subscription or invoice figure.
const ESTIMATE_BASIS = 'standard-api-2026-12-14';
const ESTIMATE_CURRENCY = 'USD';
const LONG_CONTEXT_LIMIT = 272000;
// USD cents per 1M tokens: [normal input, cache hit, cache write, output].
const PRICES = Object.freeze({
  'codex/gpt-6.3-astra': Object.freeze([800, 40, 1000, 4000]),
  'codex/gpt-6.1-terra': Object.freeze([100, 5, 125, 500]),
  'claude/opus': Object.freeze([400, 20, 500, 2000]),
  'claude/claude-opus-5-5': Object.freeze([400, 20, 500, 2000]),
  'claude/sonnet': Object.freeze([200, 10, 250, 1000]),
  'claude/claude-sonnet-5-5': Object.freeze([200, 10, 250, 1000]),
  'claude/fable': Object.freeze([800, 20, 1000, 4000]),
  'claude/claude-fable-5-2': Object.freeze([800, 20, 1000, 4000]),
});
// Multipliers are doubled so that x1.5 stays an integer.
const SHORT_RATES = Object.freeze([2, 2, 2, 2]);
const LONG_RATES = Object.freeze([4, 4, 4, 3]);
// Cents per dollar, the doubled multiplier and tokens per price unit.
const UNITS_PER_USD = 100 * 2 * 1000000;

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
    effort: pick(provider === 'codex' ? CODEX_EFFORTS : EFFORTS, selection?.effort),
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

function counts(fields, value) {
  if (!value || typeof value !== 'object') return null;
  return Object.fromEntries(fields.map((field) => [field, count(value[field])]));
}

function safeEvent(event) {
  const kind = pick(KINDS, event?.kind);
  if (kind === null) return null;
  const local = LOCAL_KINDS.includes(kind);
  const called = typeof event.called === 'boolean' ? event.called : null;
  const failure = pick(FAILURES, event.failure);
  return {
    kind,
    called: local ? false : called,
    ok: event.ok === true,
    timing: counts(TIMING_FIELDS, event.timing),
    usage: local ? null : counts(USAGE_FIELDS, event.usage),
    ms: count(event.ms),
    ...(failure === null ? {} : { failure }),
  };
}

function sumRows(rows) {
  const sums = Object.fromEntries(SUM_FIELDS.map((field) => [
    field,
    rows.reduce((sum, row) => add(sum, row[field]), 0),
  ]));
  return { ...rows[0], ...sums, cacheHitPercent: percent(sums.cachedInputTokens, sums.inputTokens) };
}

// Exact integer cost of one model call, or null when it cannot be priced.
function callUnits(selection, usage) {
  const provider = pick(PROVIDERS, selection?.provider);
  const key = `${provider}/${pick(MODELS, selection?.model)}`;
  if (!Object.hasOwn(PRICES, key)) return null;
  const raw = count(usage?.inputTokens);
  const read = count(usage?.cachedInputTokens);
  const writes = count(usage?.cacheCreationInputTokens);
  const output = count(usage?.outputTokens);
  if (raw === null || read === null || writes === null || output === null) return null;

  // Codex input covers cache reads and writes; a negative remainder is an illegal overlap.
  const normal = provider === 'codex' ? count(raw - read - writes) : raw;
  if (normal === null) return null;
  const rates = provider === 'codex' && raw > LONG_CONTEXT_LIMIT ? LONG_RATES : SHORT_RATES;
  const tokens = [normal, read, writes, output];
  return count(tokens.reduce((sum, value, index) => sum + value * PRICES[key][index] * rates[index], 0));
}

const dollars = (units) => (units === null ? null : Number((units / UNITS_PER_USD).toFixed(10)));

function estimateOf(data, events, complete, callsKnown) {
  const units = ROLE_NAMES.flatMap((name) => {
    const calls = events.filter((event) => event.kind === name && event.called !== false);
    if (!calls.length) return [];
    const cost = calls.reduce(
      (sum, event) => add(sum, event.called === true ? callUnits(data.roles?.[name], event.usage) : null),
      0,
    );
    return [[name, complete ? cost : null]];
  });
  const total = callsKnown ? units.reduce((sum, [, cost]) => add(sum, cost), 0) : null;

  return {
    basis: ESTIMATE_BASIS,
    currency: ESTIMATE_CURRENCY,
    roles: Object.fromEntries(units.map(([name, cost]) => [name, dollars(cost)])),
    total: dollars(total),
  };
}

function eventReport(data) {
  const safe = data.events.map(safeEvent);
  const events = safe.filter((event) => event !== null);
  // An unreadable event may hide a call, so nothing that depends on it is known.
  const complete = events.length === safe.length;
  const roles = Object.fromEntries(ROLE_NAMES.flatMap((name) => {
    const rows = events
      .filter((event) => event.kind === name && event.called !== false)
      .map((event) => roleRow(data.roles?.[name], event.usage));
    if (!complete) rows.push(roleRow(data.roles?.[name], null));
    return rows.length ? [[name, sumRows(rows)]] : [];
  }));
  const timing = Object.fromEntries(TIMING_FIELDS.map((field) => {
    const measured = events.map((event) => event.timing?.[field] ?? null).filter((value) => value !== null);
    return [field, measured.length ? measured.reduce(add, 0) : null];
  }));
  const callsKnown = complete && events.every((event) => event.called !== null);
  const repeatCalls = callsKnown
    ? ROLE_NAMES.reduce((sum, name) => {
      const calls = events.filter((event) => event.kind === name && event.called === true).length;
      return sum + Math.max(calls - 1, 0);
    }, 0)
    : null;
  // Only the time of each event counts, so pauses between commands are left out.
  const activeMs = complete ? data.events.map((event) => count(event.ms)).reduce(add, 0) : null;

  return {
    roles,
    extra: {
      modelCalls: callsKnown ? events.filter((event) => event.called === true).length : null,
      attempts: complete ? events.filter((event) => event.kind === 'write').length : null,
      accepted: data.accepted === true,
      transferred: data.transferred === true,
      timing,
      events,
      repeatCalls,
      activeMs,
      estimate: estimateOf(data, events, complete, callsKnown),
    },
  };
}

export function summary(data) {
  const usage = data?.usage ?? {};
  const recorded = Array.isArray(data?.events) ? eventReport(data) : null;
  const roles = recorded?.roles ?? Object.fromEntries(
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
    ...recorded?.extra,
  };
}
