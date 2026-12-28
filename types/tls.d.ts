/**
 * The `tls` module provides an implementation of the Transport Layer Security
 * (TLS) and Secure Socket Layer (SSL) protocols.
 */
declare module "tls" {
  import { Buffer } from "buffer";
  import { EventEmitter } from "events";
  import { Socket, type SocketReadyState } from "net";

  interface TlsOptions {
    secureOptions?: number | undefined;
    secureProtocol?: string | undefined;
    ca?: string | Buffer | Array<string | Buffer> | undefined;
    cert?: string | Buffer | Array<string | Buffer> | undefined;
    key?: string | Buffer | undefined;
    passphrase?: string | undefined;
    minVersion?: "TLSv1.2" | "TLSv1.3" | undefined;
    maxVersion?: "TLSv1.2" | "TLSv1.3" | undefined;
    ALPNProtocols?: string[] | Buffer | undefined;
    servername?: string | undefined;
    host?: string | undefined;
    port?: number | undefined;
    rejectUnauthorized?: boolean | undefined;
    requestCert?: boolean | undefined;
    checkServerIdentity?: ((hostname: string, cert: object) => Error | undefined) | undefined;
    secureContext?: SecureContext | undefined;
    SNICallback?(
      servername: string,
      callback: (err: Error | null, context?: SecureContext) => void
    ): void;
    ALPNCallback?(hello: { servername: string; protocols: string[] }): string | undefined;
    ticketKeys?: Buffer;
    enableTrace?: boolean;
    session?: Buffer | string;
    timeout?: number | undefined;
    socket?: Socket | undefined;
  }

  interface ConnectionOptions extends TlsOptions {
    port?: number | undefined;
    host?: string | undefined;
    socket?: Socket | undefined;
  }

  interface SecureContext {
    context: {
      setOptions(options: number): void;
      addCACert(cert: string | Buffer): void;
    };
  }

  interface SecureContextConstructor {
    (
      secureProtocol?: string,
      secureOptions?: number,
      minVersion?: TlsOptions["minVersion"],
      maxVersion?: TlsOptions["maxVersion"]
    ): SecureContext;
    new (
      secureProtocol?: string,
      secureOptions?: number,
      minVersion?: TlsOptions["minVersion"],
      maxVersion?: TlsOptions["maxVersion"]
    ): SecureContext;
    new (options: TlsOptions): SecureContext;
    readonly prototype: SecureContext;
  }

  const SecureContext: SecureContextConstructor;

  interface TLSSocketOptions extends TlsOptions {
    isServer?: boolean;
    server?: Server;
  }

  class TLSSocket extends Socket {
    constructor(socket?: Socket, options?: TLSSocketOptions);
    setKeyCert(context: SecureContext | TlsOptions): void;
    readonly encrypted: true;
    readonly secureConnecting: boolean;
    readonly authorized: boolean;
    readonly authorizationError: Error | undefined;
    readonly alpnProtocol: string | false;
    readonly servername: string | undefined;
    readonly connecting: boolean;
    readonly pending: boolean;
    readonly readyState: SocketReadyState;
    readonly localAddress?: string;
    readonly localPort?: number;
    readonly remoteAddress?: string;
    readonly remotePort?: number;

    destroy(error?: Error): this;
    read(size?: number): Buffer | null;
    getPeerCertificate(detailed?: boolean): object;
    getPeerX509Certificate(): import("crypto").X509Certificate | undefined;
    getX509Certificate(): import("crypto").X509Certificate | undefined;
    enableTrace(): void;
    disableRenegotiation(): void;
    getSession(): Buffer | undefined;
    setSession(session: string | QuickJS.ArrayBufferView): void;
    getCertificate(): object | null;
    getCipher(): { name: string; standardName: string; version: string } | null;
    getProtocol(): string | null;
    exportKeyingMaterial(length: number, label: string, context?: Buffer): Buffer;
    getFinished(): Buffer | undefined;
    getPeerFinished(): Buffer | undefined;
    getSharedSigalgs(): string[];
    setMaxSendFragment(size: number): boolean;
    setServername(servername: string): this;
    isSessionReused(): boolean;

    on(event: "connect", listener: () => void): this;
    on(event: "secure", listener: () => void): this;
    on(event: "secureConnect", listener: () => void): this;
    on(event: "error", listener: (err: Error) => void): this;
    on(event: "close", listener: (hadError: boolean) => void): this;
    on(event: "data", listener: (data: Buffer) => void): this;
    on(event: "end", listener: () => void): this;
    on(event: "readable", listener: () => void): this;
    on(event: "finish", listener: () => void): this;
    on(event: string | symbol, listener: (...args: unknown[]) => void): this;
  }

  class Server extends EventEmitter {
    listen(
      port?: number,
      hostname?: string,
      callback?: () => void,
    ): this;
    listen(options: { port?: number; host?: string }, callback?: () => void): this;
    close(callback?: () => void): this;
    address(): { port: number; family: string; address: string } | string | null;
    getConnections(callback: (err: Error | null, count: number) => void): void;
    getTicketKeys(): Buffer;
    setTicketKeys(keys: Buffer): void;
    setSecureContext(context: SecureContext | TlsOptions): void;
    addContext(hostname: string, context: SecureContext | TlsOptions): void;

    on(event: "secureConnection", listener: (socket: TLSSocket) => void): this;
    on(event: "tlsClientError", listener: (err: Error, tlsSocket: TLSSocket) => void): this;
    on(event: "connection", listener: (socket: TLSSocket) => void): this;
    on(event: "close", listener: () => void): this;
    on(event: string | symbol, listener: (...args: unknown[]) => void): this;
  }

  function connect(
    options: ConnectionOptions,
    callback?: () => void,
  ): TLSSocket;
  function connect(
    port: number,
    host?: string,
    options?: ConnectionOptions,
    callback?: () => void,
  ): TLSSocket;
  function connect(
    port: number,
    options?: ConnectionOptions,
    callback?: () => void,
  ): TLSSocket;
  function connect(
    port: number,
    callback?: () => void,
  ): TLSSocket;

  function createServer(
    options?: TlsOptions,
    secureConnectionListener?: (socket: TLSSocket) => void,
  ): Server;

  function createSecureContext(options?: TlsOptions): SecureContext;

  function checkServerIdentity(
    hostname: string,
    cert: object,
  ): Error | undefined;

  function getCiphers(): string[];
  type CAType = "default" | "system" | "bundled" | "extra";
  function getCACertificates(type?: CAType): readonly string[];
  const rootCertificates: readonly string[];

  function convertALPNProtocols(
    protocols: string[] | Buffer,
    out: { ALPNProtocols?: Buffer },
  ): void;

  const CLIENT_RENEG_LIMIT: number;
  const CLIENT_RENEG_WINDOW: number;
  const DEFAULT_CIPHERS: string;
  const DEFAULT_ECDH_CURVE: string;
  const DEFAULT_MIN_VERSION: string;
  const DEFAULT_MAX_VERSION: string;

  export {
    TLSSocket,
    TLSSocketOptions,
    TlsOptions,
    ConnectionOptions,
    Server,
    SecureContext,
    connect,
    createServer,
    createSecureContext,
    checkServerIdentity,
    getCiphers,
    getCACertificates,
    rootCertificates,
    convertALPNProtocols,
    CLIENT_RENEG_LIMIT,
    CLIENT_RENEG_WINDOW,
    DEFAULT_CIPHERS,
    DEFAULT_ECDH_CURVE,
    DEFAULT_MIN_VERSION,
    DEFAULT_MAX_VERSION,
  };

  interface TlsModule {
    TLSSocket: typeof TLSSocket;
    Server: typeof Server;
    SecureContext: typeof SecureContext;
    connect: typeof connect;
    createServer: typeof createServer;
    createSecureContext: typeof createSecureContext;
    checkServerIdentity: typeof checkServerIdentity;
    getCiphers: typeof getCiphers;
    getCACertificates: typeof getCACertificates;
    readonly rootCertificates: typeof rootCertificates;
    convertALPNProtocols: typeof convertALPNProtocols;
    CLIENT_RENEG_LIMIT: typeof CLIENT_RENEG_LIMIT;
    CLIENT_RENEG_WINDOW: typeof CLIENT_RENEG_WINDOW;
    DEFAULT_CIPHERS: typeof DEFAULT_CIPHERS;
    DEFAULT_ECDH_CURVE: typeof DEFAULT_ECDH_CURVE;
    DEFAULT_MIN_VERSION: typeof DEFAULT_MIN_VERSION;
    DEFAULT_MAX_VERSION: typeof DEFAULT_MAX_VERSION;
  }
  const tls: TlsModule;
  export default tls;
}

declare module "node:tls" {
  export * from "tls";
  export { default } from "tls";
}
