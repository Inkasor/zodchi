import test from 'node:test';
import assert from 'node:assert/strict';
import {parseScope} from './project-expert.mjs';

const profile = {files: ['src/a.mjs', 'src/b.mjs'], create: ['src/new.mjs']};
const good = {steps: ['change a'], files: ['src/a.mjs'], create: ['src/new.mjs'], risk: false};
const answer = (patch = {}) => JSON.stringify({...good, ...patch});
const schema = {message: 'gateway answer does not match the scope schema'};

test('a valid scope answer is returned whole', () => {
  assert.deepEqual(parseScope(answer(), profile), good);
});

test('an empty create list is accepted', () => {
  assert.deepEqual(parseScope(answer({create: []}), profile).create, []);
  assert.deepEqual(parseScope(answer({create: []}), {files: profile.files}).create, []);
});

test('non-JSON, fenced and oversized answers are rejected', () => {
  const strict = {message: 'gateway answer is not strict JSON'};
  assert.throws(() => parseScope('plan', profile), strict);
  assert.throws(() => parseScope('```json\n' + answer() + '\n```', profile), strict);
  assert.throws(() => parseScope('', profile), strict);
  assert.throws(() => parseScope(' '.repeat((1 << 17) + 1), profile), {message: 'gateway answer is oversized'});
});

test('wrong shapes are rejected', () => {
  for (const output of ['[]', 'null', '{}', answer({commands: []}), answer({risk: undefined})]) {
    assert.throws(() => parseScope(output, profile), schema);
  }
});

test('invalid steps are rejected', () => {
  for (const steps of [[], Array(13).fill('step'), [''], ['  '], ['x'.repeat(2001)], [1], 'step']) {
    assert.throws(() => parseScope(answer({steps}), profile), schema);
  }
});

test('invalid files, create and risk are rejected', () => {
  const patches = [
    {files: []},
    {files: ['src/other.mjs']},
    {files: ['src/new.mjs']},
    {files: ['src/a.mjs', 'src/a.mjs']},
    {create: ['src/a.mjs']},
    {create: ['src/new.mjs', 'src/new.mjs']},
    {create: 'src/new.mjs'},
    {risk: 'true'},
  ];
  for (const patch of patches) {
    assert.throws(() => parseScope(answer(patch), profile), schema);
  }
  assert.throws(() => parseScope(answer(), {files: profile.files}), schema);
});

test('duplicate keys are rejected', () => {
  const output = answer().replace('"risk":false', '"risk":true,"risk":false');
  assert.throws(() => parseScope(output, profile), {message: 'gateway answer contains duplicate keys'});
});
