// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
import { Buffer } from "node:buffer";

type ChunkSource = AsyncIterable<unknown> | Iterable<unknown>;

// Binary consumers follow Blob part conversion, including string coercion
// for object-mode values. Text consumers instead require decodable chunks.
export async function blob(stream: ChunkSource): Promise<Blob> {
  const parts: BlobPart[] = [];
  for await (const part of stream) parts.push(part as BlobPart);
  return new Blob(parts);
}

export async function arrayBuffer(stream: ChunkSource): Promise<ArrayBuffer> {
  return (await blob(stream)).arrayBuffer();
}

export async function bytes(stream: ChunkSource): Promise<Uint8Array> {
  return new Uint8Array(await arrayBuffer(stream));
}

export async function buffer(stream: ChunkSource): Promise<Buffer> {
  return Buffer.from(await arrayBuffer(stream));
}

export async function text(stream: ChunkSource): Promise<string> {
  const decoder = new TextDecoder();
  let out = "";
  for await (const chunk of stream) {
    out += typeof chunk === "string" ? chunk : decoder.decode(chunk as BufferSource, { stream: true });
  }
  return out + decoder.decode();
}

export async function json(stream: ChunkSource): Promise<unknown> {
  return JSON.parse(await text(stream));
}

export default {
  arrayBuffer,
  blob,
  buffer,
  bytes,
  json,
  text,
};
