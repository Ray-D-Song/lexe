declare module "trace_events" {
  export interface Tracing {
    readonly categories: string;
    readonly enabled: boolean;
    enable(): void;
    disable(): void;
  }
  export function createTracing(options: { categories: string[] }): Tracing;
  export function getEnabledCategories(): string | undefined;
  const trace_events: {
    createTracing: typeof createTracing;
    getEnabledCategories: typeof getEnabledCategories;
  };
  export default trace_events;
}

declare module "node:trace_events" {
  export * from "trace_events";
  export { default } from "trace_events";
}
