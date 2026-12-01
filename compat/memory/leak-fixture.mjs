// Controlled positive/negative example; all output goes to the supplied directory.
import { writeHeapSnapshot, startHeapSampling, stopHeapSampling, collectGarbage } from 'lexe:diagnostics'
import { writeFileSync, mkdirSync } from 'node:fs'
import { join } from 'node:path'

const directory = process.argv[2]
if (!directory) throw new Error('usage: lexe leak-fixture.mjs OUTPUT_DIRECTORY')
mkdirSync(directory, { recursive: true })
const snapshot = name => writeHeapSnapshot(join(directory, `${name}.heapsnapshot`))
function allocateSentinel() {
  globalThis.memoryDiagnosticSentinel = Array.from({ length: 2000 }, (_, index) => ({ index, label: `sentinel-${index}` }))
}
collectGarbage()
snapshot('A-baseline')
startHeapSampling({ samplingInterval: 1024 })
allocateSentinel()
collectGarbage()
snapshot('B-held')
writeFileSync(join(directory, 'allocations.heapprofile'), JSON.stringify(stopHeapSampling()))
delete globalThis.memoryDiagnosticSentinel
collectGarbage()
snapshot('C-released')
console.log(`Snapshots and sampling profile written to ${directory}`)
