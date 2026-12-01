import { capabilities, getMemoryStats, startHeapSampling, stopHeapSampling } from 'lexe:diagnostics';
import { writeHeapSnapshot } from 'node:v8';

const supported: boolean = capabilities().heapSampling;
const wrapperCounts: Record<string, number> = getMemoryStats().objectsByClass;
startHeapSampling({ samplingInterval: 1024, stackDepth: 32 });
const children = stopHeapSampling().head.children;
const path: string = writeHeapSnapshot();
void [supported, wrapperCounts, children, path];
