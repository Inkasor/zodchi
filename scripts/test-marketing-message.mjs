import { test } from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, mkdirSync, writeFileSync, rmSync, statSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve, relative, isAbsolute, sep, dirname } from 'node:path';
import { message } from './marketing-message.mjs';
import { flow } from './marketing-flow.mjs';

const INTENTS = ['pain', 'benefit', 'proof', 'method', 'action'];
const BOARDS = INTENTS.map((intent) => `boards/${intent}.png`);

function frame(intent) {
  return {
    intent,
    benefit: `Польза кадра ${intent}`,
    visible: `Текст кадра ${intent}`,
    board: `boards/${intent}.png`,
    ...(intent === 'proof' ? { claim: 'speed' } : {}),
  };
}

function fixture(t) {
  const root = mkdtempSync(join(tmpdir(), 'marketing-message-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const calls = [];

  const put = (name, content) => {
    const path = join(root, name);
    mkdirSync(dirname(path), { recursive: true });
    writeFileSync(path, content);
  };

  const file = (name) => {
    calls.push(name);
    if (typeof name !== 'string' || !name.trim()) throw new Error('Некорректное имя файла');
    const path = resolve(root, name);
    const rel = relative(root, path);
    if (!rel || rel === '..' || rel.startsWith(`..${sep}`) || isAbsolute(rel)) {
      throw new Error('Путь выходит за пределы каталога');
    }
    const stat = statSync(path);
    if (!stat.isFile() || stat.size === 0) throw new Error('Файл пуст или не является файлом');
    return path;
  };

  const data = {
    promise: 'Обещание',
    style: 'Спокойный стиль',
    action: 'Попробовать',
    frames: INTENTS.map(frame),
  };
  const c = {
    message: 'message.json',
    offer: data.promise,
    style: data.style,
    action: data.action,
    boards: [...BOARDS],
    review: { script: 'message.json', boards: [...BOARDS] },
    claims: [{ label: 'speed' }],
  };

  for (const board of BOARDS) put(board, 'board');
  const save = () => put('message.json', JSON.stringify(data));
  save();

  return { c, data, file, put, save, calls, root };
}

test('сборка ждёт решения, замена кадра и доказательства снимает согласование', async t => {
  const { c, root, put } = fixture(t);
  Object.assign(c, { revision:'1', approvals:{}, audience:'A', pain:'B', hook:'C', research:['proof.txt'], shots:[] });
  Object.assign(c.claims[0], {unit:'s',scope:'one',before:2,after:1,ratio:2,source:'proof.txt'});
  put('proof.txt','v1');
  const input = join(root,'c.json');
  const status = () => {
    put('c.json',JSON.stringify(c));
    return flow('status',input);
  };
  const approve = async name => {
    const {digest} = (await status()).review.stages.find(s => s.name === name);
    c.review.decisions[name] = {digest,state:'accepted',by:'test'};
  };
  c.review.decisions = {};
  assert.equal((await status()).next,'review.script');
  await approve('script');
  assert.equal((await status()).next,'review.boards');
  await assert.rejects(flow('preview',input,join(root,'blocked')),/review.boards/);
  await approve('boards');
  assert.equal((await status()).next,'review.motion');
  put(c.boards[0],'new frame');
  assert.equal((await status()).next,'review.boards');
  put('proof.txt','v2');
  assert.equal((await status()).next,'review.script');
  c.style = 'другой стиль';
  assert.equal((await status()).next,'message');
});

function assertGaps(result) {
  assert.ok(Array.isArray(result), 'Ожидался массив');
  assert.ok(result.length > 0, 'Ожидался хотя бы один пробел');
  for (const gap of result) {
    assert.equal(typeof gap, 'string');
    assert.match(gap, /[А-ЯЁа-яё]/);
  }
}

function broken(name, mutate) {
  test(name, (t) => {
    const f = fixture(t);
    mutate(f);
    f.save();
    assertGaps(message(f.c, f.file));
  });
}

function setBoards(c, boards) {
  c.boards = [...boards];
  c.review.boards = [...boards];
}

test('корректные данные дают пустой массив, файлы проверяются через file', (t) => {
  const f = fixture(t);
  assert.deepEqual(message(f.c, f.file), []);
  for (const name of ['message.json', ...BOARDS]) {
    assert.ok(f.calls.includes(name), `file не вызван для ${name}`);
  }
});

test('человеческие согласования не проверяются', (t) => {
  const f = fixture(t);
  f.c.review.approved = false;
  assert.deepEqual(message(f.c, f.file), []);
});

test('legacy: без собственного message возвращается пустой массив', () => {
  const file = () => assert.fail('file не должен вызываться');
  assert.deepEqual(message({}, file), []);
  assert.deepEqual(message({ offer: 'Старое предложение', boards: [] }, file), []);
  assert.deepEqual(message(Object.create({ message: 'message.json' }), file), []);
});

for (const value of [undefined, null, '', '   ', 42, {}, [], 'missing.json', '../outside.json']) {
  test(`некорректный c.message: ${JSON.stringify(value)}`, (t) => {
    const f = fixture(t);
    f.c.message = value;
    f.c.review.script = value;
    assertGaps(message(f.c, f.file));
  });
}

for (const [name, content] of [
  ['битый JSON', '{"promise":'],
  ['пустой файл', ''],
  ['null', 'null'],
  ['число', '42'],
  ['строка', '"text"'],
  ['массив', '[]'],
  ['пустой объект', '{}'],
]) {
  test(`сломанный файл сообщения: ${name}`, (t) => {
    const f = fixture(t);
    f.put('message.json', content);
    assertGaps(message(f.c, f.file));
  });
}

for (const value of [undefined, null, {}, 'frames', [], [null], [42], [[]]]) {
  broken(`некорректные frames: ${JSON.stringify(value)}`, ({ data }) => {
    data.frames = value;
  });
}

for (const [field, source] of [['promise', 'offer'], ['style', 'style'], ['action', 'action']]) {
  broken(`устаревшее поле ${field}`, ({ c }) => {
    c[source] = 'Новое значение';
  });
  for (const value of [undefined, '   ', 7]) {
    broken(`${field} не является непустой строкой: ${JSON.stringify(value)}`, ({ c, data }) => {
      data[field] = value;
      c[source] = value;
    });
  }
}

broken('устаревший review.script', ({ c }) => {
  c.review.script = 'old.json';
});

for (const value of [undefined, null, 'review', {}]) {
  broken(`некорректный review: ${JSON.stringify(value)}`, ({ c }) => {
    c.review = value;
  });
}

for (const field of ['intent', 'benefit', 'visible', 'board']) {
  for (const value of [undefined, null, '', '   ', 3]) {
    broken(`кадр: некорректное поле ${field}: ${JSON.stringify(value)}`, ({ data }) => {
      data.frames[1][field] = value;
    });
  }
}

broken('неизвестный intent', ({ data }) => {
  data.frames[3].intent = 'other';
});

broken('первый кадр не pain', ({ data }) => {
  data.frames[0].intent = 'method';
});

broken('последний кадр не action', ({ data }) => {
  data.frames.at(-1).intent = 'method';
});

broken('нет кадра benefit', ({ data }) => {
  data.frames[1].intent = 'method';
});

broken('benefit стоит после первого proof', ({ c, data }) => {
  [data.frames[1], data.frames[2]] = [data.frames[2], data.frames[1]];
  setBoards(c, data.frames.map((item) => item.board));
});

broken('нет кадра proof', ({ data }) => {
  data.frames[2].intent = 'method';
  delete data.frames[2].claim;
});

for (const value of [undefined, null, '', '   ', 5, 'unknown']) {
  broken(`proof с некорректным claim: ${JSON.stringify(value)}`, ({ data }) => {
    data.frames[2].claim = value;
  });
}

for (const value of [null, '', '   ', 5, 'unknown']) {
  broken(`необязательный claim тоже проверяется: ${JSON.stringify(value)}`, ({ data }) => {
    data.frames[3].claim = value;
  });
}

test('необязательный claim из c.claims допустим', (t) => {
  const f = fixture(t);
  f.data.frames[3].claim = 'speed';
  f.save();
  assert.deepEqual(message(f.c, f.file), []);
});

for (const value of [undefined, null, {}, 'speed', [], [null], [{}], [{ label: 'other' }]]) {
  broken(`некорректные c.claims: ${JSON.stringify(value)}`, ({ c }) => {
    c.claims = value;
  });
}

broken('переставлены только c.boards', ({ c }) => {
  c.boards.reverse();
});

broken('переставлены только review.boards', ({ c }) => {
  c.review.boards.reverse();
});

broken('оба списка переставлены, а frames нет', ({ c }) => {
  setBoards(c, [...BOARDS].reverse());
});

test('согласованная перестановка frames и обоих списков допустима', (t) => {
  const f = fixture(t);
  [f.data.frames[2], f.data.frames[3]] = [f.data.frames[3], f.data.frames[2]];
  setBoards(f.c, f.data.frames.map((item) => item.board));
  f.save();
  assert.deepEqual(message(f.c, f.file), []);
});

for (const value of [undefined, null, {}, 'boards', [], [null]]) {
  broken(`некорректные списки boards: ${JSON.stringify(value)}`, ({ c }) => {
    c.boards = value;
    c.review.boards = value;
  });
}

broken('в списках boards есть лишний элемент', ({ c, put }) => {
  put('boards/extra.png', 'board');
  setBoards(c, [...BOARDS, 'boards/extra.png']);
});

broken('в списках boards не хватает элемента', ({ c }) => {
  setBoards(c, BOARDS.slice(0, -1));
});

broken('повторяющиеся имена boards', ({ c, data }) => {
  data.frames[3].board = data.frames[2].board;
  setBoards(c, data.frames.map((item) => item.board));
});

for (const [name, board, content] of [
  ['отсутствующий', 'boards/missing.png', null],
  ['пустой', 'boards/empty.png', ''],
  ['каталог', 'boards', null],
  ['вне каталога', '../outside.png', null],
]) {
  broken(`недоступный board: ${name}`, ({ c, data, put }) => {
    if (content !== null) put(board, content);
    data.frames[3].board = board;
    setBoards(c, data.frames.map((item) => item.board));
  });
}
