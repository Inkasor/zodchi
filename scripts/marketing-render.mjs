import { execFile } from 'node:child_process'
import { existsSync } from 'node:fs'
import { writeFile } from 'node:fs/promises'
import { createRequire } from 'node:module'
import { isAbsolute, join } from 'node:path'
import { promisify } from 'node:util'

const WIDTH = 1920
const HEIGHT = 1080
const FPS = 30
const LIST = 'slides.ffconcat'
const OUTPUT = 'presentation.mp4'
const run = promisify(execFile)

function override(name, fallback) {
  const value = process.env[name]
  if (!value) return fallback
  if (!isAbsolute(value)) throw new Error(`Переменная ${name} должна содержать абсолютный путь`)
  return value
}

function isFrame(frame) {
  return typeof frame?.svg === 'string' && Number.isInteger(frame.seconds) && frame.seconds > 0
}

export async function render(dir, frames) {
  if (!Array.isArray(frames) || frames.length === 0 || !frames.every(isFrame)) {
    throw new Error('Нужен непустой массив кадров с svg и целым положительным seconds')
  }
  const output = join(dir, OUTPUT)
  if (existsSync(output)) throw new Error(`Файл ${OUTPUT} уже существует`)

  const sharp = createRequire(import.meta.url)(override('ZODCHI_SHARP', 'sharp'))
  const ffmpeg = override('ZODCHI_FFMPEG', 'ffmpeg')
  const ffprobe = override('ZODCHI_FFPROBE', 'ffprobe')
  // cwd в доверенной папке не даёт Windows взять программу из текущего каталога процесса
  const options = { cwd: dir, windowsHide: true }

  const list = ['ffconcat version 1.0']
  let total = 0
  let name
  for (const [index, { svg, seconds }] of frames.entries()) {
    name = `slide-${String(index).padStart(3, '0')}.png`
    const png = await sharp(Buffer.from(svg))
      .resize(WIDTH, HEIGHT)
      .flatten({ background: '#000000' })
      .png({ compressionLevel: 1 })
      .toBuffer()
    await writeFile(join(dir, name), png, { flag: 'wx' })
    list.push(`file ${name}`, `duration ${seconds}`)
    total += seconds
  }
  // Повтор последнего слайда задаёт конец его интервала, лишнее отсекает -frames:v
  list.push(`file ${name}`)
  await writeFile(join(dir, LIST), `${list.join('\n')}\n`, { flag: 'wx' })

  const count = total * FPS
  await run(ffmpeg, [
    '-nostdin', '-v', 'error', '-n',
    '-f', 'concat', '-i', LIST,
    '-vf', `fps=${FPS},format=yuv420p`,
    '-frames:v', String(count),
    '-c:v', 'libx264', '-preset', 'ultrafast', '-threads', '4', '-tune', 'stillimage', '-bf', '0',
    '-an', OUTPUT
  ], options)

  const { stdout } = await run(ffprobe, [
    '-v', 'error', '-count_frames',
    '-show_entries', 'stream=codec_type,codec_name,width,height,pix_fmt,r_frame_rate,nb_read_frames:format=duration',
    '-of', 'json', OUTPUT
  ], options)
  const { streams, format } = JSON.parse(stdout)
  const [video] = streams
  const valid = streams.length === 1 &&
    video.codec_type === 'video' &&
    video.codec_name === 'h264' &&
    video.width === WIDTH &&
    video.height === HEIGHT &&
    video.pix_fmt === 'yuv420p' &&
    video.r_frame_rate === `${FPS}/1` &&
    Number(video.nb_read_frames) === count &&
    Math.abs(Number(format.duration) - total) < 0.5 / FPS
  if (!valid) throw new Error(`Проверка ${OUTPUT} не пройдена ${stdout}`)

  return output
}
