import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import {pathToFileURL} from 'node:url'

function findInstallation(){
 if(process.platform!=='win32')return
 try{
  const base=process.env.LOCALAPPDATA
  if(!base||!path.isAbsolute(base))return
  const home=path.join(base,'Zodchi')
  const read=file=>JSON.parse(fs.readFileSync(file,'utf8').replace(/^\uFEFF/,''))
  const parse=v=>typeof v==='string'&&/^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/.test(v)?v.split('.').map(BigInt):null
  const {version}=read(path.join(home,'current.json'))
  const installed=parse(version)
  const required=parse(read(new URL('../../../plugin.json',import.meta.url)).version)
  if(!installed||!required)return
  const i=installed.findIndex((n,i)=>n!==required[i])
  if(i>=0&&installed[i]<required[i])return
  const cli=path.join(home,version,'bin','zodchi.exe')
  if(!fs.statSync(cli).isFile())return
  const found={version,cli}
  const guideSince=[1n,0n,15n]
  const j=installed.findIndex((n,i)=>n!==guideSince[i])
  if(j>=0&&installed[j]<guideSince[j])return found
  try{
   const wrapper=path.join(home,'zodchi.ps1')
   if(fs.statSync(wrapper).isFile())return {...found,wrapper,guide:['powershell','-NoProfile','-File',wrapper,'project','guide']}
  }catch{}
  return found
 }catch{}
}

const local=path.join(os.homedir(),'.zodchi','brief','local.mjs')
if(fs.existsSync(local))await import(pathToFileURL(local).href)
else {
 const root=fs.realpathSync(process.argv[2]||'.')
 const markers=['.git','Cargo.toml','package.json','ProjectSettings','Assets','src','README.md'].filter(n=>fs.existsSync(path.join(root,n)))
 const installation=findInstallation()
 const command=installation?.guide?'project guide':'onboard'
 const offer=installation?.guide?'Посмотри задачу, проверки и историю проекта одной командой project guide.':'Запроси профиль проекта командой onboard.'
 console.log(JSON.stringify({root,mode:'read-only',status:'local adapter unavailable',actions:[],onboarding:{command,status:'not-run',mode:'read-only',offer},markers,projectCodeExecuted:false,installation}))
}
