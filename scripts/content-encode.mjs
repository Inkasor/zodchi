import { spawnSync } from 'node:child_process';
import { closeSync, constants, copyFileSync, existsSync, mkdtempSync, openSync, readSync, rmSync, statSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';

const SIGNATURE = '89504e470d0a1a0a';

function run(bin, args) {
  const r = spawnSync(bin, args, { shell: false, encoding: 'utf8', maxBuffer: 16 * 1024 * 1024, windowsHide: true });
  if (r.error) throw r.error;
  if (r.status !== 0) throw new Error(`${bin}: код ${r.status ?? r.signal}: ${r.stderr}`);
  return r.stdout;
}

function checkPng(file, width, height) {
  const stat = statSync(file);
  if (!stat.isFile() || stat.size === 0) throw new Error(`Пустой или не файл: ${file}`);
  const head = Buffer.alloc(24);
  const fd = openSync(file, 'r');
  try {
    if (readSync(fd, head, 0, 24, 0) !== 24) throw new Error(`Обрезанный PNG: ${file}`);
  } finally {
    closeSync(fd);
  }
  if (head.toString('hex', 0, 8) !== SIGNATURE || head.toString('ascii', 12, 16) !== 'IHDR') throw new Error(`Не PNG: ${file}`);
  if (head.readUInt32BE(16) !== width || head.readUInt32BE(20) !== height) throw new Error(`Неверные размеры: ${file}`);
}

export async function encode({ ffmpeg, ffprobe, dir, fps, count, width, height, output }) {
  for (const [name, value] of Object.entries({ count, width, height })) {
    if (!Number.isSafeInteger(value) || value <= 0) throw new Error(`Недопустимый параметр ${name}`);
  }
  if (width % 2 || height % 2) throw new Error('Для yuv420p width и height должны быть чётными');
  const [num, den = 1] = String(fps).split('/').map(Number);
  if (!(num > 0 && den > 0 && Number.isFinite(num / den))) throw new Error('Недопустимый fps');

  const source = resolve(dir);
  const target = resolve(output);
  if (existsSync(target)) throw new Error(`Файл уже существует: ${target}`);
  for (let i = 1; i <= count; i++) checkPng(join(source, `${String(i).padStart(4, '0')}.png`), width, height);

  const temp = mkdtempSync(join(dirname(target), '.encode-'));
  try {
    const draft = join(temp, 'out.mp4');
    const pattern = join(source.replaceAll('%', '%%'), '%04d.png');
    run(ffmpeg, ['-hide_banner', '-v', 'error', '-n', '-framerate', String(fps), '-start_number', '1', '-i', pattern,
      '-frames:v', String(count), '-an', '-c:v', 'libx264', '-crf', '16', '-pix_fmt', 'yuv420p',
      '-r', String(fps), '-movflags', '+faststart', draft]);
    const info = JSON.parse(run(ffprobe, ['-v', 'error', '-count_frames', '-show_entries',
      'stream=codec_type,width,height,nb_read_frames,r_frame_rate,duration:format=duration', '-of', 'json', draft]));
    const streams = info.streams ?? [];
    if (streams.some((s) => s.codec_type === 'audio')) throw new Error('В результате есть звук');
    const video = streams[0];
    if (streams.length !== 1 || video.codec_type !== 'video') throw new Error('Ожидался ровно один видеопоток');
    if (video.width !== width || video.height !== height) throw new Error('Неверные размеры видео');
    if (Number(video.nb_read_frames) !== count) throw new Error('Неверное число кадров');
    const [rateNum, rateDen] = video.r_frame_rate.split('/').map(Number);
    if (Math.abs(rateNum / rateDen - num / den) > 1e-6) throw new Error('Неверный fps');
    const seconds = (count * den) / num;
    for (const duration of [video.duration, info.format?.duration]) {
      if (!(Math.abs(Number(duration) - seconds) <= 0.002)) throw new Error('Неверная длительность');
    }
    copyFileSync(draft, target, constants.COPYFILE_EXCL);
    return { count, fps, width, height, seconds };
  } finally {
    rmSync(temp, { recursive: true, force: true });
  }
}
