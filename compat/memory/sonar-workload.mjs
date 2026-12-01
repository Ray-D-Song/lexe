// Run a private Sonar reproduction with disposable data; never targets a live URL.
// usage: node sonar-workload.mjs LEXE SONAR_BUNDLE OUTPUT_DIRECTORY
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { mkdirSync, writeFileSync } from 'node:fs'
import { join, resolve } from 'node:path'
import { pathToFileURL } from 'node:url'
import { createServer } from 'node:net'
import { createInterface } from 'node:readline'
import { once } from 'node:events'
import { DatabaseSync } from 'node:sqlite'

const [runtimeArg, bundleArg, outputArg] = process.argv.slice(2)
const httpOnly = process.argv.includes('--http-only')
if (!runtimeArg || !bundleArg || !outputArg) throw Error('usage: sonar-workload.mjs LEXE SONAR_BUNDLE OUTPUT_DIRECTORY')
const runtime=resolve(runtimeArg), bundle=resolve(bundleArg), output=resolve(outputArg)
mkdirSync(output,{recursive:true})
// Probe an unused ephemeral port for this private reproduction.
const probe=createServer();probe.listen(0,'127.0.0.1');await once(probe,'listening')
const port=probe.address().port;await new Promise(resolve=>probe.close(resolve))
const data=join(output,`data-${Date.now()}`), wrapper=join(output,`wrapper-${Date.now()}.mjs`)
writeFileSync(wrapper,`
import * as d from 'lexe:diagnostics';
import {join} from 'node:path';
await import(${JSON.stringify(pathToFileURL(bundle).href)});
process.on('signal',name=>process.emit(name));
process.stdin.setEncoding('utf8');
let pending='';
process.stdin.on('data',chunk=>{
 pending+=chunk;
 for(;;){const i=pending.indexOf('\\n');if(i<0)break;const name=pending.slice(0,i);pending=pending.slice(i+1);
 if(!/^[ABC]$/.test(name))continue;
 d.collectGarbage();
 const filename=d.writeHeapSnapshot(join(${JSON.stringify(output)},name+'.heapsnapshot'));
 console.log('LEXE_DIAG '+JSON.stringify({name,filename,stats:d.getMemoryStats()}));
 }
});
console.log('LEXE_DIAG '+JSON.stringify({name:'ready'}));
`)
const child=spawn(runtime,[wrapper],{cwd:output,env:{...process.env,SONAR_HOST:'127.0.0.1',SONAR_PORT:String(port),SONAR_DATA:data,SONAR_REDIS_DB:'',LEXE_OPTIONS:`--heap-prof --heap-prof-dir="${output}" --heap-prof-name=sonar.heapprofile`},stdio:['pipe','pipe','inherit']})
const messages=[],waiters=[]
const lines=createInterface({input:child.stdout})
lines.on('line',line=>{
 if(!line.startsWith('LEXE_DIAG ')){console.log(line);return}
 const message=JSON.parse(line.slice(10));messages.push(message)
 for(const waiter of [...waiters])if(waiter.name===message.name)waiter.resolve(message)
})
function wait(name){
 const found=messages.find(m=>m.name===name);if(found)return Promise.resolve(found)
 return new Promise((resolve,reject)=>{
  const timer=setTimeout(()=>reject(Error(`timed out waiting for ${name}`)),30000)
  const waiter={name,resolve:message=>{clearTimeout(timer);waiters.splice(waiters.indexOf(waiter),1);resolve(message)}}
  waiters.push(waiter)
  child.once('exit',code=>{clearTimeout(timer);reject(Error(`Sonar exited before ${name}: ${code}`))})
 })
}
async function snapshot(name){child.stdin.write(name+'\n');const message=await wait(name);console.log(JSON.stringify(message))}
const base=`http://127.0.0.1:${port}`
async function request(path,options){const response=await fetch(base+path,options);if(!response.ok)throw Error(`${path}: ${response.status} ${await response.text()}`);return response}
async function round(index){
 const tabId=`memory-probe-${index}`
 const hello={tabId,user:{id:'memory-probe',username:'memory-probe'},startedAt:Date.now(),compression:'none'}
 await request(`/sonar/ingest?tabId=${tabId}`,{method:'POST',body:JSON.stringify(hello)})
 const frame=JSON.stringify(Array.from({length:250},(_,n)=>({tabId,kind:n%2?'console':'http',ts:Date.now(),payload:{level:'info',method:'GET',text:'probe-'+n,body:'x'.repeat(index%5===1?8192:256)}})))
 for(let n=0;n<5;n++)await request(`/sonar/ingest?tabId=${tabId}`,{method:'POST',body:frame})
 if (!httpOnly) {
 const ws=new WebSocket(`ws://127.0.0.1:${port}/sonar/ingest?tabId=${tabId}`)
 await new Promise((resolve,reject)=>{ws.addEventListener('open',resolve,{once:true});ws.addEventListener('error',event=>reject(Error(`WebSocket handshake failed: ${event.error?.message || event.message || 'non-101 response or transport error'}; use --http-only to investigate HTTP independently`)),{once:true})})
 ws.send(JSON.stringify(hello));ws.send(new TextEncoder().encode(frame))
 await new Promise(resolve=>setTimeout(resolve,100));
 const closed=new Promise(resolve=>ws.addEventListener('close',resolve,{once:true}));
 ws.close(1000,'memory-probe');
 const closeEvent=await closed;assert.equal(closeEvent.code,1000);assert.equal(closeEvent.wasClean,true)
 }
 await (await request('/sessions')).arrayBuffer()
 // Force the legacy backfill path in this disposable database only.
 const db=new DatabaseSync(join(data,'sonar.sqlite'))
 try{db.prepare('UPDATE sessions SET events_indexed=0 WHERE tab_id=?').run(tabId)}finally{db.close()}
 const events=await (await request(`/sessions/${tabId}/events?kind=console`)).json();assert.equal(events.total,(httpOnly?5:6)*125,'all HTTP and WebSocket frames must be indexed')
 await (await request(`/sessions/${tabId}`)).arrayBuffer()
}
try{
 await wait('ready');await (await request('/health')).arrayBuffer();await round(0)
 await new Promise(resolve=>setTimeout(resolve,500));await snapshot('A')
 for(let i=1;i<=5;i++)await round(i)
 await new Promise(resolve=>setTimeout(resolve,500));await snapshot('B')
 for(let i=6;i<=10;i++)await round(i)
 await new Promise(resolve=>setTimeout(resolve,500));await snapshot('C')
 console.log(`Reproduction artifacts: ${output}`)
}finally{
 child.stdin.end();child.kill('SIGTERM')
 const exited=once(child,'exit')
 const timer=setTimeout(()=>child.kill('SIGKILL'),5000)
 await exited;clearTimeout(timer);lines.close()
}
