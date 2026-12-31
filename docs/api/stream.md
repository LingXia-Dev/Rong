# Streams — ReadableStream / WritableStream / CompressionStream / DecompressionStream

Web Streams API with async iteration, piping, and teeing.

## ReadableStream

### Create

```javascript
// From underlying source
const stream = new ReadableStream({
  start(controller) {
    controller.enqueue(new Uint8Array([1, 2, 3]));
    controller.close();
  },
  // Called once if reading stops early. `reason` is what `cancel` or the abort
  // was given, the error of a pipe's destination, or an array with the reasons
  // of both branches of tee(). An aborted upload gives none.
  cancel(reason) {},
});

// Produced only as it is read
let page = 0;
const pages = new ReadableStream({
  async pull(controller) {
    const text = await loadPage(page++);
    if (text === null) controller.close();
    else controller.enqueue(new TextEncoder().encode(text));
  },
});

// From fetch response
const response = await fetch(url);
const reader = response.body.getReader();
```

`pull(controller)` is called whenever the stream has room, after `start` is
done and never while the last `pull` still runs. An error it throws or rejects
with is the stream's error; so is one of an async `start`.

A second argument says how much is kept ready before it is read:
`new ReadableStream(source, { highWaterMark: 4 })`. The default is one chunk; `0`
pulls only for a read that waits. With `size(chunk)` the mark is in that unit,
for example bytes: `{ highWaterMark: 65536, size: (chunk) => chunk.byteLength }`.

| Controller | Description |
|------------|-------------|
| `enqueue(chunk)` | Add a chunk |
| `close()` | End the stream after the chunks it has |
| `error(reason)` | Fail the stream |
| `desiredSize` | Room left: 0 or less when full, `null` once it failed |

### Read

```javascript
// Reader mode
const reader = stream.getReader();
while (true) {
  const { value, done } = await reader.read();
  if (done) break;
  console.log(value); // Uint8Array chunk
}

// Async iteration (recommended)
for await (const chunk of stream) {
  console.log(chunk);
}
```

Leaving the loop early (`break`, `return`, a thrown error) cancels the stream.

### Pipe

```javascript
await readable.pipeTo(writable);

// With options
await readable.pipeTo(writable, {
  preventClose: false,
  preventAbort: false,
  preventCancel: false,
  signal: controller.signal,
});

const transformed = readable.pipeThrough(new CompressionStream("gzip"));
```

### Tee

```javascript
const [branch1, branch2] = stream.tee();
```

### Properties & Methods

| Method / Property | Description |
|-------------------|-------------|
| `locked` | Whether locked by a reader |
| `getReader()` | Acquire reader (locks the stream) |
| `cancel(reason?)` | Stop the stream and call the source's `cancel(reason)`; rejects while the stream is locked |
| `pipeTo(dest, options?)` | Pipe to WritableStream |
| `pipeThrough(transform, options?)` | Pipe through an object exposing `readable` and `writable` |
| `tee()` | Split into two streams |
| `[Symbol.asyncIterator]` | Supports `for await...of` |

---

## WritableStream

### Create

```javascript
const writable = new WritableStream({
  write(chunk) {
    console.log("received:", chunk);
  },
  close() {
    console.log("stream closed");
  },
  abort(reason) {
    console.log("aborted:", reason);
  },
});
```

### Write

```javascript
const writer = writable.getWriter();
await writer.write(new Uint8Array([1, 2, 3]));
await writer.write(new Uint8Array([4, 5, 6]));
await writer.close();
```

### Properties & Methods

| Method / Property | Description |
|-------------------|-------------|
| `locked` | Whether locked by a writer |
| `getWriter()` | Acquire writer (locks the stream) |
| `abort(reason?)` | Abort the stream |

### Writer Methods

| Method | Description |
|--------|-------------|
| `write(chunk)` | Write a chunk |
| `close()` | Close the stream |
| `abort(reason?)` | Abort the stream |
| `releaseLock()` | Release the lock |

---

## Common Patterns

### Download and process

```javascript
const response = await fetch("https://example.com/large-file");
for await (const chunk of response.body) {
  process(chunk);
}
```

### Pipe to file

```javascript
const response = await fetch(sourceUrl);
const handle = await Rong.file("large-file").open({ write: true, create: true, truncate: true });
await response.body.pipeTo(handle.writable);
await handle.close();
```

---

## `CompressionStream`

Supported formats:

- `"gzip"`
- `"deflate"`
- `"deflate-raw"`

```javascript
const compressed = source.pipeThrough(new CompressionStream("gzip"));
```

### Properties

| Method / Property | Description |
|-------------------|-------------|
| `readable` | Compressed output `ReadableStream` |
| `writable` | Input `WritableStream` |

---

## `DecompressionStream`

Supported formats:

- `"gzip"`
- `"deflate"`
- `"deflate-raw"`

```javascript
const decompressed = source.pipeThrough(new DecompressionStream("gzip"));
```

### Properties

| Method / Property | Description |
|-------------------|-------------|
| `readable` | Decompressed output `ReadableStream` |
| `writable` | Input `WritableStream` |
