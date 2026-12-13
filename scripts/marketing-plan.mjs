const MAX_SCENES = 100
const MAX_SCENE_SECONDS = 3600
const MAX_TOTAL_SECONDS = 4 * 3600
const MAX_LINES = 3
const MAX_LINE_LENGTH = 100
const MIN_CHAPTER_SECONDS = 10
const MIN_CHAPTERS = 3
const LINE_BREAKS = /[\r\n\u2028\u2029]+/g

function isObject(value) {
  return value !== null && typeof value === 'object' && !Array.isArray(value)
}

function requireText(value, name) {
  if (typeof value !== 'string' || value.trim() === '') {
    throw new Error(`Поле ${name} должно быть непустой строкой`)
  }
}

function requireSingleLine(value, name) {
  requireText(value, name)
  if (value.search(LINE_BREAKS) !== -1) {
    throw new Error(`Поле ${name} не должно содержать переносы строк`)
  }
}

function flat(value) {
  return value.replace(LINE_BREAKS, ' ')
}

function timecode(seconds, forceHours = false) {
  const hours = Math.floor(seconds / 3600)
  const parts = [Math.floor(seconds / 60) % 60, seconds % 60]
  if (forceHours || hours > 0) parts.unshift(hours)
  return parts.map((part) => String(part).padStart(2, '0')).join(':')
}

export function validate(plan) {
  if (!isObject(plan)) throw new Error('План должен быть объектом')
  requireSingleLine(plan.title, 'title')
  requireSingleLine(plan.language, 'language')

  const { scenes } = plan
  if (!Array.isArray(scenes) || scenes.length < 1 || scenes.length > MAX_SCENES) {
    throw new Error(`Поле scenes должно быть массивом от 1 до ${MAX_SCENES} сцен`)
  }

  let total = 0
  for (const [index, scene] of scenes.entries()) {
    const name = `scenes[${index}]`
    if (!isObject(scene)) throw new Error(`Элемент ${name} должен быть объектом`)

    const { seconds, lines } = scene
    if (!Number.isInteger(seconds) || seconds < 1 || seconds > MAX_SCENE_SECONDS) {
      throw new Error(`Поле ${name}.seconds должно быть целым числом от 1 до ${MAX_SCENE_SECONDS}`)
    }

    requireSingleLine(scene.title, `${name}.title`)
    requireText(scene.voice, `${name}.voice`)
    requireText(scene.visual, `${name}.visual`)
    requireText(scene.source, `${name}.source`)

    if (!Array.isArray(lines) || lines.length < 1 || lines.length > MAX_LINES) {
      throw new Error(`Поле ${name}.lines должно содержать от 1 до ${MAX_LINES} строк`)
    }
    for (const [lineIndex, line] of lines.entries()) {
      const lineName = `${name}.lines[${lineIndex}]`
      requireSingleLine(line, lineName)
      if ([...line].length > MAX_LINE_LENGTH) {
        throw new Error(`Строка ${lineName} длиннее ${MAX_LINE_LENGTH} символов`)
      }
    }

    total += seconds
  }

  if (total > MAX_TOTAL_SECONDS) {
    throw new Error('Общая длительность сцен не должна превышать 4 часа')
  }
  return total
}

export function notes(plan) {
  const total = validate(plan)
  const output = [
    `# ${plan.title}`,
    '',
    `- **Язык** ${plan.language}`,
    `- **Длительность** ${timecode(total, true)}`
  ]

  let start = 0
  for (const [index, scene] of plan.scenes.entries()) {
    const end = start + scene.seconds
    output.push(
      '',
      `## ${index + 1}. ${scene.title}`,
      '',
      `**Таймкод** ${timecode(start, true)} – ${timecode(end, true)}`,
      '',
      `**Кадр** ${flat(scene.visual)}`,
      '',
      `**Голос** ${flat(scene.voice)}`,
      '',
      '**Тезисы**',
      '',
      ...scene.lines.map((line) => `- ${line}`),
      '',
      `**Источник** ${flat(scene.source)}`
    )
    start = end
  }

  return `${output.join('\n')}\n`
}

export function metadata(plan) {
  validate(plan)
  const { title, language, scenes } = plan
  let description = title

  const chapters = []
  let start = 0
  let length = 0
  for (const scene of scenes) {
    if (chapters.length === 0 || length >= MIN_CHAPTER_SECONDS) {
      chapters.push(`${timecode(start)} ${scene.title}`)
      length = 0
    }
    length += scene.seconds
    start += scene.seconds
  }
  // Короткий хвост объединяется с предыдущей главой
  if (length < MIN_CHAPTER_SECONDS) chapters.pop()

  if (chapters.length >= MIN_CHAPTERS) {
    description = `${title}\n\n${chapters.join('\n')}`
  }

  return { title, description, language, privacyStatus: 'private' }
}
