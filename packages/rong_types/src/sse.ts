export interface SSEOptions {
  /** Request method; default `"GET"`. */
  method?: string;
  /** Request body, sent again on every reconnect. */
  body?: string | ArrayBuffer | Uint8Array;
  /** Request headers; a caller header replaces the default of the same name. */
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
export interface SSEErrorResponse {
  readonly status: number;
  readonly statusText: string;
  /** Lowercase names; repeated headers joined with `", "`. */
  readonly headers: Record<string, string>;
  /** The body as text, at most 64 KiB of it. */
  readonly body: string;
  readonly bodyTruncated: boolean;
}

export interface SSEEvent {
  readonly type: string;
  readonly data: string;
  readonly id: string;
  readonly origin: string;
}

export interface SSE extends AsyncIterable<SSEEvent> {
  readonly url: string;
  close(): void;
  [Symbol.asyncIterator](): AsyncIterator<SSEEvent>;
}

export interface SSEConstructor {
  new (url: string, options?: SSEOptions): SSE;
}
