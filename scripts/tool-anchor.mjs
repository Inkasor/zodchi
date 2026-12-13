import { lstatSync, readFileSync } from 'node:fs';
import { join, resolve } from 'node:path';

const LIMIT = 65536;
const SOURCE = /\.(?:[cm]?[jt]s|[jt]sx|rs|cs|bsl|os)$/i;
const SKIP = /(^|\/)(\.|(tests?|__tests__|specs?|fixtures|node_modules|vendor|dist|target|bin|obj)\/)|\.(test|spec)\.|_test\.|(^|\/)test_|\.d\.[cm]?ts$/i;
const CS_TEST = /[a-z0-9]Tests?\.cs$/;
const SECRET = /secret|credential|passw|token(?!i[sz])|api[_-]?key|private[_-]?key|id_rsa/i;
const MASK = {
  js: /\/\/[^\n]*|\/\*[\s\S]*?\*\/|'(?:\\[\s\S]|[^'\\\n])*'|"(?:\\[\s\S]|[^"\\\n])*"|`(?:\\[\s\S]|[^`\\])*`|(?<=(?:^|[-(,=:[!&|?{};+*%<>~^]|\breturn|\btypeof|\bcase)[ \t]*)\/(?![/*])(?:\\.|\[(?:\\.|[^\]\\\n])*\]|[^/\\\n[])+\//gm,
  rs: /\/\/[^\n]*|\/\*[\s\S]*?\*\/|\bb?r(#*)"[\s\S]*?"\1|"(?:\\[\s\S]|[^"\\])*"|'(?:\\(?:u\{[0-9a-fA-F]+\}|x[0-9a-fA-F]{2}|.)|[^'\\\n])'/g,
  cs: /\/\/[^\n]*|\/\*[\s\S]*?\*\/|\$*("{3,})[\s\S]*?\1|(?:\$@|@\$|@)"(?:""|[^"])*"|\$?"(?:\\.|[^"\\\n])*"|'(?:\\[^\n]+?|[^'\\\n])'/g,
  bsl: /\/\/[^\n]*|"(?:""|[^"])*"|'[\d .:\-/]*'/g,
};
const DECL = {
  js: [/^[ \t]*(export\s+(?:default\s+)?)?(?:async\s+)?function\b\s*\*?\s*([A-Za-z_$][\w$]*)\s*(?:<[^<>()]*>)?\s*\(/dgm,
    /^[ \t]*(export\s+)?const\s+([A-Za-z_$][\w$]*)\s*(?::[^=\n]+)?=\s*(?:async\s*)?\(/dgm],
  rs: [/^[ \t]*(pub(?:\([^)\n]*\))?\s+)?(?:(?:async|const|unsafe)\s+)*fn\s+([A-Za-z_]\w*)\s*(?:<[^()]*?>)?\s*\(/dgm],
  cs: [/^[ \t]*(?:(public)|internal|protected|private)\s+(?:(?:static|async|virtual|override|sealed|partial|new)\s+)*(?!(?:class|record|struct|delegate)\b)[\w<>[\],.?]+\s+([A-Za-z_]\w*)\s*(?:<[^()\n]*>)?\s*\(/dgm],
  bsl: [/^[ \t]*(?:(?:Асинх|Async)\s+)?(?:Процедура|Функция|Procedure|Function)\s+([\p{L}_][\p{L}\p{N}_]*)\s*\(/dgimu],
};

function read(root, file) {
  const parts = file.split('/');
  if (/^\/|[:\0]/.test(file) || parts.some(part => !part || part === '.' || part === '..')) return null;
  let path = resolve(root);
  let stat = lstatSync(path);
  for (const part of parts) {
    if (stat.isSymbolicLink()) return null;
    path = join(path, part);
    stat = lstatSync(path);
  }
  if (!stat.isFile() || stat.nlink > 1 || stat.size > LIMIT) return null;
  const data = readFileSync(path);
  return data.length > LIMIT || data.includes(0) ? null : data.toString('utf8').replace(/^\uFEFF/, '').replace(/\r\n?/g, '\n');
}

function mask(text, lang) {
  let bad = false;
  const code = text.replace(MASK[lang], token => {
    if (/^(`|\$|@\$)/.test(token) && token.split('{').length !== token.split('}').length) bad = true;
    return token.replace(/[^\n]/g, ' ');
  });
  return bad || (lang === 'rs' ? /"|\/\*/ : /["'`]|\/\*/).test(code) ? null : code.split('#[cfg(test)]')[0];
}

function close(code, start, open, shut) {
  for (let i = start, depth = 0; i < code.length; i++) {
    if (code[i] === open) depth++;
    else if (code[i] === shut && --depth === 0) return i;
  }
  return -1;
}

function params(list, lang) {
  const parts = [''];
  let depth = 0;
  for (let i = 0; i < list.length; i++) {
    if ('([{<'.includes(list[i])) depth++;
    else if (')]}>'.includes(list[i]) && !(list[i] === '>' && '=-'.includes(list[i - 1]))) depth--;
    if (list[i] === ',' && depth === 0) parts.push('');
    else parts[parts.length - 1] += list[i];
  }
  const name = { js: /^\s*(?:\.\.\.)?([A-Za-z_$][\w$]*)/, rs: /^\s*(?:mut\s+)?([A-Za-z_]\w*)\s*:/,
    cs: /([A-Za-z_]\w*)\s*(?:=[^=]*)?$/, bsl: /^\s*(?:(?:Знач|Val)\s+)?([\p{L}_][\p{L}\p{N}_]*)/iu }[lang];
  return parts.map(part => ({ name: part.trim().match(name)?.[1], optional: /=(?!>)/.test(part) }))
    .filter(param => param.name && param.name !== 'self');
}

function body(code, end, lang) {
  const tail = code.slice(end + 1);
  if (lang === 'bsl') return tail.split(/КонецПроцедуры|КонецФункции|EndProcedure|EndFunction/i)[0];
  const mark = /\{|=>|;/.exec(tail);
  if (!mark || mark[0] === ';') return null;
  let rest = tail.slice(mark.index);
  if (mark[0] === '=>') rest = rest.slice(2).trimStart();
  if (!rest.startsWith('{')) return rest.split(/;|\n(?!\s)/)[0];
  const last = close(rest, 0, '{', '}');
  return last < 0 ? null : rest.slice(0, last + 1);
}

function threshold(text, list) {
  for (const { name } of list.slice(0,16)) {
    if (name.length > 64 || SECRET.test(name)) continue;
    const id = `(?<![\\p{L}\\p{N}_$.])${name.replace(/\$/g, '\\$')}(?![\\p{L}\\p{N}_$])`;
    if (new RegExp(`${id}\\s*(?:(?:[-+*/]?=)(?!=)|\\+\\+|--)`, 'u').test(text)) continue;
    const found = new RegExp(`${id}\\s*(?:>=|<=|===|!==|==|!=|>|<)\\s*(-?\\d{1,6})(?![\\w.]|\\s*[-+*/%])`, 'u').exec(text);
    if (found) return { name, value: Number(found[1]) };
  }
  return null;
}

export function anchor(root, profile) {
  const files = (Array.isArray(profile?.files) ? profile.files : []).filter(file => typeof file === 'string')
    .map(file => file.replaceAll('\\', '/'))
    .filter(file => SOURCE.test(file) && !SKIP.test(file) && !CS_TEST.test(file) && !SECRET.test(file)).slice(0, 8);
  let best = null;
  for (const file of files) {
    let text;
    try { text = read(root, file); } catch { continue; }
    if (text === null) continue;
    const ext = file.slice(file.lastIndexOf('.') + 1).toLowerCase();
    const lang = ext === 'rs' || ext === 'cs' ? ext : ext === 'bsl' || ext === 'os' ? 'bsl' : 'js';
    let code = mask(text, lang);
    if (code === null) continue;
    if (lang === 'js') code = code.replace(/^(\s*(?:export\s+)?const\s+[\w$]+\s*=\s*(?:async\s+)?)([a-zA-Z_$][\w$]*)\s*=>/gm, '$1($2)=>');
    const listed = [...code.matchAll(/^export\s*\{([^}]*)\}/gm)].flatMap(m => m[1].split(',').map(item => item.trim().split(/\s+/)[0]));
    for (const [index, pattern] of DECL[lang].entries()) for (const match of code.matchAll(pattern)) {
      const group = lang === 'bsl' ? 1 : 2;
      const symbol = match[group];
      const open = match.index + match[0].length - 1;
      const end = close(code, open, '(', ')');
      if (end < 0 || symbol.length > 80 || SECRET.test(symbol)) continue;
      if (lang === 'js' && index === 1 && !/^\s*(?::[^=;{]+)?=>/.test(code.slice(end + 1))) continue;
      const inner = body(code, end, lang);
      if (inner === null) continue;
      const list = params(code.slice(open + 1, end), lang);
      const exported = lang === 'bsl' ? /^\s*(Экспорт|Export)/i.test(code.slice(end + 1)) : Boolean(match[1]) || listed.includes(symbol);
      const limit = threshold(inner, list);
      const score = (exported ? 4 : 0) + (list.length ? 2 : 0) + (limit ? 1 : 0);
      if (best && best.score >= score) continue;
      const param = list.find(item => item.optional) ?? list[0];
      if (param && (SECRET.test(param.name) || param.name.length > 64)) continue;
      const collection = lang === 'js' && param && /^(?:ids|items|files|rows|values|entries|lines|checks)$/.test(param.name)
        && new RegExp('\\b'+param.name+'\\s*\\.\\s*(?:map|filter|reduce|some|every|find)\\s*\\(').test(inner);
      const example = limit
        ? `Проверьте ${symbol} при ${limit.name} = ${limit.value - 1}, ${limit.value}, ${limit.value + 1} и запишите результат для каждого значения.`
        : collection
          ? `Сравните результат ${symbol} для пустого массива ${param.name} и массива с одним допустимым элементом.`
        : param?.optional
          ? `Вызовите ${symbol} без аргумента ${param.name} и с явно заданным значением, затем сравните результаты.`
          : param
            ? `Сравните обычное и граничное значения параметра ${param.name} в ${symbol}. Сначала уточните допустимый диапазон.`
            : `Вызовите ${symbol} и запишите результат до внесения правки.`;
      best = { score, result: { file, symbol, line: code.slice(0, match.indices[group][0]).split('\n').length, example } };
    }
  }
  return best?.result ?? null;
}
