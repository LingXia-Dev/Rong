describe("ReadableStream (constructor + reader)", () => {
  test("hides internal stream helper classes from global scope", () => {
    assert.equal(typeof ReadableStreamDefaultReader, "undefined");
    assert.equal(typeof ReadableStreamDefaultController, "undefined");
    assert.equal(typeof WritableStreamDefaultWriter, "undefined");

    const reader = new ReadableStream({}).getReader();
    let readerFailed = false;
    try {
      new reader.constructor();
    } catch (e) {
      readerFailed = true;
    }
    expect(readerFailed).toBe(true);
    reader.releaseLock();

    const writer = new WritableStream({}).getWriter();
    let writerFailed = false;
    try {
      new writer.constructor();
    } catch (e) {
      writerFailed = true;
    }
    expect(writerFailed).toBe(true);
    writer.releaseLock();
  });

  test("new ReadableStream(start) enqueues and closes", async () => {
    const rs = new ReadableStream({
      start(controller) {
        controller.enqueue(new TextEncoder().encode("a"));
        controller.enqueue(new TextEncoder().encode("b"));
        controller.close();
      },
    });

    const reader = rs.getReader();
    const r1 = await reader.read();
    expect(r1.done).toBe(false);
    expect(new TextDecoder().decode(r1.value)).toBe("a");

    const r2 = await reader.read();
    expect(r2.done).toBe(false);
    expect(new TextDecoder().decode(r2.value)).toBe("b");

    const r3 = await reader.read();
    expect(r3.done).toBe(true);
  });

  test("getReader locking + releaseLock", async () => {
    const rs = new ReadableStream({
      start(controller) {
        controller.enqueue(new TextEncoder().encode("x"));
        controller.close();
      },
    });

    const r1 = rs.getReader();
    let threw = false;
    try {
      rs.getReader();
    } catch (e) {
      threw = true;
      expect(e instanceof TypeError).toBe(true);
    }
    if (!threw) throw new Error("expected getReader to throw while locked");

    await r1.releaseLock();
    const r2 = rs.getReader();
    const { value, done } = await r2.read();
    expect(done).toBe(false);
    expect(new TextDecoder().decode(value)).toBe("x");
  });
});

describe("WritableStream (sink + writer)", () => {
  test("collects chunks via sink.write and close", async () => {
    const collected = [];
    const ws = new WritableStream({
      write(chunk) {
        const u8 = new Uint8Array(chunk);
        collected.push(...u8);
      },
      close() {
        // no-op
      },
    });

    const writer = ws.getWriter();
    const enc = new TextEncoder();
    await writer.write(enc.encode("hello"));
    await writer.write(enc.encode("world"));
    await writer.close();

    const text = new TextDecoder().decode(new Uint8Array(collected));
    expect(text).toBe("helloworld");
  });

  test("supports async sink.write/close (promises)", async () => {
    const collected = [];
    const ws = new WritableStream({
      async write(chunk) {
        await new Promise((r) => setTimeout(r, 5));
        const u8 = new Uint8Array(chunk);
        collected.push(...u8);
      },
      async close() {
        await new Promise((r) => setTimeout(r, 5));
      },
    });

    const writer = ws.getWriter();
    const enc = new TextEncoder();
    await writer.write(enc.encode("foo"));
    await writer.write(enc.encode("bar"));
    await writer.close();

    const text = new TextDecoder().decode(new Uint8Array(collected));
    expect(text).toBe("foobar");
  });
});

describe("ReadableStream pipeTo", () => {
  test("pipes readable to writable (sink)", async () => {
    const enc = new TextEncoder();
    const dec = new TextDecoder();

    const rs = new ReadableStream({
      start(controller) {
        controller.enqueue(enc.encode("hello"));
        controller.enqueue(enc.encode("world"));
        controller.close();
      },
    });

    const collected = [];
    const ws = new WritableStream({
      write(chunk) {
        const u8 = new Uint8Array(chunk);
        collected.push(...u8);
      },
      close() {},
    });

    await rs.pipeTo(ws);
    const out = new TextDecoder().decode(new Uint8Array(collected));
    expect(out).toBe("helloworld");
  });

  test("respects preventClose option", async () => {
    const enc = new TextEncoder();
    let closed = false;
    const rs = new ReadableStream({
      start(controller) {
        controller.enqueue(enc.encode("x"));
        controller.close();
      },
    });
    const ws = new WritableStream({
      write(_) {},
      close() {
        closed = true;
      },
    });
    await rs.pipeTo(ws, { preventClose: true });
    expect(closed).toBe(false);
  });

  test("aborts the destination when write fails", async () => {
    const rs = new ReadableStream({
      start(controller) {
        controller.enqueue(new TextEncoder().encode("boom"));
        controller.close();
      },
    });

    let aborted = false;
    const ws = new WritableStream({
      write() {
        throw new Error("sink write failed");
      },
      abort() {
        aborted = true;
      },
    });

    let failed = false;
    try {
      await rs.pipeTo(ws);
    } catch (error) {
      failed = true;
      expect(error instanceof Error).toBe(true);
    }

    expect(failed).toBe(true);
    expect(aborted).toBe(true);
  });

  test("respects preventAbort when write fails", async () => {
    const rs = new ReadableStream({
      start(controller) {
        controller.enqueue(new TextEncoder().encode("boom"));
        controller.close();
      },
    });

    let aborted = false;
    const ws = new WritableStream({
      write() {
        throw new Error("sink write failed");
      },
      abort() {
        aborted = true;
      },
    });

    let failed = false;
    try {
      await rs.pipeTo(ws, { preventAbort: true });
    } catch (error) {
      failed = true;
      expect(error instanceof Error).toBe(true);
    }

    expect(failed).toBe(true);
    expect(aborted).toBe(false);
  });

  test("releases locks when the abort signal is already aborted", async () => {
    const controller = new AbortController();
    controller.abort("stop");

    const rs = new ReadableStream({});
    const ws = new WritableStream({});

    let failed = false;
    try {
      await rs.pipeTo(ws, { signal: controller.signal });
    } catch (error) {
      failed = true;
    }

    expect(failed).toBe(true);

    const reader = rs.getReader();
    reader.releaseLock();

    const writer = ws.getWriter();
    await writer.releaseLock();
  });
});

describe("ReadableStream pipeThrough", () => {
  test("pipes through a transform pair and returns the readable side", async () => {
    const enc = new TextEncoder();
    const dec = new TextDecoder();

    const source = new ReadableStream({
      start(controller) {
        controller.enqueue(enc.encode("hello"));
        controller.enqueue(enc.encode(" world"));
        controller.close();
      },
    });

    const transformedChunks = [];
    let transformController = null;
    const transform = {
      writable: new WritableStream({
        write(chunk) {
          transformedChunks.push(dec.decode(chunk).toUpperCase());
        },
        close() {
          transformController.enqueue(
            enc.encode(transformedChunks.join("")),
          );
          transformController.close();
        },
      }),
      readable: new ReadableStream({
        start(controller) {
          transformController = controller;
        },
      }),
    };

    const output = source.pipeThrough(transform);
    expect(output).toBe(transform.readable);

    const reader = output.getReader();
    const { done, value } = await reader.read();
    expect(done).toBe(false);
    expect(dec.decode(value)).toBe("HELLO WORLD");

    const finalRead = await reader.read();
    expect(finalRead.done).toBe(true);
  });

  test("validates transform.readable", () => {
    const rs = new ReadableStream({});

    expect(() =>
      rs.pipeThrough({
        readable: {},
        writable: new WritableStream({}),
      }),
    ).toThrow(TypeError);
  });

  test("throws when the source stream is already locked", () => {
    const rs = new ReadableStream({});
    rs.getReader();

    expect(() =>
      rs.pipeThrough(new CompressionStream("gzip")),
    ).toThrow(TypeError);
  });

  test("throws when transform.writable is already locked", () => {
    const source = new ReadableStream({
      start(controller) {
        controller.enqueue(new TextEncoder().encode("hello"));
        controller.close();
      },
    });
    const transform = new CompressionStream("gzip");
    transform.writable.getWriter();

    expect(() => source.pipeThrough(transform)).toThrow(TypeError);
  });

  test("respects preventClose for the transform writable side", async () => {
    const source = new ReadableStream({
      start(controller) {
        controller.enqueue(new TextEncoder().encode("x"));
        controller.close();
      },
    });

    let closed = false;
    const transform = {
      writable: new WritableStream({
        write() {},
        close() {
          closed = true;
        },
      }),
      readable: new ReadableStream({}),
    };

    source.pipeThrough(transform, { preventClose: true });
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(closed).toBe(false);
  });

  test("aborts transform.writable when piping fails", async () => {
    const source = new ReadableStream({
      start(controller) {
        controller.enqueue(new TextEncoder().encode("boom"));
        controller.close();
      },
    });

    let aborted = false;
    const transform = {
      writable: new WritableStream({
        write() {
          throw new Error("transform write failed");
        },
        abort() {
          aborted = true;
        },
      }),
      readable: new ReadableStream({}),
    };

    source.pipeThrough(transform);
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(aborted).toBe(true);
  });

  test("respects preventAbort when transform.writable fails", async () => {
    const source = new ReadableStream({
      start(controller) {
        controller.enqueue(new TextEncoder().encode("boom"));
        controller.close();
      },
    });

    let aborted = false;
    const transform = {
      writable: new WritableStream({
        write() {
          throw new Error("transform write failed");
        },
        abort() {
          aborted = true;
        },
      }),
      readable: new ReadableStream({}),
    };

    source.pipeThrough(transform, { preventAbort: true });
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(aborted).toBe(false);
  });

  test("does not leak locks when the abort signal is already aborted", async () => {
    const controller = new AbortController();
    controller.abort("stop");

    const source = new ReadableStream({});
    const transform = new CompressionStream("gzip");

    const output = source.pipeThrough(transform, { signal: controller.signal });
    expect(output).toBe(transform.readable);

    await new Promise((resolve) => setTimeout(resolve, 20));

    const reader = source.getReader();
    reader.releaseLock();

    const writer = transform.writable.getWriter();
    await writer.releaseLock();
  });
});

describe("ReadableStream async iterator", () => {
  test("iterates chunks with for await...of", async () => {
    const enc = new TextEncoder();
    const rs = new ReadableStream({
      start(controller) {
        controller.enqueue(enc.encode("A"));
        controller.enqueue(enc.encode("B"));
        controller.close();
      },
    });

    const collected = [];
    for await (const chunk of rs) {
      const u8 = new Uint8Array(chunk);
      collected.push(...u8);
    }
    const out = new TextDecoder().decode(new Uint8Array(collected));
    expect(out).toBe("AB");
  });
});

describe("ReadableStream tee", () => {
  test("duplicates chunks to both branches", async () => {
    const enc = new TextEncoder();
    const dec = new TextDecoder();

    const rs = new ReadableStream({
      start(controller) {
        controller.enqueue(enc.encode("hi"));
        controller.enqueue(enc.encode("!"));
        controller.close();
      },
    });

    const [b1, b2] = rs.tee();
    expect(b1 instanceof ReadableStream).toBe(true);
    expect(b2 instanceof ReadableStream).toBe(true);

    const r1 = b1.getReader();
    const r2 = b2.getReader();

    let s1 = "";
    while (true) {
      const { done, value } = await r1.read();
      if (done) break;
      s1 += dec.decode(value);
    }

    let s2 = "";
    while (true) {
      const { done, value } = await r2.read();
      if (done) break;
      s2 += dec.decode(value);
    }

    expect(s1).toBe("hi!");
    expect(s2).toBe("hi!");
  });

  test("locks the original stream after tee", async () => {
    const enc = new TextEncoder();
    const rs = new ReadableStream({
      start(controller) {
        controller.enqueue(enc.encode("x"));
        controller.close();
      },
    });

    rs.tee();

    let threw = false;
    try {
      rs.getReader();
    } catch (e) {
      threw = true;
      expect(e instanceof TypeError).toBe(true);
    }
    if (!threw) throw new Error("expected getReader to throw after tee() (locked)");
  });
});

describe("ReadableStream cancel", () => {
  const bytes = (text) => new TextEncoder().encode(text);
  const text = (chunk) => new TextDecoder().decode(chunk);
  const tick = (ms = 20) => new Promise((resolve) => setTimeout(resolve, ms));

  // What must settle fails the test when it does not, rather than hang the suite.
  function within(promise, ms = 5000) {
    let timer;
    const late = new Promise((_, reject) => {
      timer = setTimeout(() => reject(new Error("still pending")), ms);
    });
    return Promise.race([promise, late]).finally(() => clearTimeout(timer));
  }

  // A source that records how it is canceled and produces only on request.
  function recorded(extra = {}) {
    const calls = [];
    let controller;
    const source = {
      start(c) {
        controller = c;
      },
      cancel(reason) {
        calls.push({ self: this, reason });
      },
      ...extra,
    };
    const stream = new ReadableStream(source);
    return { calls, controller, source, stream };
  }

  async function rejection(promise) {
    try {
      await promise;
    } catch (error) {
      return error;
    }
    throw new Error("expected a rejection");
  }

  async function until(condition) {
    for (let i = 0; i < 500 && !condition(); i++) await tick(10);
    expect(condition()).toBe(true);
  }

  test("stream.cancel tells the source at once, with the reason", async () => {
    const { calls, source, stream } = recorded();
    const reason = { why: "enough" };
    const canceled = stream.cancel(reason);
    expect(calls.length).toBe(1);
    expect(calls[0].self === source).toBe(true);
    expect(calls[0].reason === reason).toBe(true);
    expect(await canceled).toBe(undefined);
  });

  test("reader.cancel tells the source at once, with the reason", async () => {
    const { calls, source, stream } = recorded();
    const reason = new Error("enough");
    const canceled = stream.getReader().cancel(reason);
    expect(calls.length).toBe(1);
    expect(calls[0].self === source).toBe(true);
    expect(calls[0].reason === reason).toBe(true);
    expect(await canceled).toBe(undefined);
  });

  test("the source is told once", async () => {
    const { calls, stream } = recorded();
    const reader = stream.getReader();
    await Promise.all([reader.cancel(1), reader.cancel(2)]);
    reader.releaseLock();
    await stream.cancel(3);
    await tick();
    expect(calls.map((call) => call.reason)).toEqual([1]);
  });

  test("a source without cancel can be canceled", async () => {
    await new ReadableStream({}).cancel("x");
    await new ReadableStream().getReader().cancel("x");
  });

  test("cancel waits for the source and rejects as it does", async () => {
    let finish;
    const slow = recorded({ cancel: () => new Promise((resolve) => (finish = resolve)) });
    let settled = false;
    const canceled = slow.stream.cancel().then(() => (settled = true));
    await tick();
    expect(settled).toBe(false);
    finish();
    await canceled;

    const error = new Error("cannot stop");
    const throwing = recorded({
      cancel() {
        throw error;
      },
    });
    expect((await rejection(throwing.stream.cancel())) === error).toBe(true);
    const rejecting = recorded({ cancel: () => Promise.reject(error) });
    expect((await rejection(rejecting.stream.getReader().cancel())) === error).toBe(true);
  });

  test("a read in flight ends when the reader cancels", async () => {
    const { calls, stream } = recorded();
    const reader = stream.getReader();
    const read = reader.read();
    await tick();
    await reader.cancel("stop");
    expect((await within(read)).done).toBe(true);
    expect((await reader.read()).done).toBe(true);
    expect(calls.length).toBe(1);
  });

  test("the controller takes nothing after a cancel", async () => {
    const { controller, stream } = recorded();
    const canceled = stream.cancel();
    let threw = false;
    try {
      controller.enqueue(bytes("late"));
    } catch {
      threw = true;
    }
    expect(threw).toBe(true);
    await canceled;
  });

  test("a stream that has ended does not cancel its source", async () => {
    const closed = recorded();
    closed.controller.close();
    await closed.stream.cancel();

    const read = recorded();
    read.controller.enqueue(bytes("a"));
    read.controller.close();
    const reader = read.stream.getReader();
    while (!(await reader.read()).done);
    await reader.cancel();

    const iterated = recorded();
    iterated.controller.enqueue(bytes("a"));
    iterated.controller.close();
    for await (const _ of iterated.stream);
    await iterated.stream.cancel();

    const errored = recorded();
    errored.controller.error(new Error("broken"));
    await errored.stream.cancel();

    await tick();
    for (const { calls } of [closed, read, iterated, errored]) {
      expect(calls.length).toBe(0);
    }
  });

  test("a closed source with unread chunks is still told", async () => {
    const { calls, controller, stream } = recorded();
    controller.enqueue(bytes("unread"));
    controller.close();
    await stream.cancel("no need");
    expect(calls.map((call) => call.reason)).toEqual(["no need"]);
  });

  test("a locked stream and a released reader refuse to cancel", async () => {
    const { calls, controller, stream } = recorded();
    const reader = stream.getReader();
    expect((await rejection(stream.cancel())) instanceof TypeError).toBe(true);
    reader.releaseLock();
    expect((await rejection(reader.cancel())) instanceof TypeError).toBe(true);
    expect(calls.length).toBe(0);

    controller.enqueue(bytes("still here"));
    const next = await stream.getReader().read();
    expect(new TextDecoder().decode(next.value)).toBe("still here");
  });

  test("leaving a for await loop early cancels the source", async () => {
    const { calls, controller, stream } = recorded();
    controller.enqueue(bytes("a"));
    controller.enqueue(bytes("b"));
    let seen = 0;
    for await (const _ of stream) {
      seen += 1;
      break;
    }
    expect(seen).toBe(1);
    expect(calls.length).toBe(1);
  });

  test("tee cancels the source once both branches are canceled", async () => {
    const { calls, controller, stream } = recorded();
    const [first, second] = stream.tee();
    await first.cancel();
    await tick();
    expect(calls.length).toBe(0);

    controller.enqueue(bytes("still read"));
    const reader = second.getReader();
    expect(text((await reader.read()).value)).toBe("still read");
    await reader.cancel("second");
    await until(() => calls.length === 1);
    expect(calls[0].reason).toEqual([undefined, "second"]);
  });

  test("a pipe whose writes fail cancels the source with the error", async () => {
    const error = new Error("disk full");
    const failing = () =>
      new WritableStream({
        write() {
          throw error;
        },
      });

    const piped = recorded();
    piped.controller.enqueue(bytes("x"));
    expect((await rejection(piped.stream.pipeTo(failing()))) === error).toBe(true);
    expect(piped.calls.length).toBe(1);
    expect(piped.calls[0].reason === error).toBe(true);

    const kept = recorded();
    kept.controller.enqueue(bytes("x"));
    await rejection(kept.stream.pipeTo(failing(), { preventCancel: true }));
    await tick();
    expect(kept.calls.length).toBe(0);
    kept.controller.enqueue(bytes("next"));
    const next = await kept.stream.getReader().read();
    expect(new TextDecoder().decode(next.value)).toBe("next");
  });

  // A script's sink and a native one take different paths through the pipe.
  for (const [kind, open] of [
    ["script", () => ({ writable: new WritableStream({ write() {} }) })],
    ["native", () => new CompressionStream("gzip")],
  ]) {
    test(`an aborted pipe to a ${kind} sink cancels the source with the reason`, async () => {
      const { calls, stream } = recorded();
      const abort = new AbortController();
      const transform = open();
      const piped = stream.pipeTo(transform.writable, { signal: abort.signal });
      await tick();
      const reason = new Error("stop");
      abort.abort(reason);
      expect((await rejection(piped)) === reason).toBe(true);
      expect(calls.length).toBe(1);
      expect(calls[0].reason === reason).toBe(true);
      // The output is held until here: collecting it would end the pipe first.
      expect(transform.writable === undefined).toBe(false);
    });

    test(`preventCancel keeps the source of an aborted pipe to a ${kind} sink`, async () => {
      const { calls, controller, stream } = recorded();
      const abort = new AbortController();
      const transform = open();
      const piped = stream.pipeTo(transform.writable, { signal: abort.signal, preventCancel: true });
      await tick();
      abort.abort(new Error("stop"));
      await rejection(piped);
      await tick();
      expect(transform.writable === undefined).toBe(false);
      expect(calls.length).toBe(0);
      controller.enqueue(bytes("kept"));
      const next = await stream.getReader().read();
      expect(new TextDecoder().decode(next.value)).toBe("kept");
    });
  }

  test("canceling what pipeThrough returns cancels an idle source", async () => {
    for (const transform of [new CompressionStream("gzip"), new DecompressionStream("gzip")]) {
      const { calls, stream } = recorded();
      await stream.pipeThrough(transform).cancel();
      await until(() => calls.length === 1);
    }
  });

  test("the source is told when the script keeps only what it reads from", async () => {
    // Nothing here outlives its use: the reference-counted engine frees each
    // stream as soon as the pipe or tee alone needs it.
    const reasons = [];
    const make = () =>
      new ReadableStream({
        start(controller) {
          this.controller = controller;
        },
        cancel(reason) {
          reasons.push(reason);
        },
      });
    const reader = make().getReader();
    const [first, second] = make().tee();
    const output = make().pipeThrough(new CompressionStream("gzip"));
    await tick();
    test.gc();
    await tick();

    await reader.cancel("reader");
    expect(reasons).toEqual(["reader"]);
    await first.cancel("first");
    await second.cancel("second");
    await until(() => reasons.length === 2);
    expect(reasons[1]).toEqual(["first", "second"]);
    await output.cancel("output");
    await until(() => reasons.length === 3);
    expect(reasons[2]).toBe("output");

    await make().pipeThrough(new CompressionStream("gzip")).cancel("inline");
    await until(() => reasons.length === 4);
    expect(reasons[3]).toBe("inline");
  });

  test("the reason passes through a chain of transforms", async () => {
    const { calls, stream } = recorded();
    const reason = { why: "enough" };
    await stream
      .pipeThrough(new CompressionStream("gzip"))
      .pipeThrough(new DecompressionStream("gzip"))
      .cancel(reason);
    await until(() => calls.length === 1);
    expect(calls[0].reason === reason).toBe(true);
  });

  test("releaseLock ends a read in flight and leaves the stream usable", async () => {
    const { calls, controller, stream } = recorded();
    const reader = stream.getReader();
    const read = rejection(reader.read());
    await tick();
    reader.releaseLock();
    expect((await within(read)) instanceof TypeError).toBe(true);

    const next = stream.getReader();
    controller.enqueue(bytes("kept"));
    expect(text((await within(next.read())).value)).toBe("kept");
    const late = rejection(next.read());
    await tick();
    next.releaseLock();
    await stream.cancel("timeout");
    await within(late);
    expect(calls.map((call) => call.reason)).toEqual(["timeout"]);
  });

  test("reads in flight get the chunks in turn", async () => {
    const { controller, stream } = recorded();
    const reader = stream.getReader();
    const reads = Promise.all([reader.read(), reader.read(), reader.read()]);
    await tick();
    controller.enqueue(bytes("a"));
    controller.enqueue(bytes("b"));
    controller.close();
    const results = await within(reads);
    expect(results.map(({ done, value }) => (done ? "end" : text(value)))).toEqual([
      "a",
      "b",
      "end",
    ]);
  });

  test("locked tells whether the stream has a reader", async () => {
    const { controller, stream } = recorded();
    expect(stream.locked).toBe(false);
    const reader = stream.getReader();
    expect(stream.locked).toBe(true);
    reader.releaseLock();
    expect(stream.locked).toBe(false);

    controller.enqueue(bytes("a"));
    controller.close();
    for await (const _ of stream);
    expect(stream.locked).toBe(false);
    expect((await stream.getReader().read()).done).toBe(true);
    expect(stream.locked).toBe(true);

    const canceled = recorded().stream;
    await canceled.cancel();
    expect(canceled.locked).toBe(false);
    expect((await canceled.getReader().read()).done).toBe(true);
  });

  test("a stream that ended or failed says so to each reader", async () => {
    const failed = recorded();
    failed.controller.error(new Error("broken"));
    await rejection(
      (async () => {
        for await (const _ of failed.stream);
      })(),
    );
    const reader = failed.stream.getReader();
    expect((await rejection(within(reader.read()))) instanceof Error).toBe(true);
    reader.releaseLock();
    await rejection(within(failed.stream.pipeTo(new WritableStream({ write() {} }))));

    const canceled = recorded().stream;
    await canceled.cancel();
    const [first, second] = canceled.tee();
    expect((await within(first.getReader().read())).done).toBe(true);
    expect((await within(second.getReader().read())).done).toBe(true);
    expect(canceled.locked).toBe(true);
  });

  test("a source may use its stream from inside cancel", async () => {
    let controller;
    let reader;
    const errors = [];
    const attempt = (run) => {
      try {
        run();
      } catch (error) {
        errors.push(error);
      }
    };
    let calls = 0;
    const stream = new ReadableStream({
      start(c) {
        controller = c;
      },
      async cancel() {
        calls += 1;
        attempt(() => controller.enqueue(bytes("late")));
        attempt(() => controller.close());
        await reader.cancel("again");
      },
    });
    reader = stream.getReader();
    await within(reader.cancel("once"));
    expect(calls).toBe(1);
    expect(errors.length).toBe(1);
  });

  test("a for await loop left by throw or return cancels, and passes on a failure", async () => {
    const thrown = recorded();
    thrown.controller.enqueue(bytes("a"));
    const error = new Error("mine");
    const caught = await rejection(
      (async () => {
        for await (const _ of thrown.stream) throw error;
      })(),
    );
    expect(caught === error).toBe(true);
    expect(thrown.calls.length).toBe(1);

    const returned = recorded();
    returned.controller.enqueue(bytes("a"));
    await (async () => {
      for await (const _ of returned.stream) return;
    })();
    expect(returned.calls.length).toBe(1);

    const failing = recorded({ cancel: () => Promise.reject(error) });
    failing.controller.enqueue(bytes("a"));
    const failure = await rejection(
      (async () => {
        for await (const _ of failing.stream) break;
      })(),
    );
    expect(failure === error).toBe(true);
  });

  test("a signal that is aborted before the pipe starts stops both ends", async () => {
    const reason = new Error("stop");
    for (const early of [true, false]) {
      const { calls, stream } = recorded();
      const abort = new AbortController();
      let aborted = 0;
      const sink = new WritableStream({ write() {}, abort: () => (aborted += 1) });
      if (early) abort.abort(reason);
      const piped = rejection(stream.pipeTo(sink, { signal: abort.signal }));
      abort.abort(reason);
      expect((await within(piped)) === reason).toBe(true);
      expect(calls.map((call) => call.reason === reason)).toEqual([true]);
      expect(aborted).toBe(1);

      const through = recorded();
      const signal = AbortSignal.abort(reason);
      through.stream.pipeThrough(new CompressionStream("gzip"), { signal });
      await until(() => through.calls.length === 1);
      expect(through.calls[0].reason === reason).toBe(true);
    }
  });

  test("an abort is heard while a native sink is full", async () => {
    const { calls, controller, stream } = recorded();
    const transform = new CompressionStream("gzip");
    // A chunk longer than gzip's window that does not compress, so that the
    // unread output backs up.
    const chunk = new Uint8Array(65536);
    for (let i = 0, seed = 1; i < chunk.length; i++) {
      seed = (Math.imul(seed, 1103515245) + 12345) | 0;
      chunk[i] = seed >>> 16;
    }
    for (let i = 0; i < 100; i++) controller.enqueue(chunk);
    const abort = new AbortController();
    const piped = rejection(stream.pipeTo(transform.writable, { signal: abort.signal }));
    await tick(200);
    const reason = new Error("stop");
    abort.abort(reason);
    expect((await within(piped)) === reason).toBe(true);
    expect(calls.map((call) => call.reason === reason)).toEqual([true]);
  });

  test("a pipe that cannot start leaves both ends as they were", async () => {
    const { calls, controller, stream } = recorded();
    const busy = new WritableStream({ write() {} });
    const writer = busy.getWriter();
    expect((await rejection(stream.pipeTo(busy))) instanceof TypeError).toBe(true);
    const free = new WritableStream({ write() {} });
    await rejection(stream.pipeTo(free, { signal: {} }));

    const transform = new CompressionStream("gzip");
    const held = transform.writable.getWriter();
    expect(() => stream.pipeThrough(transform)).toThrow(TypeError);
    await held.releaseLock();
    await writer.releaseLock();
    await tick();
    expect(calls.length).toBe(0);
    expect(stream.locked).toBe(false);
    await free.getWriter().releaseLock();

    controller.enqueue(bytes("still here"));
    expect(text((await stream.getReader().read()).value)).toBe("still here");
  });

  test("a source whose cancel never settles does not hold up the sink", async () => {
    const { stream } = recorded({ cancel: () => new Promise(() => {}) });
    let aborted = false;
    const sink = new WritableStream({ write() {}, abort: () => (aborted = true) });
    const abort = new AbortController();
    stream.pipeTo(sink, { signal: abort.signal }).catch(() => {});
    await tick();
    abort.abort("stop");
    await until(() => aborted);
  });

  test("a failed source or a failed close rejects the pipe and frees both ends", async () => {
    const broken = recorded();
    const sink = new WritableStream({ write() {} });
    const piped = rejection(broken.stream.pipeTo(sink));
    broken.controller.error(new Error("broken"));
    expect((await within(piped)) instanceof Error).toBe(true);
    expect(broken.calls.length).toBe(0);
    expect(broken.stream.locked).toBe(false);
    await sink.getWriter().releaseLock();

    const error = new Error("no close");
    const closing = recorded();
    closing.controller.close();
    const failing = new WritableStream({
      write() {},
      close() {
        throw error;
      },
    });
    expect((await rejection(closing.stream.pipeTo(failing))) === error).toBe(true);
  });

  test("preventClose keeps a native sink open", async () => {
    const { controller, stream } = recorded();
    const transform = new CompressionStream("gzip");
    controller.enqueue(bytes("one "));
    controller.close();
    await stream.pipeTo(transform.writable, { preventClose: true });
    const writer = transform.writable.getWriter();
    await writer.write(bytes("two"));
    await writer.close();
    let whole = "";
    for await (const chunk of transform.readable.pipeThrough(new DecompressionStream("gzip"))) {
      whole += text(chunk);
    }
    expect(whole).toBe("one two");
  });
});

describe("ReadableStream pull", () => {
  const bytes = (text) => new TextEncoder().encode(text);
  const text = (chunk) => new TextDecoder().decode(chunk);
  const tick = (ms = 20) => new Promise((resolve) => setTimeout(resolve, ms));

  // What must settle fails the test when it does not, rather than hang the suite.
  function within(promise, ms = 5000) {
    let timer;
    const late = new Promise((_, reject) => {
      timer = setTimeout(() => reject(new Error("still pending")), ms);
    });
    return Promise.race([promise, late]).finally(() => clearTimeout(timer));
  }

  // Gives "0", "1", ... one for each pull, `count` of them.
  function counting(count = Infinity, strategy) {
    const source = {
      pulls: 0,
      pull(controller) {
        controller.enqueue(bytes(String(this.pulls++)));
        if (this.pulls === count) controller.close();
      },
    };
    return { source, stream: new ReadableStream(source, strategy) };
  }

  async function rejection(promise) {
    let error;
    try {
      await within(promise);
    } catch (caught) {
      error = caught;
    }
    if (error === undefined) throw new Error("expected a rejection");
    if (error.message === "still pending") throw error;
    return error;
  }

  test("a source with only pull is read to its end", async () => {
    const seen = [];
    for await (const chunk of counting(40).stream) seen.push(text(chunk));
    expect(seen).toEqual(Array.from({ length: 40 }, (_, i) => String(i)));
  });

  test("pull keeps one chunk ready and waits for it to be read", async () => {
    const { source, stream } = counting();
    await tick();
    expect(source.pulls).toBe(1);
    const reader = stream.getReader();
    expect(text((await reader.read()).value)).toBe("0");
    await tick();
    expect(source.pulls).toBe(2);
    expect(text((await reader.read()).value)).toBe("1");
    expect(text((await reader.read()).value)).toBe("2");
    await tick();
    expect(source.pulls).toBe(4);
    await reader.cancel();
    await tick();
    expect(source.pulls).toBe(4);
  });

  test("pull is called on its source, with the controller start got", async () => {
    let started;
    let self;
    let same;
    const source = {
      start(controller) {
        started = controller;
      },
      pull(controller) {
        self = this;
        same = controller === started;
        controller.close();
      },
    };
    expect((await within(new ReadableStream(source).getReader().read())).done).toBe(true);
    expect(self === source).toBe(true);
    expect(same).toBe(true);
  });

  test("pull waits for start, and for the last pull", async () => {
    const log = [];
    let running = 0;
    const stream = new ReadableStream(
      {
        async start() {
          await tick();
          log.push("started");
        },
        async pull(controller) {
          log.push(++running);
          await tick(5);
          controller.enqueue(bytes("x"));
          running--;
        },
      },
      { highWaterMark: 3 },
    );
    const reader = stream.getReader();
    for (let i = 0; i < 3; i++) await within(reader.read());
    await reader.cancel();
    expect(log[0]).toBe("started");
    expect(log.slice(1).every((entry) => entry === 1)).toBe(true);
  });

  test("a pull that brings nothing is not repeated until something happens", async () => {
    let pulls = 0;
    let controller;
    const stream = new ReadableStream({
      start(c) {
        controller = c;
      },
      pull() {
        pulls++;
      },
    });
    await tick();
    expect(pulls).toBe(1);
    const reader = stream.getReader();
    const read = reader.read();
    await tick();
    expect(pulls).toBe(2);
    controller.enqueue(bytes("late"));
    expect(text((await within(read)).value)).toBe("late");
    await tick();
    expect(pulls).toBe(3);
    await reader.cancel();
  });

  test("a chunk that comes before its pull has settled leads to the next pull", async () => {
    let pulls = 0;
    const stream = new ReadableStream(
      {
        async pull(controller) {
          pulls++;
          controller.enqueue(bytes("x"));
          await tick(5);
        },
      },
      { highWaterMark: 3 },
    );
    // Nobody reads, so nothing else asks for more.
    for (let i = 0; i < 250 && pulls < 3; i++) await tick();
    await tick();
    expect(pulls).toBe(3);
    await stream.cancel();
  });

  test("a stream that is closed or canceled is not pulled", async () => {
    const { source, stream } = counting(2, { highWaterMark: 5 });
    await tick();
    expect(source.pulls).toBe(2);
    let all = "";
    for await (const chunk of stream) all += text(chunk);
    await tick();
    expect(all).toBe("01");
    expect(source.pulls).toBe(2);

    let pulls = 0;
    let started;
    const branches = new ReadableStream({
      start: () => new Promise((resolve) => (started = resolve)),
      pull() {
        pulls++;
      },
      cancel: () => new Promise(() => {}),
    }).tee();
    for (const branch of branches) branch.cancel();
    await tick();
    started();
    await tick();
    expect(pulls).toBe(0);
  });

  test("a pull that fails is the stream's error", async () => {
    const throwing = new ReadableStream({
      pull() {
        throw new Error("no more");
      },
    });
    expect((await rejection(throwing.getReader().read())).message.includes("no more")).toBe(true);

    let pulls = 0;
    const rejecting = new ReadableStream({
      async pull(controller) {
        if (pulls++) throw new Error("no more");
        controller.enqueue(bytes("a"));
      },
    });
    const reader = rejecting.getReader();
    expect(text((await within(reader.read())).value)).toBe("a");
    expect((await rejection(reader.read())).message.includes("no more")).toBe(true);
    await tick();
    expect(pulls).toBe(2);
  });

  test("a thenable that cannot be waited for is the stream's error", async () => {
    const broken = {
      then() {
        throw new Error("no then");
      },
    };
    for (const source of [{ pull: () => broken }, { start: () => broken, pull() {} }]) {
      const reader = new ReadableStream(source).getReader();
      expect((await rejection(reader.read())).message.includes("no then")).toBe(true);
    }
    // One that settles first and throws then has settled.
    let pulls = 0;
    const settled = {
      then(resolve) {
        resolve();
        throw new Error("too late");
      },
    };
    const stream = new ReadableStream({
      pull(controller) {
        if (pulls++ < 3) controller.enqueue(bytes("x"));
        else controller.close();
        return settled;
      },
    });
    let all = "";
    const reader = stream.getReader();
    for (let next; !(next = await within(reader.read())).done; ) all += text(next.value);
    expect(all).toBe("xxx");
  });

  test("an async start that fails is the stream's error", async () => {
    let pulled = false;
    const stream = new ReadableStream({
      async start(controller) {
        controller.enqueue(bytes("a"));
        await tick();
        throw new Error("cannot start");
      },
      pull() {
        pulled = true;
      },
    });
    const reader = stream.getReader();
    expect(text((await within(reader.read())).value)).toBe("a");
    expect((await rejection(reader.read())).message.includes("cannot start")).toBe(true);
    expect(pulled).toBe(false);
  });

  test("highWaterMark says how much to keep ready", async () => {
    const three = counting(Infinity, { highWaterMark: 3 });
    const none = counting(Infinity, { highWaterMark: 0 });
    const measured = counting(Infinity, {
      highWaterMark: 5,
      size: (chunk) => chunk.byteLength * 2,
    });
    await tick();
    expect(three.source.pulls).toBe(3);
    expect(none.source.pulls).toBe(0);
    expect(measured.source.pulls).toBe(3);
    const reader = none.stream.getReader();
    expect(text((await within(reader.read())).value)).toBe("0");
    await tick();
    expect(none.source.pulls).toBe(1);
    const other = measured.stream.getReader();
    await other.read();
    await tick();
    expect(measured.source.pulls).toBe(4);
    await other.cancel();
  });

  test("a stream that keeps nothing ready is pulled by whoever reads it", async () => {
    const collect = async (stream) => {
      let all = "";
      for await (const chunk of stream) all += text(chunk);
      return all;
    };
    const lazy = () => counting(3, { highWaterMark: 0 }).stream;
    expect(await within(collect(lazy()))).toBe("012");
    expect(await within(Promise.all(lazy().tee().map(collect)))).toEqual(["012", "012"]);
  });

  test("desiredSize is the room left", async () => {
    let controller;
    const start = (c) => (controller = c);
    const stream = new ReadableStream({ start }, { highWaterMark: 2 });
    expect(controller.desiredSize).toBe(2);
    for (const left of [1, 0, -1]) {
      controller.enqueue(bytes("x"));
      expect(controller.desiredSize).toBe(left);
    }
    const reader = stream.getReader();
    await reader.read();
    await tick();
    expect(controller.desiredSize).toBe(0);
    controller.close();
    await reader.read();
    await reader.read();
    await tick();
    expect(controller.desiredSize).toBe(0);

    new ReadableStream({ start }, { highWaterMark: 10, size: (chunk) => chunk.byteLength });
    controller.enqueue(bytes("four"));
    expect(controller.desiredSize).toBe(6);
    controller.error(new Error("x"));
    expect(controller.desiredSize).toBe(null);
  });

  test("a strategy that makes no sense is refused", async () => {
    for (const highWaterMark of [-1, NaN]) {
      let error;
      try {
        new ReadableStream({}, { highWaterMark });
      } catch (caught) {
        error = caught;
      }
      expect(error instanceof RangeError).toBe(true);
    }
    let controller;
    const stream = new ReadableStream({ start: (c) => (controller = c) }, { size: () => -1 });
    let error;
    try {
      controller.enqueue(bytes("x"));
    } catch (caught) {
      error = caught;
    }
    expect(error instanceof RangeError).toBe(true);
    await rejection(stream.getReader().read());
  });

  test("pipes and tees pull", async () => {
    const chunks = [];
    const sink = new WritableStream({
      write(chunk) {
        chunks.push(text(chunk));
      },
    });
    await within(counting(5).stream.pipeTo(sink));
    expect(chunks.join("")).toBe("01234");

    const collect = async (stream) => {
      let all = "";
      for await (const chunk of stream) all += text(chunk);
      return all;
    };
    const branches = counting(5).stream.tee();
    expect(await within(Promise.all(branches.map(collect)))).toEqual(["01234", "01234"]);
  });

  test("a source stops being pulled when the stream is canceled", async () => {
    let canceled = 0;
    let pulls = 0;
    const stream = new ReadableStream({
      async pull(controller) {
        pulls++;
        await tick(5);
        controller.enqueue(bytes("x"));
      },
      cancel() {
        canceled++;
      },
    });
    for await (const _ of stream) if (pulls > 2) break;
    const before = pulls;
    await tick(50);
    expect(pulls).toBe(before);
    expect(canceled).toBe(1);
  });
});
