import fs from 'node:fs'
import path from 'node:path'
import {validate,notes,metadata} from './marketing-plan.mjs'
import {render} from './marketing-render.mjs'

const esc=s=>s.replaceAll('&','&amp;').replaceAll('<','&lt;').replaceAll('>','&gt;').replaceAll('"','&quot;')
const num=n=>String(n).padStart(2,'0')
function slide(plan,s,i,count){
 const dark=i%4===0||i===plan.scenes.length-1
 const [bg,ink,teal,gold]=dark?['#092d35','#fffae8','#83e5c8','#ffba59']:['#fff6df','#14383b','#00675d','#af451f']
 const text=(x,y,sz,str,color=ink,bold=400,font='Arial')=>'<text x="'+x+'" y="'+y+'" font-family="'+font+'" font-weight="'+bold+'" font-size="'+sz+'" fill="'+color+'">'+esc(str)+'</text>'
 const fit=(value,max,width)=>Math.min(max,Math.floor(width/[...value].reduce((v,c)=>v+(/[WMЖШЩЮМЫ@]/.test(c)?1.02:/[ ,.ilI:]/.test(c)?.33:.68),0)))
 const lines=s.title.length>36?s.title.replace(/^(.{12,32}) /,'$1\n').split('\n'):[s.title]
 const title=lines.map((t,j)=>text(102,286+j*105,fit(t,98,1200),t,ink,700,'Georgia')).join('')
 const cards=s.lines.slice(0,count).map((v,j)=>{
   const y=526+j*131
   return '<path d="M100 '+(y-73)+'h1180" stroke="'+ink+'" opacity=".24"/>'+text(102,y,28,num(j+1),gold,700)+text(192,y,fit(v,51,1070),v,ink,600)
 }).join('')
 const arch=Array.from({length:8},(_,j)=>{const r=202-j*19;return '<path d="M'+(1590-r)+' 546V340a'+r+' '+r+' 0 0 1 '+(2*r)+' 0v206" stroke="'+(j===count?gold:teal)+'" stroke-width="'+(j===count?12:3)+'" fill="none"/>'}).join('')
 return '<svg xmlns="http://www.w3.org/2000/svg" width="1920" height="1080" viewBox="0 0 1920 1080"><rect width="1920" height="1080" fill="'+bg+'"/>'+text(104,104,27,plan.title,teal,700)+
 '<g stroke="'+teal+'" opacity=".38"><path d="M104 145H1280 M1340 546H1840 M1590 90V575 M1340 340H1840"/></g>'+arch+
 '<circle cx="1590" cy="340" r="38" fill="'+gold+'"/>'+title+cards+
 text(105,980,29,num(i+1)+'  /  '+num(plan.scenes.length),teal,700)+
 '<path d="M292 971h978" stroke="'+teal+'" opacity=".22" stroke-width="7"/><path d="M292 971h'+(978*(i+1)/plan.scenes.length)+'" stroke="'+gold+'" stroke-width="7"/></svg>'
}
async function main(){
 const [cmd,action,input,out,...extra]=process.argv.slice(2)
 if(cmd==='marketing' && ['status','preview'].includes(action)){
   if (!input || extra.length) throw Error('marketing status CAMPAIGN | marketing preview CAMPAIGN NEW_FOLDER')
   const {flow}=await import('./marketing-flow.mjs')
   console.log(JSON.stringify(await flow(action,input,out)))
   return
 }
 if(cmd!=='marketing'||!['build','render'].includes(action)||!input||!out||extra.length)throw Error('marketing build|render plan.json NEW_FOLDER | status campaign.json | preview campaign.json NEW_FOLDER')
 const plan=JSON.parse(fs.readFileSync(input,'utf8').replace(/^\uFEFF/,''))
 const duration=validate(plan)
 if(plan.title.length>70||plan.scenes.some(s=>s.title.length>60))throw Error('Сократите название до 70 символов и заголовки сцен до 60')
 const frames=plan.scenes.flatMap((s,i)=>{
  const n=s.seconds<9?1:s.lines.length
  return Array.from({length:n},(_,k)=>({svg:slide(plan,s,i,n===1?s.lines.length:k+1),seconds:Math.floor((k+1)*s.seconds/n)-Math.floor(k*s.seconds/n)}))
 })
 fs.mkdirSync(out)
 const write=(name,v)=>fs.writeFileSync(path.join(out,name),v,{flag:'wx'})
 write('notes.md',notes(plan))
 write('youtube.json',JSON.stringify(metadata(plan),null,2))
 let elapsed=0
 const views=frames.map(({seconds,svg})=>{
  const start=elapsed;elapsed+=seconds
  return '<div data-at="'+start+'" hidden>'+svg+'</div>'
 }).join('')
 write('index.html','<!doctype html><html lang="'+esc(plan.language)+'"><meta charset="utf-8"><meta name="viewport" content="width=device-width"><title>'+esc(plan.title)+'</title><style>body{background:#071d23;margin:0}svg{width:100vw;height:100vh;display:block}</style><body>'+views+'<script>const f=[...document.querySelectorAll("[data-at]")],end='+duration+';let t=0,old=performance.now(),play=true,i=-1;function show(){let j=f.findLastIndex(el=>+el.dataset.at<=t);if(j!==i){if(i>=0)f[i].hidden=true;f[j].hidden=false;i=j}}function tick(n){if(play)t=Math.min(end,t+(n-old)/1000);old=n;show();requestAnimationFrame(tick)}onkeydown=e=>{if(e.code==="Space"){if(t>=end){t=0;play=true}else play=!play}if(e.key==="Home")t=0;if(e.key==="ArrowLeft"||e.key==="ArrowRight")t=+f[Math.max(0,Math.min(f.length-1,i+(e.key==="ArrowLeft"?-1:1)))].dataset.at;show()};show();requestAnimationFrame(tick)</script></body></html>')
 if(action==='render')await render(out,frames)
 console.log(JSON.stringify({duration,slides:plan.scenes.length,frames:frames.length,out}))
}
main().catch(e=>{console.error(e.message);process.exitCode=1})
