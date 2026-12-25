// Versioned `logic-web` runtime profile published with rong_typegen.
// Do not edit downstream copies by hand.
//
// Ambient globals implemented by the Rong Logic runtime without requiring the
// browser DOM library or the @rongjs/rong TypeScript package.

declare function setTimeout(callback: () => void, delay?: number): number;
declare function clearTimeout(id: number): void;
declare function setInterval(callback: () => void, delay?: number): number;
declare function clearInterval(id: number): void;

declare function atob(data: string): string;
declare function btoa(data: string): string;

interface TextEncoder {
  readonly encoding: string;
  encode(input?: string): Uint8Array;
  encodeInto(source: string, destination: Uint8Array): { read: number; written: number };
}
declare var TextEncoder: { new (): TextEncoder; prototype: TextEncoder };

interface TextDecoderOptions { fatal?: boolean; ignoreBOM?: boolean }
interface TextDecoder {
  readonly encoding: string;
  readonly fatal: boolean;
  readonly ignoreBOM: boolean;
  decode(input?: ArrayBuffer | ArrayBufferView, options?: { stream?: boolean }): string;
}
declare var TextDecoder: { new (label?: string, options?: TextDecoderOptions): TextDecoder; prototype: TextDecoder };

interface URLSearchParams {
  append(name: string, value: string): void;
  delete(name: string): void;
  get(name: string): string | null;
  getAll(name: string): string[];
  has(name: string): boolean;
  set(name: string, value: string): void;
  sort(): void;
  entries(): Array<[string, string]>;
  keys(): string[];
  values(): string[];
  forEach(callback: (value: string, key: string) => void, thisArg?: any): void;
  toString(): string;
  readonly size: number;
}
declare var URLSearchParams: {
  new (init?: string | Array<[string, string]> | Record<string, string>): URLSearchParams;
  prototype: URLSearchParams;
};

interface URL {
  hash: string;
  host: string;
  hostname: string;
  href: string;
  readonly origin: string;
  password: string;
  pathname: string;
  port: string;
  protocol: string;
  search: string;
  username: string;
  readonly searchParams: URLSearchParams;
  toString(): string;
  toJSON(): string;
}
declare var URL: { new (url: string, base?: string): URL; prototype: URL };

interface EventOptions { bubbles?: boolean; cancelable?: boolean; composed?: boolean }
interface Event {
  readonly type: string;
  readonly bubbles: boolean;
  readonly cancelable: boolean;
  readonly composed: boolean;
}
declare var Event: { new (type: string, options?: EventOptions): Event; prototype: Event };

interface CustomEventOptions extends EventOptions { detail?: any }
interface CustomEvent extends Event { readonly detail: any }
declare var CustomEvent: { new (type: string, options?: CustomEventOptions): CustomEvent; prototype: CustomEvent };

type EventListener = (event: Event) => void;
interface AddEventListenerOptions { once?: boolean; capture?: boolean; passive?: boolean }
interface EventTarget {
  addEventListener(type: string, listener: EventListener, options?: boolean | AddEventListenerOptions): void;
  removeEventListener(type: string, listener: EventListener, options?: boolean | AddEventListenerOptions): void;
  dispatchEvent(event: Event): boolean;
}
declare var EventTarget: { new (): EventTarget; prototype: EventTarget };

type EventName = string | symbol;
type EventEmitterListener = (...args: any[]) => void;
interface EventEmitter extends EventTarget {
  on(eventName: EventName, listener: EventEmitterListener): this;
  addListener(eventName: EventName, listener: EventEmitterListener): this;
  once(eventName: EventName, listener: EventEmitterListener): this;
  off(eventName: EventName, listener: EventEmitterListener): this;
  removeListener(eventName: EventName, listener: EventEmitterListener): this;
  removeAllListeners(eventName?: EventName): this;
  prependListener(eventName: EventName, listener: EventEmitterListener): this;
  prependOnceListener(eventName: EventName, listener: EventEmitterListener): this;
  emit(eventName: EventName, ...args: any[]): boolean;
  eventNames(): EventName[];
  setMaxListeners(count: number): this;
  getMaxListeners(): number;
  listenerCount(eventName: EventName, listener?: EventEmitterListener): number;
}
declare var EventEmitter: { new (): EventEmitter; prototype: EventEmitter };

interface AbortSignal extends EventTarget {
  readonly aborted: boolean;
  readonly reason: any;
  onabort: ((event: Event) => void) | null;
  throwIfAborted(): void;
}
declare var AbortSignal: {
  prototype: AbortSignal;
  any(signals: AbortSignal[]): AbortSignal;
  abort(reason?: any): AbortSignal;
  timeout(milliseconds: number): AbortSignal;
};

interface AbortController {
  readonly signal: AbortSignal;
  abort(reason?: any): void;
}
declare var AbortController: { new (): AbortController; prototype: AbortController };

type DOMExceptionName =
  | 'IndexSizeError' | 'HierarchyRequestError' | 'InvalidCharacterError'
  | 'NoModificationAllowedError' | 'NotFoundError' | 'NotSupportedError'
  | 'InvalidStateError' | 'SyntaxError' | 'InvalidModificationError'
  | 'NamespaceError' | 'InvalidAccessError' | 'TypeMismatchError'
  | 'SecurityError' | 'NetworkError' | 'AbortError' | 'URLMismatchError'
  | 'QuotaExceededError' | 'TimeoutError' | 'InvalidNodeTypeError'
  | 'DataCloneError' | 'Error';
interface DOMException extends Error {
  readonly name: string;
  readonly message: string;
  readonly stack: string;
}
declare var DOMException: { new (message?: string, name?: DOMExceptionName): DOMException; prototype: DOMException };

type BlobPart = Blob | ArrayBuffer | ArrayBufferView | string;
interface BlobOptions { type?: string; endings?: 'transparent' | 'native' }
interface Blob {
  readonly size: number;
  readonly type: string;
  slice(start?: number, end?: number, contentType?: string): Blob;
  arrayBuffer(): Promise<ArrayBuffer>;
  text(): Promise<string>;
  bytes(): Promise<Uint8Array>;
}
declare var Blob: { new (blobParts?: BlobPart[], options?: BlobOptions): Blob; prototype: Blob };

interface FileOptions extends BlobOptions { lastModified?: number }
interface File extends Blob {
  readonly name: string;
  readonly lastModified: number;
}
declare var File: { new (fileBits: BlobPart[], fileName: string, options?: FileOptions): File; prototype: File };

interface FormData {
  append(name: string, value: string | Blob, filename?: string): void;
  delete(name: string): void;
  get(name: string): string | File | null;
  getAll(name: string): Array<string | File>;
  has(name: string): boolean;
  set(name: string, value: string | Blob, filename?: string): void;
  entries(): IterableIterator<[string, string | File]>;
  keys(): IterableIterator<string>;
  values(): IterableIterator<string | File>;
  forEach(
    callback: (value: string | File, key: string, parent: FormData) => void,
    thisArg?: any,
  ): void;
}
declare var FormData: { new (): FormData; prototype: FormData };

interface ReadableStreamDefaultReader<R = any> {
  read(): Promise<{ done: boolean; value: R }>;
  releaseLock(): void;
  cancel(reason?: any): Promise<void>;
}
interface ReadableStream<R = any> {
  readonly locked: boolean;
  getReader(): ReadableStreamDefaultReader<R>;
  cancel(reason?: any): Promise<void>;
  pipeTo(destination: WritableStream<R>, options?: { preventClose?: boolean; preventAbort?: boolean; preventCancel?: boolean; signal?: AbortSignal }): Promise<void>;
  pipeThrough<T>(transform: { writable: WritableStream<R>; readable: ReadableStream<T> }): ReadableStream<T>;
}
interface ReadableStreamDefaultController<R = any> {
  readonly desiredSize: number | null;
  enqueue(chunk: R): void;
  close(): void;
  error(reason?: any): void;
}
interface UnderlyingSource<R = any> {
  start?(controller: ReadableStreamDefaultController<R>): any;
  pull?(controller: ReadableStreamDefaultController<R>): void | PromiseLike<void>;
  cancel?(reason?: any): void | PromiseLike<void>;
}
interface QueuingStrategy<R = any> {
  highWaterMark?: number;
  size?(chunk: R): number;
}
declare var ReadableStream: {
  new <R = any>(underlyingSource?: UnderlyingSource<R>, strategy?: QueuingStrategy<R>): ReadableStream<R>;
  prototype: ReadableStream;
};

interface WritableStreamDefaultWriter<W = any> {
  write(chunk?: W): Promise<void>;
  close(): Promise<void>;
  abort(reason?: any): Promise<void>;
  releaseLock(): void;
}
interface WritableStream<W = any> {
  getWriter(): WritableStreamDefaultWriter<W>;
  abort(reason?: any): Promise<void>;
}
declare var WritableStream: { new <W = any>(underlyingSink?: any): WritableStream<W>; prototype: WritableStream };

type CompressionFormat = 'gzip' | 'deflate' | 'deflate-raw';
interface CompressionStream {
  readonly readable: ReadableStream<Uint8Array>;
  readonly writable: WritableStream<Uint8Array>;
}
declare var CompressionStream: {
  new (format: CompressionFormat): CompressionStream;
  prototype: CompressionStream;
};
interface DecompressionStream {
  readonly readable: ReadableStream<Uint8Array>;
  readonly writable: WritableStream<Uint8Array>;
}
declare var DecompressionStream: {
  new (format: CompressionFormat): DecompressionStream;
  prototype: DecompressionStream;
};

type HeadersInit = Record<string, string> | Array<[string, string]> | Headers;
interface Headers {
  append(name: string, value: string): void;
  delete(name: string): void;
  get(name: string): string | null;
  has(name: string): boolean;
  set(name: string, value: string): void;
  forEach(callback: (value: string, name: string, self: Headers) => void, thisArg?: any): void;
  entries(): IterableIterator<[string, string]>;
  keys(): IterableIterator<string>;
  values(): IterableIterator<string>;
  getSetCookie(): string[];
}
declare var Headers: { new (init?: HeadersInit): Headers; prototype: Headers };

type BodyInit = string | Blob | ArrayBuffer | ArrayBufferView | FormData | URLSearchParams | ReadableStream<Uint8Array>;
interface Body {
  readonly bodyUsed: boolean;
  readonly body: ReadableStream<Uint8Array> | null;
  text(): Promise<string>;
  json<T = any>(): Promise<T>;
  arrayBuffer(): Promise<ArrayBuffer>;
  formData(): Promise<FormData>;
}

interface RequestInit {
  method?: string;
  headers?: HeadersInit | Headers;
  body?: BodyInit | null;
  redirect?: 'follow' | 'error' | 'manual';
  signal?: AbortSignal | null;
}
type RequestInfo = string | Request | URL;
interface Request extends Body {
  readonly method: string;
  readonly headers: Headers;
  readonly redirect: string;
  readonly signal: AbortSignal | null;
  readonly url: string;
  readonly cache: string;
  readonly keepalive: boolean;
  clone(): Request;
}
declare var Request: { new (input: RequestInfo | string, init?: RequestInit): Request; prototype: Request };

interface ResponseInit { status?: number; statusText?: string; headers?: HeadersInit }
interface Response extends Body {
  readonly status: number;
  readonly statusText: string;
  readonly ok: boolean;
  readonly headers: Headers;
  readonly type: string;
  readonly redirected: boolean;
  readonly url: string;
  blob(): Promise<Blob>;
  clone(): Response;
}
declare var Response: {
  new (body?: BodyInit | null, init?: ResponseInit): Response;
  prototype: Response;
  error(): Response;
  json(data: any, init?: ResponseInit): Response;
  redirect(url: string, status?: number): Response;
};

declare function fetch(url: RequestInfo | URL, options?: RequestInit): Promise<Response>;

type AlgorithmIdentifier = string | { name: string; [option: string]: any };
type BufferSource = ArrayBufferView | ArrayBuffer;
type KeyType = 'secret' | 'public' | 'private';
type KeyUsage =
  | 'encrypt' | 'decrypt' | 'sign' | 'verify'
  | 'deriveKey' | 'deriveBits' | 'wrapKey' | 'unwrapKey';
type KeyFormat = 'raw' | 'jwk';
type AesKeyLength = 128 | 192 | 256;

interface KeyAlgorithm { name: string }
interface HmacKeyAlgorithm extends KeyAlgorithm { hash: KeyAlgorithm; length: number }
interface AesKeyAlgorithm extends KeyAlgorithm { length: number }

interface JsonWebKey {
  kty: string;
  k?: string;
  alg?: string;
  ext?: boolean;
  key_ops?: KeyUsage[];
}

interface CryptoKey {
  readonly type: KeyType;
  readonly extractable: boolean;
  readonly algorithm: HmacKeyAlgorithm | AesKeyAlgorithm;
  readonly usages: KeyUsage[];
}
declare var CryptoKey: { prototype: CryptoKey };

interface HmacKeyGenParams { name: 'HMAC'; hash: AlgorithmIdentifier; length?: number }
interface HmacImportParams { name: 'HMAC'; hash: AlgorithmIdentifier; length?: number }
interface AesKeyGenParams { name: 'AES-GCM' | 'AES-CBC'; length: AesKeyLength }
interface AesGcmParams {
  name: 'AES-GCM';
  /** 96-bit (12-byte) IVs only. */
  iv: BufferSource;
  additionalData?: BufferSource;
  tagLength?: 128;
}
interface AesCbcParams { name: 'AES-CBC'; iv: BufferSource }
interface Pbkdf2Params {
  name: 'PBKDF2';
  salt: BufferSource;
  iterations: number;
  hash: AlgorithmIdentifier;
}
interface HkdfParams {
  name: 'HKDF';
  salt: BufferSource;
  info: BufferSource;
  hash: AlgorithmIdentifier;
}
type DeriveParams = Pbkdf2Params | HkdfParams;
type KeyGenParams = AesKeyGenParams | HmacKeyGenParams;

interface SubtleCrypto {
  digest(algorithm: AlgorithmIdentifier, data: BufferSource): Promise<ArrayBuffer>;
  generateKey(
    algorithm: KeyGenParams,
    extractable: boolean,
    keyUsages: KeyUsage[],
  ): Promise<CryptoKey>;
  importKey(
    format: 'raw',
    keyData: BufferSource,
    algorithm: AlgorithmIdentifier | HmacImportParams | AesKeyGenParams,
    extractable: boolean,
    keyUsages: KeyUsage[],
  ): Promise<CryptoKey>;
  importKey(
    format: 'jwk',
    keyData: JsonWebKey,
    algorithm: AlgorithmIdentifier | HmacImportParams | AesKeyGenParams,
    extractable: boolean,
    keyUsages: KeyUsage[],
  ): Promise<CryptoKey>;
  exportKey(format: 'raw', key: CryptoKey): Promise<ArrayBuffer>;
  exportKey(format: 'jwk', key: CryptoKey): Promise<JsonWebKey>;
  sign(
    algorithm: AlgorithmIdentifier,
    key: CryptoKey,
    data: BufferSource,
  ): Promise<ArrayBuffer>;
  verify(
    algorithm: AlgorithmIdentifier,
    key: CryptoKey,
    signature: BufferSource,
    data: BufferSource,
  ): Promise<boolean>;
  encrypt(
    algorithm: AesGcmParams | AesCbcParams,
    key: CryptoKey,
    data: BufferSource,
  ): Promise<ArrayBuffer>;
  decrypt(
    algorithm: AesGcmParams | AesCbcParams,
    key: CryptoKey,
    data: BufferSource,
  ): Promise<ArrayBuffer>;
  deriveBits(algorithm: DeriveParams, baseKey: CryptoKey, length: number): Promise<ArrayBuffer>;
  deriveKey(
    algorithm: DeriveParams,
    baseKey: CryptoKey,
    derivedKeyType: KeyGenParams,
    extractable: boolean,
    keyUsages: KeyUsage[],
  ): Promise<CryptoKey>;
}
declare var SubtleCrypto: { prototype: SubtleCrypto };

type IntegerTypedArray =
  | Int8Array | Uint8Array | Uint8ClampedArray
  | Int16Array | Uint16Array
  | Int32Array | Uint32Array
  | BigInt64Array | BigUint64Array;

interface Crypto {
  readonly subtle: SubtleCrypto;
  getRandomValues<T extends IntegerTypedArray>(array: T): T;
  randomUUID(): string;
}
declare var Crypto: { prototype: Crypto };
declare var crypto: Crypto;

interface Console {
  log(...args: any[]): void;
  error(...args: any[]): void;
  warn(...args: any[]): void;
  info(...args: any[]): void;
  debug(...args: any[]): void;
  assert(condition?: any, ...args: any[]): void;
  dir(value?: any, options?: { depth?: number; maxArrayLength?: number; maxObjectKeys?: number }): void;
  trace(...args: any[]): void;
  time(label?: string): void;
  timeLog(label?: string, ...args: any[]): void;
  timeEnd(label?: string): void;
  count(label?: string): void;
  countReset(label?: string): void;
  clear(): void;
}
declare var console: Console;

interface RongSSEOptions {
  /** Request method; default `"GET"`. */
  method?: string;
  /** Request body, sent again on every reconnect. */
  body?: string | ArrayBuffer | Uint8Array;
  /** Request headers; values must be strings. A caller header replaces the default of the same name. */
  headers?: Record<string, string>;
  /** Wait for the response head, in ms; default 60000. */
  requestTimeoutMs?: number;
  /** An open stream silent (comments included) this long counts as dropped. */
  idleTimeoutMs?: number;
  signal?: AbortSignal;
  reconnect?: {
    enabled?: boolean;
    maxRetries?: number;
    baseDelayMs?: number;
    maxDelayMs?: number;
  };
}

/** `error.data` when the server refused the stream (`reason` `http_status` or `content_type`). */
interface RongSSEErrorResponse {
  readonly status: number;
  readonly statusText: string;
  /** Lowercase names; repeated headers joined with `", "`. */
  readonly headers: Record<string, string>;
  /** The body as text, at most 64 KiB of it. */
  readonly body: string;
  readonly bodyTruncated: boolean;
}

interface RongSSEEvent {
  readonly type: string;
  readonly data: string;
  /** The event's `id:` field, or `""`. */
  readonly id: string;
  readonly origin: string;
}

/** A server-sent event stream; iterate it with `for await`. */
interface RongSSE extends AsyncIterableIterator<RongSSEEvent> {
  readonly url: string;
  close(): void;
  next(): Promise<IteratorResult<RongSSEEvent, undefined>>;
  return(): Promise<IteratorResult<RongSSEEvent, undefined>>;
  [Symbol.asyncIterator](): this;
}

interface RongSSEConstructor {
  new (url: string, options?: RongSSEOptions): RongSSE;
  readonly prototype: RongSSE;
}

/** Host APIs on the `Rong` namespace that every Rong Logic runtime installs. */
interface RongLogicNamespace {
  readonly SSE: RongSSEConstructor;
}
declare var Rong: RongLogicNamespace;
