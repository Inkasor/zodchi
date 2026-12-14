// Source policy is shared by local checks, the hot gate and release builds.
import {execFileSync} from 'node:child_process';
import {createHash} from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';

export function inventory(root) {
  return execFileSync('git', ['ls-files','--cached','--others','--exclude-standard','-z'],
    {cwd:root, encoding:'utf8', windowsHide:true}).split('\0').filter(Boolean).sort();
}

const SCRIPT_EXTENSION = /^\.(?:[cm]?[jt]sx?|ps1|psm1|sh|bash|zsh|py|pyw)$/;
const TEST_DIRECTORY = /(?:^|\/)(?:tests?|__tests__|__specs__)\//i;
const TEST_PREFIX = /(?:^|\/)(?:test|spec)[._-]/i;
const TEST_SUFFIX = /[._-](?:tests?|spec)\.[^/]+$/i;
const TEST_FRAMEWORK = /['"]node:(?:test(?:\/reporters)?)['"]|['"](?:vitest|mocha|@jest\/globals)['"]/;
// Matches shell text and argv lists, including quoted or escaped-quoted words.
const NODE_TEST_COMMAND = /\bnode(?:\.exe)?(?:\\?['"])?[\s,]+(?:@?[([]\s*)?(?:\\?['"])?--test\b/i;
const SELF_TEST_FLAG = /--self[-]test\b/i;

function isTestScriptPath(file) {
  return TEST_DIRECTORY.test(file) || TEST_PREFIX.test(file) || TEST_SUFFIX.test(file);
}

export function sourcePolicy(root, files) {
  const problems = [];
  for (const file of files) {
    const fail = rule => problems.push(rule+' '+file);
    const ext = path.extname(file).toLowerCase();
    const script = SCRIPT_EXTENSION.test(ext);
    const full = path.join(root,file);
    if (!script && ext!=='.rs' && !/^\.github\/workflows\/.*\.ya?ml$|^config\/.*\.json$/.test(file)) continue;
    if (!fs.lstatSync(full).isFile()) { fail('regular_file_required'); continue; }
    const code = fs.readFileSync(full,'utf8');
    if (ext==='.rs') {
      if (!file.startsWith('gateway/tests/') &&
        /#\s*\[\s*(?:[a-zA-Z_]\w*\s*::\s*)*(?:test\b|cfg(?:_attr)?\s*\([^\]]*\btest\b)/.test(code))
        fail('rust_tests');
      continue;
    }
    if (script && (isTestScriptPath(file) || TEST_FRAMEWORK.test(code)))
      fail('script_tests');
    if (NODE_TEST_COMMAND.test(code) || SELF_TEST_FLAG.test(code))
      fail('script_test_command');
  }
  if (problems.length) throw Error(problems.join('\n'));
}

// The full file set is checked in both directions. No rewrite takes place in CI.
export function acceptance(root, files) {
  const paths = files.filter(f=>/^(?:cases\/acceptance|engine\/scenario|gateway\/(?:tests|examples))\//.test(f));
  return Object.fromEntries(paths.map(f=>{
    const p=path.join(root,f);
    if (!fs.lstatSync(p).isFile()) throw Error('regular_file_required '+f);
    const contents=fs.readFileSync(p,'latin1').replace(/\r\n/g,'\n');
    return [f,createHash('sha256').update(contents,'latin1').digest('hex')];
  }));
}
export function frozenAcceptance(root, files) {
  const expected = JSON.parse(fs.readFileSync(path.join(root,'config/acceptance.json'),'utf8'));
  const actual = acceptance(root, files);
  const paths = Object.keys(actual);
  if (!paths.includes('cases/acceptance/src/main.rs') || !paths.includes('engine/scenario/main.rs') ||
      !paths.some(p=>p.startsWith('gateway/tests/'))) throw Error('missing_scenarios');
  for (const file of new Set([...Object.keys(expected), ...paths])) {
    if (actual[file]!==expected[file]) throw Error('acceptance_changed '+file);
  }
  return paths.length;
}
