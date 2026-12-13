import { spawnSync } from 'node:child_process';
import { readdirSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import { isAbsolute, join, resolve } from 'node:path';

const SHOT_TOLERANCE = 0.09;
const AUDIO_TOLERANCE = 0.1;
// Небольшой запас на округление при кодировании AAC и сборке контейнера.
const OUTPUT_TOLERANCE = 0.15;

function check(condition, message) {
  if (!condition) throw new Error(message);
}

const isObject = (value) => value !== null && typeof value === 'object' && !Array.isArray(value);
const isName = (value) => typeof value === 'string' && value.trim() !== '';
const near = (value, expected, tolerance) => Math.abs(Number(value) - expected) <= tolerance;

function run(variable, fallback, args) {
  const command = process.env[variable] || fallback;
  const result = spawnSync(command, args, {
    shell: false, encoding: 'utf8', windowsHide: true, timeout: 600000, maxBuffer: 16 * 1024 * 1024,
  });
  check(!result.error, `Не удалось запустить ${fallback}: ${result.error?.message}`);
  check(result.status === 0,
    `Ошибка ${fallback} (код ${result.status ?? result.signal}): ${result.stderr?.trim().slice(-2000)}`);
  return result.stdout;
}

function probe(path) {
  const output = run('ZODCHI_FFPROBE', 'ffprobe',
    ['-v', 'error', '-protocol_whitelist', 'file', '-print_format', 'json', '-show_format', '-show_streams', path]);
  const { streams = [], format = {} } = JSON.parse(output);
  const video = streams.filter((stream) => stream.codec_type === 'video');
  const audio = streams.filter((stream) => stream.codec_type === 'audio');
  return { video, audio, format };
}

function locate(file, name) {
  const path = file(name);
  check(typeof path === 'string' && isAbsolute(path), `Ожидался абсолютный путь: ${name}`);
  return path;
}

function concatLine(path) {
  check(!/[\r\n']/.test(path), `Недопустимые символы в пути: ${JSON.stringify(path)}`);
  return `file '${process.platform === 'win32' ? path.replaceAll('\\', '/') : path}'`;
}

export async function assemble(c, file, out) {
  check(isObject(c) && isName(c.revision) && isObject(c.approvals), 'Некорректное описание кампании');
  check(Array.isArray(c.shots) && c.shots.length > 0, 'Список кадров пуст или некорректен');
  check(c.shots.every((shot) => isObject(shot) && isName(shot.file)
    && Number.isSafeInteger(shot.seconds) && shot.seconds > 0), 'Некорректное описание кадра');
  check(isName(c.audio), 'Не указана звуковая дорожка');
  check(typeof file === 'function' && isName(out), 'Некорректные аргументы сборки');
  const directory = resolve(out);
  check(readdirSync(directory).length === 0, 'Выходной каталог должен быть пустым');

  let signature;
  const lines = c.shots.map((shot) => {
    const path = locate(file, shot.file);
    const line = concatLine(path);
    const { video: [video, extra], audio, format } = probe(path);
    check(video && !extra && audio.length === 0 && format.format_name?.split(',').includes('mp4'),
      `Нужен MP4 с одной видеодорожкой без звука: ${shot.file}`);
    check(video.codec_name === 'h264' && ['1280x720', '720x1280', '1920x1080', '1080x1920'].includes(video.width + 'x' + video.height)
      && video.r_frame_rate === '24/1' && video.avg_frame_rate === '24/1',
      `Нужен H.264 720p или 1080p, 24 кадра/с: ${shot.file}`);
    check(near(video.duration ?? format.duration, shot.seconds, SHOT_TOLERANCE),
      `Неверная длительность кадра: ${shot.file}`);
    const current = JSON.stringify([video.width, video.height, video.profile, video.level, video.pix_fmt, video.time_base]);
    signature ??= current;
    check(current === signature, `Параметры кодирования отличаются: ${shot.file}`);
    return line;
  });

  const seconds = c.shots.reduce((sum, shot) => sum + shot.seconds, 0);
  const soundtrack = locate(file, c.audio);
  const sound = probe(soundtrack);
  check(sound.format.format_name === 'wav' && sound.audio.length === 1 && sound.video.length === 0,
    'Звуковая дорожка должна быть файлом WAV');
  check(near(sound.format.duration, seconds, AUDIO_TOLERANCE),
    'Длительность WAV не совпадает с суммой кадров');

  const list = join(directory, 'shots.txt');
  const temporary = join(directory, 'preview.partial.mp4');
  try {
    writeFileSync(list, `${lines.join('\n')}\n`, { flag: 'wx' });
    run('ZODCHI_FFMPEG', 'ffmpeg', [
      '-v', 'error', '-nostdin', '-f', 'concat', '-safe', '0', '-protocol_whitelist', 'file', '-i', list, '-protocol_whitelist', 'file', '-i', soundtrack,
      '-map', '0:v:0', '-map', '1:a:0', '-c:v', 'copy',
      '-c:a', 'aac', '-ac', '2', '-movflags', '+faststart', temporary,
    ]);
    const { video, audio, format } = probe(temporary);
    check(video.length === 1 && video[0].codec_name === 'h264'
      && audio.length === 1 && audio[0].codec_name === 'aac' && audio[0].channels === 2,
      'В результате отсутствуют нужные видео- и звуковая дорожки');
    check([video[0], audio[0], format].every((item) => near(item.duration, seconds, OUTPUT_TOLERANCE)),
      'Неверная длительность результата');
    renameSync(temporary, join(directory, 'preview.mp4'));
  } finally {
    rmSync(list, { force: true });
    rmSync(temporary, { force: true });
  }
  return { seconds, shots: c.shots.length };
}
