// Результат считает экземпляры мешей и их треугольники в активной сцене.
const SIZE = { 5120: 1, 5121: 1, 5122: 2, 5123: 2, 5125: 4, 5126: 4 };
const SHAPE = { SCALAR: [1, 1], VEC2: [1, 2], VEC3: [1, 3], VEC4: [1, 4], MAT2: [2, 2], MAT3: [3, 3], MAT4: [4, 4] };
const check = (ok, message) => { if (!ok) throw new Error(`GLB: ${message}`); };
const int = (n, min = 0) => Number.isSafeInteger(n) && n >= min;
const obj = (v) => v !== null && typeof v === 'object' && !Array.isArray(v);
const list = (v = []) => (check(Array.isArray(v) && v.every(obj), 'ожидался массив объектов'), v);
const at = (array, i) => (check(int(i) && i < array.length, 'неверная ссылка'), array[i]);

export function asset(glbBuffer) {
  check(glbBuffer instanceof Uint8Array && glbBuffer.length >= 20, 'нужен Buffer или Uint8Array');
  const { buffer, byteOffset, length } = glbBuffer;
  const data = new DataView(buffer, byteOffset, length);
  const u32 = (o) => data.getUint32(o, true);
  check(u32(0) === 0x46546c67 && u32(4) === 2 && u32(8) === length, 'неверный заголовок');
  const chunks = [];
  for (let o = 12; o < length;) {
    check(o + 8 <= length, 'обрезан заголовок chunk');
    const size = u32(o), type = u32(o + 4);
    check(size % 4 === 0 && o + 8 + size <= length, 'неверный размер chunk');
    chunks.push({ type, start: o + 8, size });
    o += 8 + size;
  }
  const [head, bin] = chunks;
  check(chunks.length === 2 && head.type === 0x4e4f534a && bin.type === 0x004e4942, 'нужны chunks JSON и BIN');
  const text = new TextDecoder('utf-8', { fatal: true }).decode(glbBuffer.subarray(head.start, head.start + head.size));
  const gltf = JSON.parse(text);
  check(obj(gltf) && gltf.asset?.version === '2.0', 'нужен glTF 2.0');
  check(!gltf.extensionsRequired?.length, 'обязательные расширения не поддерживаются');
  const [buffers, views, accessors, images, scenes, nodes, meshes] =
    ['buffers', 'bufferViews', 'accessors', 'images', 'scenes', 'nodes', 'meshes'].map((key) => list(gltf[key]));
  check([...buffers, ...images].every((x) => x.uri === undefined), 'URI запрещены');
  const total = buffers[0]?.byteLength;
  check(buffers.length === 1 && int(total, 1) && total <= bin.size && bin.size - total <= 3, 'неверный BIN buffer');
  for (const v of views) {
    const { byteOffset: o = 0, byteLength: n, byteStride: s } = v;
    check(v.buffer === 0 && int(o) && int(n, 1) && o + n <= total, 'неверный bufferView');
    check(s === undefined || (int(s, 4) && s <= 252 && s % 4 === 0), 'неверный byteStride');
  }
  for (const image of images) at(views, image.bufferView);
  const layouts = accessors.map((a) => {
    const view = at(views, a.bufferView), unit = SIZE[a.componentType], shape = SHAPE[a.type];
    check(unit && shape && int(a.count, 1) && a.sparse === undefined, 'неверный accessor');
    const [cols, rows] = shape, offset = a.byteOffset ?? 0;
    const width = cols > 1 ? cols * Math.ceil((rows * unit) / 4) * 4 : rows * unit;
    const stride = view.byteStride ?? width, start = (view.byteOffset ?? 0) + offset;
    check(int(offset) && offset % unit === 0 && start % unit === 0 && stride % unit === 0, 'неверное выравнивание');
    check(stride >= width && offset + stride * (a.count - 1) + width <= view.byteLength, 'accessor вне bufferView');
    return { start: bin.start + start, stride, unit };
  });
  const counts = meshes.map((mesh) => list(mesh.primitives).reduce((sum, p) => {
    check((p.mode ?? 4) === 4 && obj(p.attributes), 'нужны треугольники (mode 4)');
    const id = p.attributes.POSITION, pos = at(accessors, id), { start, stride } = layouts[id];
    check(pos.type === 'VEC3' && pos.componentType === 5126, 'POSITION должен быть FLOAT VEC3');
    check([pos.min, pos.max].every((b) => Array.isArray(b) && b.length === 3 && b.every(Number.isFinite)), 'неверные min/max');
    check(Object.values(p.attributes).every((i) => at(accessors, i).count === pos.count), 'разный count атрибутов');
    for (let i = 0; i < pos.count; i++) for (let k = 0; k < 3; k++) {
      const x = data.getFloat32(start + i * stride + k * 4, true);
      check(Number.isFinite(x) && x >= Math.fround(pos.min[k]) && x <= Math.fround(pos.max[k]), 'POSITION вне min/max');
    }
    let count = pos.count;
    if (p.indices !== undefined) {
      const a = at(accessors, p.indices), l = layouts[p.indices];
      check(a.type === 'SCALAR' && [5121, 5123, 5125].includes(a.componentType) && l.stride === l.unit, 'неверные indices');
      const read = { 1: 'getUint8', 2: 'getUint16', 4: 'getUint32' }[l.unit];
      for (let i = 0; i < a.count; i++) check(data[read](l.start + i * l.unit, true) < pos.count, 'индекс вне диапазона');
      count = a.count;
    }
    check(count % 3 === 0, 'число вершин не кратно 3');
    return sum + count / 3;
  }, 0));
  const roots = at(scenes, gltf.scene ?? 0).nodes;
  check(Array.isArray(roots) && roots.length > 0, 'сцена без узлов');
  const stack = [...roots], seen = new Set(), result = { triangles: 0, meshes: 0 };
  while (stack.length) {
    const id = stack.pop(), node = at(nodes, id);
    check(!seen.has(id), 'цикл или повтор узла');
    seen.add(id);
    check(node.children === undefined || Array.isArray(node.children), 'неверные children');
    for (const child of node.children ?? []) stack.push(child);
    if (node.mesh !== undefined) { result.triangles += at(counts, node.mesh); result.meshes++; }
  }
  check(int(result.triangles, 1) && int(result.meshes, 1), 'в сцене нет геометрии');
  return result;
}
