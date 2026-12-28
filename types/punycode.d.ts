/** @deprecated Use the URL module for IDNA processing. */
declare module "punycode" {
  export const version: string;
  export const ucs2: {
    decode(input: string): number[];
    encode(points: number[]): string;
  };
  export function encode(input: string): string;
  export function decode(input: string): string;
  export function toASCII(domain: string): string;
  export function toUnicode(domain: string): string;
}

declare module "node:punycode" {
  export * from "punycode";
}
