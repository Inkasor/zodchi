import { test } from 'node:test';
import assert from 'node:assert/strict';
import { mkdtemp, rm, writeFile, readFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { encode } from './content-encode.mjs';

// Пути к ffmpeg и ffprobe намеренно не существуют: настоящие бинарники не запускаются.
// Содержимое PNG фиктивное: проверяются только отказы на входных условиях.

async function setup(t, frames) {
  const root = await mkdtemp(join(tmpdir(), 'content-encode-'));
  t.after(() => rm(root, { recursive: true, force: true }));
  const header=Buffer.from('89504e470d0a1a0a0000000d494844520000000200000002','hex');
  for (const n of frames) {
    await writeFile(join(root, `${String(n).padStart(4, '0')}.png`), header);
  }
  return {
    ffmpeg: join(root, 'missing-ffmpeg'),
    ffprobe: join(root, 'missing-ffprobe'),
    dir: root,
    fps: 30,
    count: 3,
    width: 2,
    height: 2,
    output: join(root, 'out.mp4'),
  };
}

const gaps = [
  ['нет ни одного кадра', []],
  ['нет первого кадра', [2, 3]],
  ['нет кадра в середине', [1, 3]],
  ['нет последнего кадра', [1, 2]],
];

for (const [name, frames] of gaps) {
  test(`encode отклоняет неполную последовательность: ${name}`, async (t) => {
    const options = await setup(t, frames);
    await assert.rejects(encode(options),e=>e.code==='ENOENT' && e.path.endsWith('.png'));
    await assert.rejects(readFile(options.output), { code: 'ENOENT' });
  });
}

test('encode отклоняет существующий output и не изменяет его', async (t) => {
  const options = await setup(t, [1, 2, 3]);
  const original = Buffer.from('existing output\0\x01\x02');
  await writeFile(options.output, original);
  await assert.rejects(encode(options),/уже существует/);
  assert.deepEqual(await readFile(options.output), original);
});
