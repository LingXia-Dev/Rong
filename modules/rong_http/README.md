# rong_http

HTTP client providing the standard Fetch API and Server-Sent Events.

## JS APIs

- `fetch(url, options?)` — global function for making HTTP requests
  - Supports `method`, `headers`, `body`, `signal`, `redirect`
  - Returns `Response` with `text()`, `json()`, `arrayBuffer()`, `blob()`, `formData()`, `body` stream
  - Default timeout: 60 seconds; use `AbortSignal` for per-request cancellation
- `Headers` — HTTP headers class
  - `get()`, `set()`, `append()`, `delete()`, `has()`, `forEach()`, `entries()`, `keys()`, `values()`, `getSetCookie()`
- `Request` — HTTP request class
  - `method`, `headers`, `url`, `signal`, `redirect`, `clone()`, plus body mixin methods
- `Rong.SSE` — Server-Sent Events async iterator client
  - `new Rong.SSE(url, options?)` — connect to an SSE endpoint, returns an `AsyncIterable<SSEEvent>`
  - `for await (const event of sse)` — iterate events (`{ type, data, id, origin }`)
  - `close()` — close the connection
  - `url` — the connection URL
  - Options: `method`, `body`, `headers`, `signal`, `requestTimeoutMs` (response head), `idleTimeoutMs` (silent open stream), `reconnect` (with `enabled` = true, `maxRetries` = unlimited, `baseDelayMs` = 1000, `maxDelayMs` = 30000)
  - Errors carry `code` and `reason` (`http_status`, `content_type`, `connection_failed`, `stream_failed`, `request_timeout`, `idle_timeout`, `access_denied`); a refused response is on `error.data` as `{ status, statusText, headers, body, bodyTruncated }` (body capped at 64 KiB). An error status is never retried; a 204 ends iteration
