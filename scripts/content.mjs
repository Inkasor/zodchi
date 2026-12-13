import {readFileSync, realpathSync, statSync} from 'node:fs'
import {createHash} from 'node:crypto'
import {dirname, resolve, relative, isAbsolute, sep} from 'node:path'
import {pathToFileURL} from 'node:url'
import {asset} from './content-asset.mjs'

export function inspect(input) {
  const root = dirname(realpathSync(input))
  const c = JSON.parse(readFileSync(input,'utf8').replace(/^\uFEFF/,''))
  const stages = []
  let last = 0, previous = ''
  for (const [name, fields] of Object.entries({
    concept:['reference'], model:['source'], export:['glb'], look:['materials','lighting','scene'], render:['frame']
  })) {
    const stage = {name, gaps:[]}
    const hash = createHash('sha256').update(previous)
    for (const key of fields) {
      try {
        const path = c[key]
        if (!path || isAbsolute(path)) throw Error('нужен относительный путь')
        const file = realpathSync(resolve(root,path)), rel = relative(root,file)
        if (isAbsolute(rel) || rel === '..' || rel.startsWith('..'+sep)) throw Error('вне папки проекта')
        const info = statSync(file)
        if (!info.isFile() || !info.size) throw Error('пустой файл или каталог')
        if ((key === 'glb' || key === 'frame') && info.mtimeMs < last) stage.gaps.push('Нужна пересборка '+key)
        if (key !== 'reference') last = Math.max(last,info.mtimeMs)
        const data = readFileSync(file)
        if (key === 'glb') stage.geometry = asset(data)
        if (key === 'frame') {
          if (data.toString('hex',0,8)!=='89504e470d0a1a0a' || data.toString('ascii',12,16)!=='IHDR' || data.length<33) throw Error('требуется PNG')
          stage.size = [data.readUInt32BE(16), data.readUInt32BE(20)]
          if (stage.size.some(n=>!n)) throw Error('нулевой размер')
        }
        hash.update(JSON.stringify([key,path,info.size])).update(data)
      } catch (e) { stage.gaps.push(key+' — '+e.message) }
    }
    previous = hash.digest('hex')
    stages.push(stage)
  }
  const next = stages.find(v=>v.gaps.length)?.name
  return {stages, digest:next ? null : previous, next:next ?? 'human-review'}
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  if (!process.argv[2]) throw Error('node scripts/content.mjs FILE.json')
  const result = inspect(process.argv[2])
  console.log(JSON.stringify(result,null,2))
  if (!result.digest) process.exitCode = 1
}
