declare module "http2" {
  import { EventEmitter } from "events";
  import { FileHandle } from "fs/promises";
  import { AddressInfo, ListenOptions, Socket } from "net";
  import { Duplex, Readable } from "stream";
  import { ConnectionOptions, TlsOptions } from "tls";
  import { URL } from "url";

  export const constants: Readonly<
    Record<`HTTP2_${"HEADER" | "METHOD"}_${string}`, string> &
    Record<`${"NGHTTP2" | "DEFAULT" | "MAX" | "MIN" | "PADDING" | "HTTP_STATUS"}_${string}`, number>
  >;
  export const sensitiveHeaders: unique symbol;
  export interface Settings {
    headerTableSize?: number;
    enablePush?: boolean;
    initialWindowSize?: number;
    maxFrameSize?: number;
    maxConcurrentStreams?: number;
    maxHeaderSize?: number;
    maxHeaderListSize?: number;
    enableConnectProtocol?: boolean;
    customSettings?: Record<number, number>;
  }
  export function getDefaultSettings(): Required<Omit<Settings, "customSettings">>;
  export function getPackedSettings(settings?: Settings): Buffer;
  export function getUnpackedSettings(data: Uint8Array, options?: { validate?: boolean }): Settings;

  export interface IncomingHttpHeaders {
    [name: string]: string | number | string[] | undefined;
    [sensitiveHeaders]?: string[];
    ":authority"?: string;
    ":method"?: string;
    ":path"?: string;
    ":scheme"?: string;
    ":status"?: number;
  }
  export interface OutgoingHttpHeaders {
    [name: string]: string | number | readonly string[] | undefined;
    [sensitiveHeaders]?: readonly string[];
  }
  export interface SessionOptions {
    settings?: Settings;
    remoteCustomSettings?: number[];
    maxSessionMemory?: number;
    maxSettings?: number;
    maxOutstandingPings?: number;
    maxOutstandingSettings?: number;
    maxHeaderListPairs?: number;
    maxSendHeaderBlockLength?: number;
    maxSessionInvalidFrames?: number;
    paddingStrategy?: number;
    peerMaxConcurrentStreams?: number;
    strictFieldWhitespaceValidation?: boolean;
  }
  export interface ClientSessionOptions extends SessionOptions, ConnectionOptions {
    createConnection?(authority: URL, options: ClientSessionOptions): Duplex;
  }
  export interface ClientSessionRequestOptions {
    endStream?: boolean;
    waitForTrailers?: boolean;
    signal?: AbortSignal;
  }
  export interface SessionState {
    effectiveLocalWindowSize: number;
    effectiveRecvDataLength: number;
    nextStreamID: number;
    localWindowSize: number;
    lastProcStreamID: number;
    remoteWindowSize: number;
    outboundQueueSize: number;
    deflateDynamicTableSize: number;
    inflateDynamicTableSize: number;
  }
  type PingCallback = (err: Error | null, duration: number, payload: Buffer) => void;
  type SettingsCallback = (err: Error | null, settings: Settings, duration: number) => void;
  interface SessionEvents<S> {
    connect: [session: ClientHttp2Session, socket: Socket];
    stream: [stream: S, headers: IncomingHttpHeaders, flags: number, rawHeaders: string[]];
    close: [];
    timeout: [];
    error: [err: Error];
    goaway: [code: number, lastStreamID: number, opaqueData?: Buffer];
    ping: [payload: Buffer];
    localSettings: [settings: Settings];
    remoteSettings: [settings: Settings];
    altsvc: [alt: string, origin: string, streamID: number];
    origin: [origins: string[]];
  }

  export interface Http2Session<S = Http2Stream> extends EventEmitter<SessionEvents<S>> {
    readonly alpnProtocol: string | false | undefined;
    readonly bufferSize: number;
    readonly closed: boolean;
    readonly connecting: boolean;
    readonly destroyed: boolean;
    readonly encrypted: boolean;
    readonly pendingSettingsAck: boolean;
    readonly localSettings: Settings;
    readonly remoteSettings: Settings;
    readonly socket: Socket | undefined;
    readonly state: Partial<SessionState>;
    settings(settings: Settings, callback?: SettingsCallback): void;
    ping(callback: PingCallback): boolean;
    ping(payload: ArrayBufferView, callback: PingCallback): boolean;
    setLocalWindowSize(size: number): void;
    goaway(code?: number, lastStreamID?: number, opaqueData?: ArrayBufferView): void;
    setTimeout(ms: number, callback?: () => void): this;
    ref(): this;
    unref(): this;
    close(callback?: () => void): void;
    destroy(error?: Error | number, code?: number): this;
  }
  export interface ClientHttp2Session extends Http2Session<ClientHttp2Stream> {
    readonly originSet?: string[];
    request(headers?: OutgoingHttpHeaders, options?: ClientSessionRequestOptions): ClientHttp2Stream;
    setNextStreamID(id: number): void;
  }
  export interface ServerHttp2Session extends Http2Session<ServerHttp2Stream> {
    readonly server?: Http2Server;
    altsvc(alt: string, originOrStream: string | URL | number): void;
    origin(...origins: (string | URL)[]): void;
  }

  type HeadersListener = (headers: IncomingHttpHeaders, flags: number, rawHeaders: string[]) => void;
  export interface Http2Stream extends Duplex {
    readonly id: number | undefined;
    readonly session: Http2Session;
    readonly aborted: boolean;
    readonly closed: boolean;
    readonly pending: boolean;
    readonly headersSent: boolean;
    readonly rstCode: number;
    readonly bufferSize: number;
    readonly sentHeaders?: OutgoingHttpHeaders;
    close(code?: number, callback?: () => void): void;
    setTimeout(ms: number, callback?: () => void): this;
    sendTrailers(headers: OutgoingHttpHeaders): void;
    on(event: "response" | "headers" | "trailers", listener: HeadersListener): this;
    on(event: string | symbol, listener: (...args: any[]) => void): this;
    once(event: "response" | "headers" | "trailers", listener: HeadersListener): this;
    once(event: string | symbol, listener: (...args: any[]) => void): this;
  }
  export interface ClientHttp2Stream extends Http2Stream {
    readonly session: ClientHttp2Session;
  }
  type PushCallback = (error: Error | null, stream: ServerHttp2Stream, headers: OutgoingHttpHeaders) => void;
  export interface ServerHttp2Stream extends Http2Stream {
    readonly session: ServerHttp2Session;
    readonly pushAllowed: boolean;
    respond(headers?: OutgoingHttpHeaders, options?: { endStream?: boolean; waitForTrailers?: boolean }): void;
    respondWithFD(fd: number | FileHandle, headers?: OutgoingHttpHeaders, options?: FileOptions): void;
    respondWithFile(path: string | URL | Buffer, headers?: OutgoingHttpHeaders, options?: FileOptions & { onError?(err: Error): void }): void;
    pushStream(headers: OutgoingHttpHeaders, callback: PushCallback): void;
    pushStream(headers: OutgoingHttpHeaders, options: { endStream?: boolean }, callback: PushCallback): void;
  }
  interface FileOptions {
    offset?: number;
    length?: number;
    waitForTrailers?: boolean;
    statCheck?(stat: import("fs").Stats, headers: OutgoingHttpHeaders, options: FileOptions): boolean | void;
  }

  export class Http2ServerRequest extends Readable {
    readonly stream: ServerHttp2Stream;
    readonly socket: Socket;
    readonly connection: Socket;
    readonly headers: IncomingHttpHeaders;
    readonly trailers: IncomingHttpHeaders;
    readonly rawHeaders: string[];
    readonly rawTrailers: string[];
    readonly httpVersion: string;
    readonly complete: boolean;
    readonly aborted: boolean;
    method: string;
    url: string;
    authority: string;
    scheme: string;
    setTimeout(ms: number, callback?: () => void): this;
  }
  export class Http2ServerResponse extends EventEmitter {
    readonly stream: ServerHttp2Stream;
    readonly req: Http2ServerRequest;
    readonly socket: Socket;
    readonly headersSent: boolean;
    readonly finished: boolean;
    readonly writableEnded: boolean;
    statusCode: number;
    statusMessage: string;
    sendDate: boolean;
    setHeader(name: string, value: string | number | readonly string[]): this;
    appendHeader(name: string, value: string | number | readonly string[]): this;
    destroy(error?: Error): this;
    getHeader(name: string): OutgoingHttpHeaders[string];
    getHeaders(): OutgoingHttpHeaders;
    getHeaderNames(): string[];
    hasHeader(name: string): boolean;
    removeHeader(name: string): void;
    addTrailers(headers: OutgoingHttpHeaders): void;
    flushHeaders(): void;
    writeHead(code: number, headers?: OutgoingHttpHeaders): this;
    writeHead(code: number, message: string, headers?: OutgoingHttpHeaders): this;
    write(data: string | Uint8Array, encoding?: string, callback?: (err?: Error | null) => void): boolean;
    write(data: string | Uint8Array, callback: (err?: Error | null) => void): boolean;
    end(data?: string | Uint8Array, encoding?: string, callback?: () => void): this;
    end(data: string | Uint8Array, callback: () => void): this;
    end(callback: () => void): this;
    setTimeout(ms: number, callback?: () => void): this;
    createPushResponse(headers: OutgoingHttpHeaders, callback: (error: Error | null, response: Http2ServerResponse) => void): void;
  }
  type RequestHandler = (req: Http2ServerRequest, res: Http2ServerResponse) => void;
  interface ServerEvents {
    listening: [];
    close: [];
    error: [error: Error];
    session: [session: ServerHttp2Session];
    sessionError: [error: Error, session: ServerHttp2Session];
    stream: SessionEvents<ServerHttp2Stream>["stream"];
    request: Parameters<RequestHandler>;
    connection: [socket: Duplex];
    timeout: [session: ServerHttp2Session];
  }
  export interface Http2Server extends EventEmitter<ServerEvents> {
    readonly listening: boolean;
    timeout: number;
    listen(port?: number, hostname?: string, callback?: () => void): this;
    listen(port: number, callback: () => void): this;
    listen(options: ListenOptions, callback?: () => void): this;
    address(): AddressInfo | string | null;
    close(callback?: (err?: Error) => void): this;
    setTimeout(ms: number, callback?: () => void): this;
    updateSettings(settings: Settings): void;
    ref(): this;
    unref(): this;
  }
  export function createServer(handler?: RequestHandler): Http2Server;
  export function createServer(options: SessionOptions, handler?: RequestHandler): Http2Server;
  export function createSecureServer(options: SessionOptions & TlsOptions, handler?: RequestHandler): Http2Server;
  export function performServerHandshake(socket: Duplex, options?: SessionOptions): ServerHttp2Session;
  type ConnectListener = (session: ClientHttp2Session, socket: Socket) => void;
  export function connect(authority: string | URL, listener?: ConnectListener): ClientHttp2Session;
  export function connect(authority: string | URL, options: ClientSessionOptions, listener?: ConnectListener): ClientHttp2Session;
}

declare module "node:http2" {
  export * from "http2";
  import * as http2 from "http2";
  export default http2;
}
