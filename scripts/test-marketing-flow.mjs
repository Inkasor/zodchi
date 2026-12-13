import test, { after } from 'node:test';
import assert from 'node:assert/strict';
import { rmSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { flow } from './marketing-flow.mjs';

// Страховка от запуска настоящих ffprobe и ffmpeg: пути ведут в несуществующие файлы.
const noTools = mkdtempSync(path.join(tmpdir(), 'marketing-tests-'));
after(() => rmSync(noTools, {recursive: true, force: true}));
process.env.ZODCHI_FFPROBE = path.join(noTools, 'missing-ffprobe');
process.env.ZODCHI_FFMPEG = path.join(noTools, 'missing-ffmpeg');

const PLAN = {
  title: 'Тестовый план',
  language: 'ru',
  scenes: [{
    title: 'Сцена',
    seconds: 5,
    voice: 'Текст озвучки',
    source: 'Тестовый источник',
    lines: ['Строка'],
    visual: 'Тестовый визуальный ряд',
  }],
  safeArea: { right: 0.26, bottom: 0.44 },
};

const STAGES = ['brief', 'claims', 'art', 'story', 'production', 'presenter', 'languages', 'publish', 'metrics'];

const MEDIA = [
  'research.txt', 'source.txt', 'reference.png', 'board.png', 'shot.mp4', 'audio.wav',
  'presenter.mp4', 'review.txt', 'voice.wav', 'captions.srt', 'graphics.png',
  'master.mp4', 'thumbnail.png',
];

function campaignData() {
  return {
    revision: 'r1',
    approvals: { art: 'r1', script: 'r1', edit: 'r1', publish: 'r1' },
    audience: 'Аудитория',
    pain: 'Проблема',
    offer: 'Предложение',
    action: 'Действие',
    hook: 'Крючок',
    research: ['research.txt'],
    claims: [{
      label: 'Показатель', unit: 'с', scope: 'Тест',
      before: 10, after: 2, ratio: 5, source: 'source.txt',
    }],
    style: 'Стиль',
    references: ['reference.png'],
    boards: ['board.png'],
    shots: [{ file: 'shot.mp4', seconds: 5 }],
    plan: 'plan.json',
    audio: 'audio.wav',
    presenter: 'presenter.mp4',
    editReview: 'review.txt',
    languages: [{ locale: 'ru-RU', voice: 'voice.wav', captions: 'captions.srt', graphics: 'graphics.png' }],
    master: 'master.mp4',
    thumbnail: 'thumbnail.png',
    metadata: 'metadata.json',
    metrics: {
      url: 'https://youtu.be/test-video',
      views: 1,
      retention30: 50,
      watchMinutes: 1,
      variants: [{ name: 'A', watchMinutes: 1 }],
    },
  };
}

function fixture(change = () => {}) {
  const root = mkdtempSync(path.join(noTools, 'fixture-'));
  const base = path.join(root, 'campaign');
  mkdirSync(base);
  const put = (name, content) => writeFileSync(path.join(base, name), content, { flag: 'wx' });
  for (const name of MEDIA) put(name, `test:${name}`);
  put('plan.json', JSON.stringify(PLAN));
  put('metadata.json', JSON.stringify({ title: 'Название', description: 'Описание', privacyStatus: 'private' }));
  const outside = path.join(root, 'outside.txt');
  writeFileSync(outside, 'снаружи', { flag: 'wx' });
  const data = campaignData();
  change(data, { root, base, outside });
  const input = path.join(base, 'campaign.json');
  put('campaign.json', JSON.stringify(data));
  return { root, base, outside, input };
}

const gapsOf = (status, name) => status.stages.find((stage) => stage.name === name).gaps;
const failed = (status) => status.stages.filter((stage) => stage.gaps.length).map((stage) => stage.name);

test('status: все этапы пройдены, файлы не изменены', async () => {
  const { base, input } = fixture();
  const before = readdirSync(base).sort();
  const bytes = readFileSync(input);
  const status = await flow('status', input);

  assert.equal(status.revision, 'r1');
  assert.deepEqual(status.stages, STAGES.map((name) => ({ name, gaps: [] })));
  assert.equal(status.next, null);
  assert.deepEqual(readdirSync(base).sort(), before);
  assert.deepEqual(readFileSync(input), bytes);
});

test('status: JSON кампании с BOM читается', async () => {
  const { base, input } = fixture();
  const withBom = path.join(base, 'bom.json');
  writeFileSync(withBom, `\uFEFF${readFileSync(input, 'utf8')}`, { flag: 'wx' });
  assert.equal((await flow('status', withBom)).next, null);
});

test('path traversal: существующий файл вне кампании отклоняется на всех этапах', async () => {
  const { input } = fixture((c) => {
    const bad = '../outside.txt';
    c.research = [bad];
    c.claims[0].source = bad;
    c.references = [bad];
    c.boards = [bad];
    c.shots[0].file = bad;
    c.plan = bad;
    c.audio = bad;
    c.presenter = bad;
    c.editReview = bad;
    Object.assign(c.languages[0], { voice: bad, captions: bad, graphics: bad });
    c.master = bad;
    c.thumbnail = bad;
    c.metadata = bad;
  });
  const status = await flow('status', input);

  assert.deepEqual(failed(status), STAGES.filter((name) => name !== 'metrics'));
  for (const name of ['claims', 'story', 'production', 'languages']) {
    assert.match(gapsOf(status, name).join('\n'), /Небезопасный путь/);
  }
  for (const name of ['brief', 'art', 'presenter', 'publish']) {
    assert.match(gapsOf(status, name).join('\n'), /небезопасен/);
  }
  assert.equal(status.next, 'brief');
});

test('path traversal: абсолютный путь отклоняется даже внутри кампании', async () => {
  const { input } = fixture((c, { base }) => {
    c.audio = path.join(base, 'audio.wav');
    c.presenter = path.join(base, 'presenter.mp4');
  });
  const status = await flow('status', input);

  assert.deepEqual(failed(status), ['production', 'presenter']);
  assert.match(gapsOf(status, 'production').join('\n'), /Небезопасный путь/);
  assert.match(gapsOf(status, 'presenter').join('\n'), /должен быть относительным/);
});

test('отсутствующее согласование блокирует только свой этап', async (t) => {
  for (const [key, stage] of [['art', 'art'], ['script', 'story'], ['edit', 'presenter'], ['publish', 'publish']]) {
    await t.test(`approvals.${key}`, async () => {
      const { input } = fixture((c) => { delete c.approvals[key]; });
      const status = await flow('status', input);
      assert.deepEqual(failed(status), [stage]);
      assert.match(gapsOf(status, stage).join('\n'), new RegExp(`approvals\\.${key}`));
      assert.equal(status.next, stage);
    });
  }
});

test('без объекта approvals кампания отклоняется', async () => {
  const { input } = fixture((c) => { delete c.approvals; });
  await assert.rejects(flow('status', input), /объект approvals/);
});

test('устаревшие согласования не действуют для новой ревизии', async () => {
  const { input } = fixture((c) => { c.revision = 'r2'; });
  const status = await flow('status', input);

  assert.equal(status.revision, 'r2');
  assert.deepEqual(failed(status), ['art', 'story', 'presenter', 'publish']);
  assert.equal(status.next, 'art');
});

test('неверный ratio блокирует этап claims', async () => {
  const { input } = fixture((c) => { c.claims[0].ratio = 4; });
  const status = await flow('status', input);

  assert.deepEqual(failed(status), ['claims']);
  assert.match(gapsOf(status, 'claims').join('\n'), /ratio не соответствует before\/after/);
  assert.equal(status.next, 'claims');
});

test('допуск ratio: отклонение 0.01 принимается, 0.02 отклоняется', async () => {
  const accepted = fixture((c) => { c.claims[0].ratio = 5.01; });
  const rejected = fixture((c) => { c.claims[0].ratio = 5.02; });

  assert.deepEqual(gapsOf(await flow('status', accepted.input), 'claims'), []);
  assert.equal((await flow('status', rejected.input)).next, 'claims');
});

test('preview: path traversal останавливает сборку до внешних команд', async () => {
  const { root, input, outside } = fixture((c) => { c.shots[0].file = '../outside.txt'; });
  const out = path.join(root, 'preview');

  await assert.rejects(flow('preview', input, out), /Небезопасный путь/);
  assert.deepEqual(readdirSync(out), []);
  assert.equal(readFileSync(outside, 'utf8'), 'снаружи');
});

test('preview: существующий каталог и его файлы сохраняются', async () => {
  const { root, input } = fixture();
  const out = path.join(root, 'existing');
  mkdirSync(out);
  const keep = path.join(out, 'preview.mp4');
  writeFileSync(keep, 'сохранить', { flag: 'wx' });

  await assert.rejects(flow('preview', input, out), /Не удалось создать новый каталог/);
  assert.deepEqual(readdirSync(out), ['preview.mp4']);
  assert.equal(readFileSync(keep, 'utf8'), 'сохранить');
});

test('некорректные действия и аргументы отклоняются', async () => {
  const { root, input } = fixture();

  await assert.rejects(flow('publish', input), /Неизвестное действие/);
  await assert.rejects(flow('status', input, path.join(root, 'unused')), /выходной каталог не нужен/);
  await assert.rejects(flow('preview', input), /укажите новый выходной каталог/);
  assert.deepEqual(readdirSync(root).sort(), ['campaign', 'outside.txt']);
});

test('review: согласование старого монтажа не разрешает подмену мастера', async () => {
  const { input } = fixture(c => {
    c.review = { script: 'plan.json', boards: ['board.png'],
      motion: { wide: 'shot.mp4', vertical: 'presenter.mp4' }, edit: c.master, decisions: {} };
  });
  const c = JSON.parse(readFileSync(input, 'utf8'));
  const save = () => writeFileSync(input, JSON.stringify(c));
  for (const name of ['script','boards','motion','edit']) {
    const s = await flow('status', input);
    assert.equal(s.next, 'review.' + name);
    assert.ok(gapsOf(s, 'publish').length);
    const { digest } = s.review.stages.find(x => x.name === name);
    c.review.decisions[name] = {digest, state:'accepted', by:'Тест'};
    save();
  }
  assert.equal((await flow('status', input)).next, null);
  c.master = 'shot.mp4';
  save();
  assert.equal((await flow('status', input)).next, 'publish');
  writeFileSync(path.join(path.dirname(input), 'board.png'), 'другая версия');
  assert.equal((await flow('status', input)).next, 'review.boards');
});
