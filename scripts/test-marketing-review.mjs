import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, rmSync, statSync, unlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { isAbsolute, join, relative, resolve } from 'node:path';
import { review } from './marketing-review.mjs';

const NAMES = ['script', 'boards', 'motion', 'edit'];

function setup(t) {
  const dir = mkdtempSync(join(tmpdir(), 'marketing-review-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));

  const write = (name, content) => writeFileSync(join(dir, name), content);
  const remove = name => unlinkSync(join(dir, name));
  const file = name => {
    const path = resolve(dir, name);
    const rel = relative(dir, path);
    if (!rel || rel.startsWith('..') || isAbsolute(rel)) throw new Error('unsafe path');
    const info = statSync(path);
    if (!info.isFile() || info.size === 0) throw new Error('invalid file');
    return path;
  };

  write('script.txt', 'script');
  write('a.png', 'board a');
  write('b.png', 'board b');
  write('wide.mp4', Buffer.alloc(200_000, 1));
  write('vertical.mp4', Buffer.alloc(200_000, 2));
  write('edit.mp4', 'edit');

  const c = {
    revision: 'r1',
    review: {
      script: 'script.txt',
      boards: ['a.png', 'b.png'],
      motion: { wide: 'wide.mp4', vertical: 'vertical.mp4' },
      edit: 'edit.mp4',
      decisions: {},
    },
  };
  const run = () => review(c, file);
  const accept = name => {
    const { digest } = run().stages[NAMES.indexOf(name)];
    c.review.decisions[name] = { digest, state: 'accepted', by: 'Reviewer' };
  };
  const acceptAll = () => NAMES.forEach(accept);
  const digests = () => run().stages.map(stage => stage.digest);

  return { c, run, write, remove, accept, acceptAll, digests };
}

test('этапы проходят только последовательно', t => {
  const { c, run, accept } = setup(t);
  const initial = run();
  assert.deepEqual(initial.stages.map(stage => stage.name), NAMES);
  for (const stage of initial.stages) assert.match(stage.digest, /^[0-9a-f]{64}$/);

  accept('edit');
  assert.equal(run().next, 'script');
  assert.ok(run().stages[3].gaps.length > 0);
  delete c.review.decisions.edit;

  for (const [index, name] of NAMES.entries()) {
    assert.equal(run().next, name);
    accept(name);
    assert.deepEqual(run().stages[index].gaps, []);
  }
  assert.equal(run().next, null);
});

test('отсутствующий файл убирает digest этапа и всех следующих', t => {
  const { run, remove, acceptAll } = setup(t);
  acceptAll();
  remove('b.png');
  const result = run();
  assert.equal(result.next, 'boards');
  assert.ok(result.stages[0].digest);
  assert.deepEqual(result.stages.slice(1).map(stage => stage.digest), [null, null, null]);
  assert.match(result.stages[1].gaps.join('\n'), /b\.png/);
});

test('пустые входные данные не приводят к исключению', () => {
  const file = () => { throw new Error('missing'); };
  for (const input of [undefined, null, {}, { revision: ' ', review: {} }]) {
    const result = review(input, file);
    assert.equal(result.next, 'script');
    assert.deepEqual(result.stages.map(stage => stage.name), NAMES);
    for (const stage of result.stages) {
      assert.equal(stage.digest, null);
      assert.ok(stage.gaps.length > 0);
    }
  }
});

test('отклонение сохраняет замечание и требует его наличия', t => {
  const { c, run, acceptAll } = setup(t);
  acceptAll();
  Object.assign(c.review.decisions.boards, { state: 'rejected', note: 'Переделать второй кадр' });
  assert.equal(run().next, 'boards');
  assert.match(run().stages[1].gaps.join('\n'), /Переделать второй кадр/);
  assert.ok(run().stages[2].gaps.length > 0);

  c.review.decisions.boards.note = '  ';
  assert.match(run().stages[1].gaps.join('\n'), /без обязательного замечания/);
});

test('изменение файла под тем же именем сбрасывает только этот и следующие этапы', t => {
  const { run, write, acceptAll, digests } = setup(t);
  acceptAll();
  const before = digests();
  write('b.png', 'board b changed');
  const after = digests();
  assert.equal(after[0], before[0]);
  for (const index of [1, 2, 3]) assert.notEqual(after[index], before[index]);
  const result = run();
  assert.equal(result.next, 'boards');
  assert.deepEqual(result.stages[0].gaps, []);
  for (const stage of result.stages.slice(1)) assert.match(stage.gaps.join('\n'), /устарело/);
});

test('изменение конца большого файла и порядка boards меняет digest', t => {
  const { c, write, digests } = setup(t);
  const before = digests();
  const video = Buffer.alloc(200_000, 1);
  video[video.length - 1] = 3;
  write('wide.mp4', video);
  const changed = digests();
  assert.equal(changed[1], before[1]);
  assert.notEqual(changed[2], before[2]);

  c.review.boards.reverse();
  assert.notEqual(digests()[1], changed[1]);
});

test('одинаковые motion не проходят даже с принятым решением', t => {
  const { run, write, acceptAll } = setup(t);
  write('vertical.mp4', Buffer.alloc(200_000, 1));
  acceptAll();
  const result = run();
  assert.equal(result.next, 'motion');
  assert.match(result.stages[2].gaps.join('\n'), /одинаковое содержимое/);
  assert.ok(result.stages[3].gaps.length > 0);
});

test('некорректный рецензент не принимается', t => {
  const { c, run, acceptAll } = setup(t);
  acceptAll();
  for (const by of [undefined, '', '   ', 42]) {
    c.review.decisions.script.by = by;
    assert.equal(run().next, 'script');
    assert.match(run().stages[0].gaps.join('\n'), /\(by\)/);
  }
});

test('отсутствие решения блокирует следующие этапы', t => {
  const { c, run, acceptAll } = setup(t);
  acceptAll();
  delete c.review.decisions.boards;
  const result = run();
  assert.equal(result.next, 'boards');
  assert.match(result.stages[1].gaps.join('\n'), /Нет решения/);
  assert.ok(result.stages[1].digest);
  assert.ok(result.stages[2].gaps.length > 0);
  assert.ok(result.stages[3].gaps.length > 0);
});

test('новая ревизия делает все решения устаревшими', t => {
  const { c, run, acceptAll, digests } = setup(t);
  acceptAll();
  const before = digests();
  c.revision = 'r2';
  digests().forEach((digest, index) => assert.notEqual(digest, before[index]));
  assert.equal(run().next, 'script');
  for (const stage of run().stages) assert.match(stage.gaps.join('\n'), /устарело/);
});
