import { createHash, randomBytes, timingSafeEqual } from 'node:crypto';
import { once } from 'node:events';
import { readFile } from 'node:fs/promises';
import { createServer } from 'node:http';

// Адреса зафиксированы: client_secret не уйдёт по адресу, подменённому в файле клиента.
const AUTH_ENDPOINT = 'https://accounts.google.com/o/oauth2/v2/auth';
const TOKEN_ENDPOINT = 'https://oauth2.googleapis.com/token';
const SCOPES = [
  'https://www.googleapis.com/auth/youtube.upload',
  'https://www.googleapis.com/auth/youtube.readonly',
];
const CONSENT_TIMEOUT_MS = 5 * 60_000;
const TOKEN_TIMEOUT_MS = 30_000;

export async function authorize(clientPath) {
  const client = await loadClient(clientPath);
  const state = randomBytes(32).toString('base64url');
  const verifier = randomBytes(64).toString('base64url');
  const challenge = createHash('sha256').update(verifier).digest('base64url');

  const { code, redirectUri } = await receiveCode(state, (redirectUri) => {
    const url = new URL(AUTH_ENDPOINT);
    url.search = new URLSearchParams({
      client_id: client.client_id,
      redirect_uri: redirectUri,
      response_type: 'code',
      scope: SCOPES.join(' '),
      state,
      code_challenge: challenge,
      code_challenge_method: 'S256',
    }).toString();
    console.log(`Откройте ссылку в браузере на этом компьютере и разрешите доступ:\n\n${url}\n`);
  });

  return exchangeCode(client, code, verifier, redirectUri);
}

async function loadClient(clientPath) {
  let installed;
  try {
    installed = JSON.parse(await readFile(clientPath, 'utf8'))?.installed;
  } catch {
    // Исходную ошибку не пробрасываем: в ней может оказаться фрагмент файла с секретом.
    throw new Error('Не удалось прочитать или разобрать файл OAuth-клиента');
  }
  if (typeof installed?.client_id !== 'string' || typeof installed?.client_secret !== 'string') {
    throw new Error('Нужен файл OAuth-клиента типа installed с client_id и client_secret');
  }
  return { client_id: installed.client_id, client_secret: installed.client_secret };
}

async function receiveCode(state, onReady) {
  const server = createServer();
  let timer;

  try {
    server.listen(0, '127.0.0.1');
    await once(server, 'listening');
    const redirectUri = `http://127.0.0.1:${server.address().port}`;

    const result = new Promise((resolve, reject) => {
      let handled = false;

      server.on('error', () => reject(new Error('Ошибка локального OAuth-сервера')));
      server.on('request', (req, res) => {
        const reply = (status, message) => {
          res.writeHead(status, {
            'Content-Type': 'text/plain; charset=utf-8',
            'Cache-Control': 'no-store',
            Connection: 'close',
          });
          res.end(message);
        };

        let url;
        try {
          url = new URL(req.url, redirectUri);
        } catch {
          reply(400, 'Некорректный запрос');
          return;
        }
        if (req.method !== 'GET' || url.pathname !== '/') {
          reply(404, 'Не найдено');
          return;
        }
        // Чужие запросы отклоняются и не прерывают ожидание.
        if (handled || !safeEqual(url.searchParams.get('state'), state)) {
          reply(400, 'Запрос отклонён');
          return;
        }

        const code = url.searchParams.get('code');
        const denied = url.searchParams.has('error');
        if (!code && !denied) {
          reply(400, 'Нет кода авторизации');
          return;
        }

        handled = true;
        clearTimeout(timer);
        res.once('close', () => {
          if (denied) reject(new Error('Google отклонил авторизацию'));
          else resolve({ code, redirectUri });
        });
        reply(200, denied
          ? 'Авторизация не выполнена. Вернитесь в терминал.'
          : 'Ответ получен. Вернитесь в терминал.');
      });

      timer = setTimeout(
        () => reject(new Error('Истекло время ожидания авторизации')),
        CONSENT_TIMEOUT_MS,
      );
    });

    onReady(redirectUri);
    return await result;
  } finally {
    clearTimeout(timer);
    server.close();
    server.closeAllConnections();
  }
}

function safeEqual(actual, expected) {
  const a = Buffer.from(actual ?? '');
  const b = Buffer.from(expected);
  return a.length === b.length && timingSafeEqual(a, b);
}

async function exchangeCode(client, code, verifier, redirectUri) {
  let response;
  let token;
  try {
    response = await fetch(TOKEN_ENDPOINT, {
      method: 'POST',
      body: new URLSearchParams({
        ...client,
        code,
        code_verifier: verifier,
        redirect_uri: redirectUri,
        grant_type: 'authorization_code',
      }),
      redirect: 'error',
      signal: AbortSignal.timeout(TOKEN_TIMEOUT_MS),
    });
    token = await response.json();
  } catch {
    throw new Error('Не удалось получить ответ от сервера токенов Google');
  }

  // Тело ответа не выводим: в нём могут быть секреты.
  if (!response.ok || typeof token?.access_token !== 'string') {
    throw new Error(`Обмен кода на токен не выполнен (HTTP ${response.status})`);
  }
  const granted = new Set(String(token.scope ?? '').split(' '));
  if (!SCOPES.every((scope) => granted.has(scope))) {
    throw new Error('Выданы не все разрешения: нужны youtube.upload и youtube.readonly');
  }
  return token.access_token;
}