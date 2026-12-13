// [Допущение: file — Buffer, meta — {title, description}, status — строка 'private' или объект с privacyStatus; реализации и точного контракта в запросе нет.]
import test from 'node:test';
import assert from 'node:assert/strict';
import { upload } from './youtube-upload.mjs';

const TOKEN = 'test-token';
const CHANNEL = 'UC_test_channel';
const VIDEO = 'video-123';
const SESSION = 'https://www.googleapis.com/upload/youtube/v3/videos?uploadType=resumable&upload_id=session-1';
const FILE = Buffer.from('fake video bytes');
const META = { title: 'Title', description: 'Description' };

const json = (body, status = 200, headers = {}) =>
  new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json', ...headers },
  });

function mock(overrides = {}) {
  const calls = [];
  const responses = {
    channels: () => json({ items: [{ id: CHANNEL }] }),
    init: () => new Response(null, { status: 200, headers: { location: SESSION } }),
    put: () => json({ id: VIDEO }, 201),
    verify: () => json({
      items: [{ id: VIDEO, snippet: { channelId: CHANNEL }, status: { privacyStatus: 'private' } }],
    }),
    ...overrides,
  };

  const request = async (input, init = {}) => {
    const url = new URL(String(input));
    const method = (init.method ?? 'GET').toUpperCase();
    let kind;
    if (method === 'GET' && url.pathname === '/youtube/v3/channels') kind = 'channels';
    else if (method === 'POST' && url.pathname === '/upload/youtube/v3/videos') kind = 'init';
    else if (method === 'PUT' && url.href === SESSION) kind = 'put';
    else if (method === 'GET' && url.pathname === '/youtube/v3/videos') kind = 'verify';
    else assert.fail(`Неожиданный запрос: ${method} ${url}`);

    calls.push({ kind, url, method, headers: new Headers(init.headers), body: init.body });
    return responses[kind]();
  };

  return { request, calls };
}

const kinds = calls => calls.map(call => call.kind);
const run = (request, meta = META) => upload(TOKEN, CHANNEL, FILE, meta, request);

test('загружает private-видео, проверяет его и возвращает id и status', async () => {
  const { request, calls } = mock();
  const result = await run(request);

  assert.deepEqual(kinds(calls), ['channels', 'init', 'put', 'verify']);
  assert.equal(result.id, VIDEO);
  assert.equal(result.status?.privacyStatus ?? result.status, 'private');

  const [channels, init, put, verify] = calls;
  for (const call of [channels, init, verify]) {
    assert.equal(call.headers.get('authorization'), `Bearer ${TOKEN}`);
  }

  assert.equal(channels.url.searchParams.get('mine'), 'true');

  assert.equal(init.url.searchParams.get('uploadType'), 'resumable');
  assert.equal(init.url.searchParams.get('notifySubscribers'), 'false');
  const parts = init.url.searchParams.get('part').split(',');
  assert.ok(parts.includes('snippet'));
  assert.ok(parts.includes('status'));

  const body = JSON.parse(init.body);
  assert.equal(body.snippet.title, META.title);
  assert.equal(body.snippet.description, META.description);
  assert.equal(body.status.privacyStatus, 'private');

  assert.deepEqual(Buffer.from(put.body), FILE);

  assert.equal(verify.url.searchParams.get('id'), VIDEO);
  const verifyParts = verify.url.searchParams.get('part').split(',');
  assert.ok(verifyParts.includes('snippet'));
  assert.ok(verifyParts.includes('status'));
});

for (const [name, items] of [
  ['чужой канал', [{ id: 'UC_other' }]],
  ['нет канала', []],
]) {
  test(`отклоняет до загрузки: ${name}`, async () => {
    const { request, calls } = mock({ channels: () => json({ items }) });
    await assert.rejects(run(request));
    assert.deepEqual(kinds(calls), ['channels']);
  });
}

for (const privacyStatus of ['public', 'unlisted']) {
  test(`не позволяет загрузить видео как ${privacyStatus}`, async () => {
    const { request, calls } = mock();
    let error;
    try {
      await run(request, { ...META, privacyStatus, status: { privacyStatus } });
    } catch (caught) {
      error = caught;
    }

    const init = calls.find(call => call.kind === 'init');
    if (init) {
      assert.equal(JSON.parse(init.body).status.privacyStatus, 'private');
    } else {
      assert.ok(error, 'без загрузки функция должна отклонить запрос');
    }
  });
}

for (const [name, override, expected] of [
  ['ошибка channels.list', { channels: () => json({ error: {} }, 401) }, ['channels']],
  ['ошибка videos.insert', { init: () => json({ error: {} }, 403) }, ['channels', 'init']],
  ['нет Location', { init: () => new Response(null, { status: 200 }) }, ['channels', 'init']],
  ['ошибка PUT', { put: () => json({ error: {} }, 500) }, ['channels', 'init', 'put']],
  ['нет id после PUT', { put: () => json({}, 201) }, ['channels', 'init', 'put']],
  ['ошибка videos.list', { verify: () => json({ error: {} }, 500) }, ['channels', 'init', 'put', 'verify']],
]) {
  test(`отклоняет: ${name}`, async () => {
    const { request, calls } = mock(override);
    await assert.rejects(run(request));
    assert.deepEqual(kinds(calls), expected);
  });
}

for (const [name, items] of [
  ['видео не найдено', []],
  ['видео не private', [{ id: VIDEO, snippet: { channelId: CHANNEL }, status: { privacyStatus: 'public' } }]],
  ['видео на другом канале', [{ id: VIDEO, snippet: { channelId: 'UC_other' }, status: { privacyStatus: 'private' } }]],
]) {
  test(`отклоняет при проверке: ${name}`, async () => {
    const { request, calls } = mock({ verify: () => json({ items }) });
    await assert.rejects(run(request));
    assert.deepEqual(kinds(calls), ['channels', 'init', 'put', 'verify']);
  });
}
