// [Пробел: сигнатура asset в запросе не задана; принято, что asset(buffer) принимает Buffer с GLB и может быть синхронной или асинхронной.]
import test from 'node:test';
import assert from 'node:assert/strict';
import { asset } from './content-asset.mjs';

const GLB_MAGIC = 0x46546c67;
const JSON_CHUNK = 0x4e4f534a;
const BIN_CHUNK = 0x004e4942;

function padded(data, fill) {
  return Buffer.concat([data, Buffer.alloc((4 - (data.length % 4)) % 4, fill)]);
}

function chunk(type, data) {
  const header = Buffer.alloc(8);
  header.writeUInt32LE(data.length, 0);
  header.writeUInt32LE(type, 4);
  return Buffer.concat([header, data]);
}

// Один индексированный треугольник: позиции (float32 VEC3) и индексы (uint16).
function makeBin() {
  const bin = Buffer.alloc(42);
  [0, 0, 0, 1, 0, 0, 0, 1, 0].forEach((value, i) => bin.writeFloatLE(value, i * 4));
  [0, 1, 2].forEach((value, i) => bin.writeUInt16LE(value, 36 + i * 2));
  return bin;
}

function makeGltf() {
  return {
    asset: { version: '2.0' },
    scene: 0,
    scenes: [{ nodes: [0] }],
    nodes: [{ mesh: 0 }],
    meshes: [{ primitives: [{ attributes: { POSITION: 0 }, indices: 1, mode: 4 }] }],
    buffers: [{ byteLength: 42 }],
    bufferViews: [
      { buffer: 0, byteOffset: 0, byteLength: 36, target: 34962 },
      { buffer: 0, byteOffset: 36, byteLength: 6, target: 34963 },
    ],
    accessors: [
      { bufferView: 0, componentType: 5126, count: 3, type: 'VEC3', min: [0, 0, 0], max: [1, 1, 0] },
      { bufferView: 1, componentType: 5123, count: 3, type: 'SCALAR', min: [0], max: [2] },
    ],
  };
}

function makeGlb(mutate = () => {}) {
  const gltf = makeGltf();
  mutate(gltf);
  const body = Buffer.concat([
    chunk(JSON_CHUNK, padded(Buffer.from(JSON.stringify(gltf), 'utf8'), 0x20)),
    chunk(BIN_CHUNK, padded(makeBin(), 0)),
  ]);
  const header = Buffer.alloc(12);
  header.writeUInt32LE(GLB_MAGIC, 0);
  header.writeUInt32LE(2, 4);
  header.writeUInt32LE(header.length + body.length, 8);
  return Buffer.concat([header, body]);
}

// Ловит и синхронное исключение, и отклонённый Promise.
function assertFails(buffer) {
  return assert.rejects(async () => asset(buffer));
}

test('корректный GLB: один треугольник и один mesh', async () => {
  assert.deepStrictEqual(await asset(makeGlb()), { triangles: 1, meshes: 1 });
});

test('обрезанный файл вызывает ошибку', async (t) => {
  const glb = makeGlb();
  for (const length of [0, 8, 12, 16, glb.length - 8, glb.length - 1]) {
    await t.test(`длина ${length} байт`, () => assertFails(glb.subarray(0, length)));
  }
});

test('неверный заголовок вызывает ошибку', async (t) => {
  const cases = [
    ['magic', 0, 0],
    ['version', 4, 1],
    ['length', 8, makeGlb().length + 4],
  ];
  for (const [name, offset, value] of cases) {
    await t.test(name, () => {
      const glb = makeGlb();
      glb.writeUInt32LE(value, offset);
      return assertFails(glb);
    });
  }
});

test('отсутствие POSITION вызывает ошибку', () => {
  return assertFails(makeGlb((gltf) => {
    gltf.meshes[0].primitives[0].attributes = {};
  }));
});

test('внешний buffer вызывает ошибку', () => {
  return assertFails(makeGlb((gltf) => {
    gltf.buffers[0].uri = 'external.bin';
  }));
});

import { inspect } from './content.mjs'
import { mkdtempSync, rmSync, writeFileSync, utimesSync } from 'node:fs'
import { join } from 'node:path'
import { tmpdir } from 'node:os'
test('content: проверка исходника, экспорта, шейдеров и кадра', t=>{
  const dir = mkdtempSync(join(tmpdir(),'content-test-'))
  t.after(()=>rmSync(dir,{recursive:true,force:true}))
  const file = n=>join(dir,n)
  const c = {reference:'ref',source:'model',glb:'export',materials:'mat',lighting:'rig',scene:'scene',frame:'frame'}
  for (const name of Object.values(c)) writeFileSync(file(name),name)
  writeFileSync(file('export'),makeGlb())
  writeFileSync(file('frame'),Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jRZkAAAAASUVORK5CYII=','base64'))
  const run = ()=>{writeFileSync(file('in'),JSON.stringify(c));return inspect(file('in'))}
  assert.equal(run().next,'human-review')
  const future = Date.now()/1000+60
  utimesSync(file('rig'),future,future)
  assert.equal(run().next,'render')
  utimesSync(file('model'),future,future)
  assert.equal(run().next,'export')
  c.source = '../'
  assert.equal(run().next,'model')
})
