// End-to-end checks. Uses only a temporary directory and private child processes.
import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import { mkdtempSync, readFileSync, writeFileSync, rmSync, readdirSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const runtime = resolve(process.argv[2] || 'target/debug/lexe')
const directory = mkdtempSync(join(tmpdir(), 'lexe-memory-check-'))
const root = resolve(dirname(fileURLToPath(import.meta.url)), '../..')
function run(args, env = {}) {
  const result = spawnSync(runtime, args, { cwd: root, encoding: 'utf8', timeout: 30_000, env: { ...process.env, LEXE_OPTIONS: '', ...env } })
  assert.equal(result.status, 0, `${result.error || ''}\n${result.stdout}\n${result.stderr}`)
  return result
}
function read(name) { return JSON.parse(readFileSync(join(directory, name), 'utf8')) }
function propertyCount(snapshot, name) {
  const width = snapshot.snapshot.meta.edge_fields.length
  return snapshot.edges.reduce((n, type, index) => index % width === 0 && type === 2 && snapshot.strings[snapshot.edges[index + 1]] === name ? n + 1 : n, 0)
}
try {
  run(['compat/memory/leak-fixture.mjs', directory])
  const a = read('A-baseline.heapsnapshot'), b = read('B-held.heapsnapshot'), c = read('C-released.heapsnapshot')
  for (const snapshot of [a, b, c]) {
    assert.equal(snapshot.nodes.length, snapshot.snapshot.node_count * snapshot.snapshot.meta.node_fields.length)
    assert.equal(snapshot.edges.length, snapshot.snapshot.edge_count * snapshot.snapshot.meta.edge_fields.length)
  }
  assert.equal(a.lexe.runtimeId, b.lexe.runtimeId)
  assert.equal(b.lexe.runtimeId, c.lexe.runtimeId)
  assert.equal(propertyCount(a, 'memoryDiagnosticSentinel'), 0)
  assert.equal(propertyCount(b, 'memoryDiagnosticSentinel'), 1)
  assert.equal(propertyCount(c, 'memoryDiagnosticSentinel'), 0)
  assert.ok(JSON.stringify(read('allocations.heapprofile')).includes('allocateSentinel'))

  const worker = join(directory, 'worker.mjs')
  writeFileSync(worker, `
    import {Worker} from 'node:worker_threads';
    const w = new Worker("const {parentPort}=require('node:worker_threads');globalThis.workerSentinel={value:42};parentPort.postMessage('ready');setInterval(()=>{},1000)",{eval:true});
    await new Promise((resolve,reject)=>{w.once('message',resolve);w.once('error',reject)});
    try {
      const stream=await w.getHeapSnapshot(); let text='';
      stream.setEncoding('utf8'); for await(const chunk of stream) text+=chunk;
      if(!JSON.parse(text).strings.includes('workerSentinel'))throw Error('worker snapshot missing sentinel');
    } finally {await w.terminate()}
    try {await w.getHeapSnapshot();throw Error('dead worker accepted snapshot')} catch(error){if(error.message==='dead worker accepted snapshot')throw error}
  `)
  run([worker])

  const inspector = join(directory, 'inspector.mjs')
  writeFileSync(inspector, `
    import {Session} from 'node:inspector';
    const s=new Session();s.connect();
    await s.post('HeapProfiler.startSampling',{samplingInterval:1024});
    globalThis.kept=Array.from({length:100},()=>({value:42}));
    if(!(await s.post('HeapProfiler.stopSampling')).profile.head)throw Error('missing profile');
    let text='';s.on('HeapProfiler.addHeapSnapshotChunk',m=>text+=m.params.chunk);
    await s.post('HeapProfiler.takeHeapSnapshot');
    if(!JSON.parse(text).snapshot.node_count)throw Error('missing graph');
    s.disconnect();
  `)
  run([inspector])

  const exit = join(directory, 'exit.mjs')
  writeFileSync(exit, `globalThis.kept=Array.from({length:100},()=>({value:42}));`)
  run(['--heap-prof', `--heap-prof-dir=${directory}`, '--heap-prof-name=exit.heapprofile', exit])
  assert.ok(read('exit.heapprofile').head)

  if (process.argv.includes('--compiled')) {
    const executable = join(directory, process.platform === 'win32' ? 'memory-app.exe' : 'memory-app')
    run(['compile', exit, executable, '--executable'])
    const result = spawnSync(executable, ['--application-flag'], {cwd: directory, env:{...process.env,LEXE_OPTIONS:`--heap-prof --heap-prof-dir="${directory}" --heap-prof-name=compiled.heapprofile`}, encoding:'utf8',timeout:30_000})
    assert.equal(result.status,0,`${result.stdout}\n${result.stderr}`)
    assert.ok(read('compiled.heapprofile').head)
  }
  assert.ok(!readdirSync(directory).some(name=>name.endsWith('.tmp')))
  console.log('memory diagnostics: snapshot retention/release, sampling stacks, Worker, Inspector and exit profile OK')
} finally { rmSync(directory,{recursive:true,force:true}) }
