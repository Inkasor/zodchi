import test from 'node:test'
import assert from 'node:assert/strict'
import { validate, notes, metadata } from './marketing-plan.mjs'

const scene = (seconds, index = 0) => ({
  seconds,
  title: `Сцена ${index + 1}`,
  lines: ['Строка'],
  voice: 'Голос',
  visual: 'Кадр',
  source: 'Источник'
})

const plan = (...durations) => ({
  title: 'Ролик',
  language: 'ru',
  scenes: durations.map(scene)
})

const stamps = text => [...text.matchAll(/\b(?:\d{1,2}:)?\d{2}:\d{2}\b/g)]
  .map(([stamp]) => stamp.split(':').reduce((sum, part) => sum * 60 + Number(part), 0))

const rejects = (label, change) => {
  const value = plan(3)
  change(value)
  assert.throws(() => validate(value), undefined, label)
}

test('validate возвращает общую длительность', () => {
  assert.equal(validate(plan(3, 27, 30, 30)), 90)
})

test('validate принимает граничные значения', () => {
  assert.equal(validate(plan(1)), 1)
  assert.equal(validate(plan(3600)), 3600)
  assert.equal(validate(plan(...Array(100).fill(1))), 100)
  assert.equal(validate(plan(3600, 3600, 3600, 3600)), 14400)

  const value = plan(3)
  value.scenes[0].lines = ['Первая', 'Вторая', 'Третья']
  assert.equal(validate(value), 3)
})

test('validate отклоняет неверную длительность и число сцен', () => {
  for (const seconds of [undefined, 0, -1, 1.5, 3601, '3', NaN, Infinity]) {
    rejects(`seconds ${String(seconds)}`, value => { value.scenes[0].seconds = seconds })
  }
  assert.throws(() => validate(plan()))
  assert.throws(() => validate(plan(...Array(101).fill(1))))
  assert.throws(() => validate(plan(3600, 3600, 3600, 3600, 1)))
})

test('validate отклоняет неверную структуру', () => {
  assert.throws(() => validate(null))
  for (const scenes of [undefined, null, {}, 'сцены', [null]]) {
    rejects(`scenes ${String(scenes)}`, value => { value.scenes = scenes })
  }
})

test('validate требует строковые поля', () => {
  for (const bad of [undefined, null, '', 1]) {
    for (const key of ['title', 'language']) {
      rejects(`${key} ${String(bad)}`, value => { value[key] = bad })
    }
    for (const key of ['title', 'voice', 'visual', 'source']) {
      rejects(`scene ${key} ${String(bad)}`, value => { value.scenes[0][key] = bad })
    }
  }
})

test('validate проверяет lines', () => {
  for (const lines of [undefined, 'Строка', [], [''], [1], ['Строка', ''], ['1', '2', '3', '4']]) {
    rejects(`lines ${JSON.stringify(lines)}`, value => { value.scenes[0].lines = lines })
  }
})

test('notes создаёт Markdown с таймкодами HH:MM:SS', () => {
  const result = notes(plan(3, 27, 30, 30))
  assert.equal(typeof result, 'string')
  for (const stamp of ['00:00:00', '00:00:03', '00:00:30', '00:01:00']) {
    assert.ok(result.includes(stamp), stamp)
  }
})

test('notes переносит секунды в часы', () => {
  assert.ok(notes(plan(3600, 30)).includes('01:00:00'))
})

test('metadata возвращает приватные метаданные', () => {
  const value = plan(3, 27, 30, 30)
  const result = metadata(value)
  assert.deepEqual(Object.keys(result).sort(), ['description', 'language', 'privacyStatus', 'title'])
  assert.equal(result.title, value.title)
  assert.equal(result.language, value.language)
  assert.equal(result.privacyStatus, 'private')
  assert.equal(typeof result.description, 'string')
})

test('metadata объединяет короткое начало с первой длинной сценой', () => {
  const { description } = metadata(plan(3, 27, 30, 30))
  assert.ok(description.includes('00:30'))
  assert.ok(!description.includes('00:03'))
  assert.deepEqual(stamps(description), [0, 30, 60])
})

test('metadata не создаёт меньше трёх глав', () => {
  for (const durations of [[30], [30, 30], [5, 5], [3, 3, 3]]) {
    assert.deepEqual(stamps(metadata(plan(...durations)).description), [], durations.join('+'))
  }
})

test('metadata соблюдает интервалы между главами', () => {
  for (const durations of [[10, 10, 10], [30, 3, 30, 30], [30, 30, 30, 5], [3, 3, 3, 3, 30, 30, 30]]) {
    const starts = stamps(metadata(plan(...durations)).description)
    const label = durations.join('+')
    assert.ok(starts.length === 0 || starts.length >= 3, label)
    if (starts.length) assert.equal(starts[0], 0, label)
    for (let index = 1; index < starts.length; index++) {
      assert.ok(starts[index] - starts[index - 1] >= 10, label)
    }
  }
})
