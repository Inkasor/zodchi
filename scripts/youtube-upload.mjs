import { readFile } from 'node:fs/promises';

const API = 'https://www.googleapis.com/youtube/v3';
const UPLOAD = 'https://www.googleapis.com/upload/youtube/v3/videos';

// file: путь к видео или Buffer; meta: поля snippet (title, description, tags, categoryId)
export async function upload(token, channel, file, meta, request = fetch, record = ()=>{}) {
  const auth = { Authorization: `Bearer ${token}` };

  const call = async (step, url, options = {}) => {
    const res = await request(url, { ...options, redirect: 'error', headers: { ...auth, ...options.headers } });
    if (!res.ok) {
      const reason=(await res.json().catch(()=>null))?.error?.errors?.[0]?.reason;
      throw new Error(`${step}: HTTP ${res.status} ${/^[a-zA-Z]+$/.test(reason??'')?reason:''}`);
    }
    return res;
  };

  const mine = await (await call('channels.list', `${API}/channels?part=id&mine=true`)).json();
  if (mine.items?.length !== 1 || mine.items[0].id !== channel) {
    throw new Error(`Канал ${channel} не принадлежит владельцу токена`);
  }

  const body = typeof file === 'string' ? await readFile(file) : file;
  const { title, description, tags, categoryId } = meta;

  const session = await call(
    'videos.insert',
    `${UPLOAD}?uploadType=resumable&part=snippet,status&notifySubscribers=false`,
    {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json; charset=UTF-8',
        'X-Upload-Content-Length': String(body.byteLength),
        'X-Upload-Content-Type': 'video/mp4',
      },
      body: JSON.stringify({
        snippet: { title, description, tags, categoryId },
        status: { privacyStatus: 'private', selfDeclaredMadeForKids: false, containsSyntheticMedia: true },
      }),
    },
  );
  const location = session.headers.get('location');
  if (!location || new URL(location).origin !== 'https://www.googleapis.com') throw new Error('videos.insert: нет заголовка Location');

  record(null);
  const sent = await call('PUT', location, {
    method: 'PUT',
    headers: { 'Content-Type': 'video/mp4' },
    body,
  });
  const { id } = await sent.json();
  if (!id) throw new Error('PUT: в ответе нет id видео');

  const listed = await (await call(
    `videos.list (id ${id})`,
    `${API}/videos?part=snippet,status&id=${encodeURIComponent(id)}`,
  )).json();
  const video = listed.items?.[0];
  if (video?.id !== id || video?.status?.privacyStatus !== 'private' || video.snippet?.channelId !== channel || ['failed','rejected','deleted'].includes(video.status.uploadStatus)) {
    throw new Error(`Проверка видео ${id} не пройдена: privacy или канал не совпадают`);
  }

  return { id, status: video.status };
}
