import { spawnSync } from 'node:child_process'
import { mkdirSync, writeFileSync } from 'node:fs'
import { dirname, basename, join, resolve } from 'node:path'
import { encode } from './content-encode.mjs'

const [mode,path,widthText,rate,length,script,samples='3',...extra] = process.argv.slice(2)
const width=Number(widthText), height=width*9/16, fps=Number(rate), count=Number(length)
if (!['render','assemble'].includes(mode) || !path || ![width,height,fps,count,Number(samples)].every(x=>Number.isSafeInteger(x)&&x>0)
    || width%2 || height%2 || extra.length || (mode==='render')!==Boolean(script)) {
  throw Error('content-motion.mjs render DIR WIDTH FPS COUNT TRUSTED_SCRIPT.py [SAMPLES] | assemble DIR WIDTH FPS COUNT')
}
const root=resolve(path)
if (script) {
  const entry=resolve(script)
  if(dirname(root)!==dirname(entry)||!entry.endsWith('.py'))throw Error('Нужна новая папка рядом с доверенным скриптом Blender')
  mkdirSync(root)
  const r=spawnSync(process.env.ZODCHI_BLENDER||'blender',['-b','--factory-startup','-t','6','--python-exit-code','1','-P',entry,'--',String(width),samples,basename(root)],{cwd:dirname(entry),stdio:'inherit',windowsHide:true})
  if(r.error)throw r.error
  if(r.status!==0)throw Error('Ошибка Blender '+r.status)
}
const outputs={}
const target=join(root,'video')
mkdirSync(target)
for(const [camera,w,h] of [['wide',width,height],['tall',height,width]]){
  const output=join(target,camera+'.mp4')
  outputs[camera]=await encode({ffmpeg:process.env.ZODCHI_FFMPEG||'ffmpeg',ffprobe:process.env.ZODCHI_FFPROBE||'ffprobe',
    dir:join(root,camera),fps,count,width:w,height:h,output})
}
writeFileSync(join(target,'report.json'),JSON.stringify(outputs,null,2),{flag:'wx'})
console.log(outputs)
