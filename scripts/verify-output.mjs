import assert from 'node:assert/strict'
import {spawnSync} from 'node:child_process'
import fs from 'node:fs'
import path from 'node:path'

const dir=path.resolve(process.argv[2]||'target/release')
const cli=path.join(dir,'zodchi.exe')
const version=JSON.parse(fs.readFileSync('plugins/zodchi/plugin.json')).version
assert.match(String(version),/^\d+\.\d+\.\d+$/,'Invalid plugin version')
function verifyMetadata(root){
 const json=file=>JSON.parse(fs.readFileSync(path.join(root,file),'utf8'))
 const manifests=['plugins/zodchi/plugin.json','plugins/zodchi/.codex-plugin/plugin.json','plugins/zodchi/.claude-plugin/plugin.json']
 const installer=fs.readFileSync(path.join(root,'scripts/install.ps1'),'utf8')
 assert.equal(installer.match(/^\$version='([^']+)'\s*$/m)?.[1],version,'Installer version')
 const license=json(manifests[0]).license
 for(const file of manifests){
  const manifest=json(file)
  assert.equal(manifest.name,'zodchi',file+' name')
  assert.equal(manifest.version,version,file+' version')
  assert.equal(manifest.license,license,file+' license')
 }
 for(const file of ['.agents/plugins/marketplace.json','.claude-plugin/marketplace.json']){
  const marketplace=json(file)
  assert.equal(marketplace.name,'zodchi-local',file+' name')
  assert.deepEqual(marketplace.plugins?.map(plugin=>plugin.name),['zodchi'],file+' plugins')
  const [entry]=marketplace.plugins
  assert.equal(path.posix.normalize(entry.source?.path??entry.source),'plugins/zodchi',file+' source')
  if('version' in entry) assert.equal(entry.version,version,file+' plugin version')
  if('license' in entry) assert.equal(entry.license,license,file+' plugin license')
 }
 assert.ok(fs.readFileSync(path.join(root,'LICENSE'),'utf8').trim(),'Empty LICENSE')
 assert.deepEqual(fs.readFileSync(path.join(root,'plugins/zodchi/LICENSE')),fs.readFileSync(path.join(root,'LICENSE')),'Plugin LICENSE differs')
}
verifyMetadata('.')
if(path.basename(dir)==='bin'){
 const root=path.dirname(dir)
 verifyMetadata(root)
 assert.equal(JSON.parse(fs.readFileSync(path.join(root,'release.json'),'utf8')).version,version,'release.json version')
 assert.deepEqual(fs.readFileSync(path.join(root,'LICENSE')),fs.readFileSync('LICENSE'),'Packaged LICENSE differs')
}
const staging=path.resolve('.agent-tmp/packaging')
fs.mkdirSync(staging,{recursive:true})
const cwd=fs.mkdtempSync(path.join(staging,'verify-'))
function run(args,code=0){
 const result=spawnSync(cli,args,{cwd,encoding:'utf8',windowsHide:true,timeout:10000})
 assert.equal(result.status,code,result.error?.message||result.stderr||result.stdout)
 return result.stdout.trim().replaceAll('\r\n','\n')
}
assert.equal(run(['version']),'zodchi '+version)
assert.equal(JSON.parse(run(['capabilities','json'])).version,version)
assert.equal(JSON.parse(run(['capabilities','index'])).version,version)
assert.deepEqual(JSON.parse(run(['capabilities','verify'])).local,['node','scripts/gate.mjs','verify'])
const rows=[]
for(const a of [1n,2n,19n,4294967296n,9007199254740993n,18446744073709551615n]){
 for(const b of [1n,a-1n,a,a+1n]){
  if(b<1n||b>18446744073709551615n) continue
  rows.push(['mesh'+rows.length,a,b])
 }
}
function compare(input){
 fs.writeFileSync(path.join(cwd,'pairs'),input.map(r=>r.join(' ')).join('\n')+'\n')
 const expected=input.map(([key,a,b])=>key+(b<a?' ok':' fail')).sort().join('\n')
 const out=run(['asset-lod','pairs'],expected.includes(' fail')?1:0)
 assert.equal(out,expected)
 return out
}
assert.equal(compare(rows),compare([...rows].reverse()))
compare(rows.filter(([,a,b])=>a>b))
fs.writeFileSync(path.join(cwd,'pairs'),'tower 4 3\ntower 8 6\n')
assert.equal(run(['asset-lod','pairs'],2),'')
console.log('CLI version, LOD reference, order, invalid input OK')
