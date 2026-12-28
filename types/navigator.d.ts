export {};

declare global {
  interface Navigator {
    readonly userAgent: string;
    readonly hardwareConcurrency: number;
    readonly language: string;
    readonly languages: readonly string[];
    readonly platform: string;
  }

  var navigator: Navigator;
}
