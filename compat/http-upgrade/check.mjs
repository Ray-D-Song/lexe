// Independent wire-level regression checks for application-owned HTTP upgrades.
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { mkdtempSync, writeFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { connect } from 'node:net'
import { createInterface } from 'node:readline'
import { once } from 'node:events'

const runtime = process.argv[2] === 'node' ? process.execPath : resolve(process.argv[2] || 'target/debug/lexe')
const directory = mkdtempSync(join(tmpdir(), 'lexe-upgrade-'))
const fixture = join(directory, 'server.mjs')
writeFileSync(fixture, `
import http from 'node:http';
import net from 'node:net';
import {createHash} from 'node:crypto';
const server=http.createServer((req,res)=>{res.setHeader('Content-Length','4');res.end('body')});
server.on('upgrade',(req,socket,head)=>{
  if(!(socket instanceof net.Socket) || typeof socket.cork !== 'function' || typeof socket.uncork !== 'function') throw Error('upgrade socket is not a net.Socket Duplex');
  if(req.url==='/reject') { socket.end('HTTP/1.1 403 Forbidden\\r\\nConnection: close\\r\\nContent-Length: 6\\r\\n\\r\\ndenied');return; }
  setTimeout(()=>{
    const accept=createHash('sha1').update(req.headers['sec-websocket-key']+'258EAFA5-E914-47DA-95CA-C5AB0DC85B11').digest('base64');
    socket.cork();
    socket.write('HTTP/1.1 101 Switching Protocols\\r\\nUpgrade: websocket\\r\\nConnection: Upgrade\\r\\nSec-WebSocket-Accept: '+accept+'\\r\\nX-Application-Handshake: yes\\r\\n\\r\\n');
    socket.uncork();
    socket.on('data',bytes=>socket.write(bytes));
    if(head.length)socket.write(head);
  },20);
});
server.on('connect',(req,socket,head)=>{
  socket.write('HTTP/1.1 200 Connection Established\\r\\nX-Application-Handshake: connect\\r\\n\\r\\n');
  socket.on('data',bytes=>socket.write(bytes));
  if(head.length)socket.write(head);
});
server.listen(0,'127.0.0.1',()=>console.log('PORT '+server.address().port));
`)
const child = spawn(runtime,[fixture],{env:{...process.env,LEXE_OPTIONS:''},stdio:['ignore','pipe','inherit']})
const lines=createInterface({input:child.stdout})
let socket
try {
  const port=await new Promise((resolve,reject)=>{
    const timer=setTimeout(()=>reject(Error('fixture startup timeout')),10000)
    lines.on('line',line=>{if(line.startsWith('PORT ')){clearTimeout(timer);resolve(Number(line.slice(5)))}})
    child.once('error',reject);child.once('exit',code=>{clearTimeout(timer);reject(Error('fixture exited: '+code))})
  })
  async function exchange(request,headerCount,echo,early='') {
    socket=connect(port,'127.0.0.1');socket.setTimeout(5000,()=>socket.destroy(Error('upgrade timeout')))
    let text=''
    let update=()=>{}
    socket.on('data',data=>{text+=data.toString('latin1');update()})
    await once(socket,'connect')
    function wait(predicate) {
      return new Promise((resolve,reject)=>{
        const check=()=>{if(predicate())resolve()}
        update=check;socket.once('error',reject);socket.once('end',()=>{if(!predicate())reject(Error('unexpected EOF: '+JSON.stringify(text)))})
        check()
      })
    }
    socket.write(request+early)
    await wait(()=>text.split('\r\n\r\n').length-1>=headerCount)
    if(echo){socket.write('echo-token');await wait(()=>text.endsWith('echo-token'))}
    socket.destroy();socket=undefined
    return text
  }
  const upgrade=path=>`GET ${path} HTTP/1.1\r\nHost: 127.0.0.1:${port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n`
  const accepted=await exchange(upgrade('/accept'),1,true)
  assert.equal((accepted.match(/HTTP\/1\.1/g)||[]).length,1,accepted)
  assert.ok(accepted.includes('Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo='),accepted)
  assert.ok(accepted.includes('X-Application-Handshake: yes'),accepted)
  const rejected=await exchange(upgrade('/reject'),1,false)
  assert.ok(rejected.startsWith('HTTP/1.1 403 Forbidden'),rejected)
  assert.ok(!rejected.includes('101 Switching Protocols'),rejected)
  const tunnel=await exchange(`CONNECT destination:443 HTTP/1.1\r\nHost: destination:443\r\n\r\n`,1,true)
  assert.equal((tunnel.match(/HTTP\/1\.1/g)||[]).length,1,tunnel)
  assert.ok(tunnel.includes('X-Application-Handshake: connect'),tunnel)
  const pipeline=await exchange(`GET /ordinary HTTP/1.1\r\nHost: 127.0.0.1:${port}\r\n\r\n`+upgrade('/accept'),2,true)
  assert.ok(pipeline.startsWith('HTTP/1.1 200'),pipeline)
  assert.ok(pipeline.includes('bodyHTTP/1.1 101'),pipeline)
  assert.equal((pipeline.match(/HTTP\/1\.1/g)||[]).length,2,pipeline)
  console.log('HTTP upgrade: one application handshake, async upgrade, rejection, CONNECT, echo and pipelined response OK')
} finally {
  socket?.destroy();lines.close()
  if(child.exitCode===null){const exited=once(child,'exit');child.kill('SIGKILL');await exited}
  rmSync(directory,{recursive:true,force:true})
}
