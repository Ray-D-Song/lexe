// Node constructs the cluster namespace from the active process role.
import cluster from "cluster";
export { default, Worker, isMaster, isPrimary, isWorker } from "cluster";
export const worker = cluster.worker;
