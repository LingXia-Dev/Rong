# HTTP — fetch / Request / Response / SSE

Web-standard Fetch API and Server-Sent Events.

## fetch

```javascript
const response = await fetch("https://api.example.com/data");
const json = await response.json();

// POST
const response = await fetch("https://api.example.com/submit", {
  method: "POST",
  headers: { "Content-Type": "application/json" },
  body: JSON.stringify({ name: "rong" }),
});
```

### Signature

```typescript
fetch(input: string | Request | URL, init?: RequestInit): Promise<Response>
```

### RequestInit

| Property | Type | Description |
|----------|------|-------------|
| `method` | `string` | HTTP method, default `"GET"` |
| `headers` | `Headers \| Record<string, string> \| [string, string][]` | Request headers |
| `body` | `string \| ArrayBuffer \| Uint8Array \| Blob \| FormData \| URLSearchParams \| ReadableStream` | Request body |
| `redirect` | `"follow" \| "error" \| "manual"` | Redirect policy |
| `signal` | `AbortSignal` | Cancellation signal |

### Errors

A request that cannot connect or times out rejects with a `TypeError` (`code`
`E_IO`). One the host's network guard refused, for its URL or for the address
it resolves to, rejects with `code` `E_PERMISSION_DENIED`.

---

## Request

```javascript
const req = new Request("https://api.example.com", {
  method: "POST",
  headers: { "Content-Type": "application/json" },
  body: JSON.stringify({ key: "value" }),
});

const req2 = new Request(req); // clone from existing
```

### Properties

| Property | Type | Description |
|----------|------|-------------|
| `url` | `string` | Request URL |
| `method` | `string` | HTTP method |
| `headers` | `Headers` | Request headers |
| `body` | `ReadableStream \| null` | Body stream |
| `redirect` | `string` | Redirect policy |
| `signal` | `AbortSignal` | Cancellation signal |

### Methods

| Method | Returns | Description |
|--------|---------|-------------|
| `clone()` | `Request` | Clone the request |
| `text()` | `Promise<string>` | Read body as text |
| `json()` | `Promise<any>` | Read body as JSON |
| `arrayBuffer()` | `Promise<ArrayBuffer>` | Read body as binary |
| `blob()` | `Promise<Blob>` | Read body as Blob |

---

## Response

```javascript
// Manual construction
const res = new Response("Hello", {
  status: 200,
  headers: { "Content-Type": "text/plain" },
});

// JSON, with its content type
const created = Response.json({ id: 7 }, { status: 201 });

// From fetch
const res = await fetch(url);
if (res.ok) {
  const data = await res.json();
}
```

### Properties

| Property | Type | Description |
|----------|------|-------------|
| `url` | `string` | Response URL |
| `status` | `number` | HTTP status code |
| `statusText` | `string` | Status text |
| `ok` | `boolean` | Status 200-299 |
| `headers` | `Headers` | Response headers |
| `body` | `ReadableStream \| null` | Body stream |
| `bodyUsed` | `boolean` | Whether body is consumed |
| `redirected` | `boolean` | Whether redirected |
| `type` | `string` | Response type |

### Methods

| Method | Returns |
|--------|---------|
| `text()` | `Promise<string>` |
| `json()` | `Promise<any>` |
| `arrayBuffer()` | `Promise<ArrayBuffer>` |
| `blob()` | `Promise<Blob>` |
| `formData()` | `Promise<FormData>` |
| `clone()` | `Response` |

---

## Headers

```javascript
const h = new Headers({ "Content-Type": "application/json" });
const h2 = new Headers([["Accept", "text/html"], ["Accept", "application/json"]]);
const h3 = new Headers(existingHeaders);

h.set("Authorization", "Bearer token");
h.append("Accept", "text/html");
h.get("Content-Type"); // "application/json"
h.has("Authorization"); // true
h.delete("Authorization");

for (const [name, value] of h.entries()) {
  console.log(`${name}: ${value}`);
}
```

| Method | Description |
|--------|-------------|
| `get(name)` | Get value |
| `set(name, value)` | Set value |
| `append(name, value)` | Append value |
| `delete(name)` | Delete |
| `has(name)` | Check existence |
| `getSetCookie()` | Get all `Set-Cookie` header values (Rong extension) |
| `entries()` | Iterate `[name, value]` |
| `keys()` | Iterate names |
| `values()` | Iterate values |
| `forEach(fn)` | For each entry |

---

## SSE (Server-Sent Events)

```javascript
const sse = new Rong.SSE("https://api.example.com/chat", {
  method: "POST",
  headers: { "Content-Type": "application/json", Authorization: "Bearer token" },
  body: JSON.stringify({ prompt: "hi" }),
  signal: AbortSignal.timeout(60000),
  reconnect: { enabled: true, baseDelayMs: 1000, maxDelayMs: 30000, maxRetries: 10 },
  requestTimeoutMs: 60000,
  idleTimeoutMs: 45000,
});

try {
  for await (const event of sse) {
    console.log(event.type, event.data);
    if (done) break; // closes the connection
  }
} catch (e) {
  if (e.reason === "http_status") console.log(e.data.status, e.data.body);
}

sse.close(); // manual close
```

### Properties

| Property | Type | Description |
|----------|------|-------------|
| `url` | `string` | Connection URL |

### Methods

| Method | Description |
|--------|-------------|
| `close()` | Close connection |

Leaving `for await` early (`break`, `return`, a throw) calls the iterator's
`return()`, which closes the connection.

### Options

| Option | Type | Description |
|--------|------|-------------|
| `method` | `string` | HTTP method, default `"GET"` |
| `body` | `string \| ArrayBuffer \| Uint8Array` | Request body, sent again on every reconnect |
| `headers` | `Record<string, string>` | Request headers. A caller header replaces the default of the same name: `Accept: text/event-stream` is sent only when no `Accept` is given; likewise `Cache-Control: no-cache` and `User-Agent` |
| `signal` | `AbortSignal` | Cancellation signal |
| `requestTimeoutMs` | `number` | Wait for the response head, default `60000`. It does not bound the open stream |
| `idleTimeoutMs` | `number` | An open stream that sends no bytes (comments and heartbeats included) for this long counts as dropped. Unset: no limit |
| `reconnect` | `object` | Reconnect policy: `enabled` (default `true`), `maxRetries` (default unlimited), `baseDelayMs` (default `1000`), `maxDelayMs` (default `30000`) |

### Reconnect

- Retried: a failed connection, a request timeout, a dropped or idle stream,
  and a clean server close. Once a stream has opened, also a name that resolves
  to an address the host's network guard refuses. With `reconnect.enabled: false`
  a clean close ends iteration; the others throw.
- Never retried: a status other than 2xx, a 2xx that is not
  `text/event-stream`, or any other refusal by the host's network guard — thrown
  at once. A `204` ends iteration.
- The delay starts at `baseDelayMs` and doubles up to `maxDelayMs`. A server
  `retry:` field sets the next delay (clamped to `maxDelayMs`) and is kept for
  later reconnects. The retry count resets once a stream opens; `maxRetries`
  counts consecutive failed attempts.
- The last event `id` is sent as `Last-Event-ID` on every reconnect.

### Errors

Thrown errors carry `code` and a stable `reason`:

| `reason` | `code` | When |
|----------|--------|------|
| `http_status` | `E_NETWORK` | Status other than 2xx |
| `content_type` | `E_NETWORK` | 2xx that is not `text/event-stream` |
| `connection_failed` | `E_NETWORK` | Connecting or sending failed (after the retries) |
| `stream_failed` | `E_NETWORK` | An open stream broke (after the retries) |
| `request_timeout` | `E_TIMEOUT` | No response head within `requestTimeoutMs` |
| `idle_timeout` | `E_TIMEOUT` | No bytes within `idleTimeoutMs` |
| `access_denied` | `E_PERMISSION_DENIED` | The host's network guard refused the URL, or the address it resolves to (after the retries, once a stream has opened) |

For `http_status` and `content_type`, `error.data` is
`{ status, statusText, headers, body, bodyTruncated }`: header names are
lowercase (repeats joined with `", "`), and `body` is the response text, at most
64 KiB of it.

### Yielded event shape

| Property | Type |
|----------|------|
| `type` | `string` |
| `data` | `string` |
| `id` | `string` |
| `origin` | `string` |
