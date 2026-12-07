describe("SSE", () => {
  test("does not expose SSE on globalThis", () => {
    assert.equal(typeof SSE, "undefined");
    assert.equal(globalThis.SSE, undefined);
    assert.equal(typeof Rong.SSE, "function");
  });

  test("should receive events via for-await-of", async () => {
    const url = TEST_SERVER_URL + "/sse/basic";
    const sse = new Rong.SSE(url);

    const events = [];
    for await (const event of sse) {
      events.push(event);
      if (events.length === 2) break;
    }

    assert.equal(events.length, 2);
    assert.equal(events[0].type, "message");
    assert.equal(events[0].data, "hello");
    assert.equal(events[0].id, "1");
    assert.equal(events[1].data, "world");
    assert.equal(events[1].id, "2");
  });

  test("should reconnect transparently across iterations", async () => {
    const url = TEST_SERVER_URL + "/sse/reconnect";
    const sse = new Rong.SSE(url, {
      reconnect: {
        enabled: true,
        baseDelayMs: 10,
        maxDelayMs: 100,
      },
    });

    const ids = [];
    const payloads = [];

    for await (const event of sse) {
      ids.push(event.id);
      payloads.push(event.data);
      if (event.id === "2") break;
    }

    assert.equal(ids.length >= 2, true);
    assert.equal(ids[0], "1");
    assert.equal(payloads[0], "first");
    assert.equal(ids.includes("2"), true);
  });

  test("should expose url property", () => {
    const url = TEST_SERVER_URL + "/sse/basic";
    const sse = new Rong.SSE(url);
    assert.equal(sse.url, url);
    sse.close();
  });

  test("should provide origin in event objects", async () => {
    const url = TEST_SERVER_URL + "/sse/basic";
    const sse = new Rong.SSE(url);

    for await (const event of sse) {
      assert.equal(typeof event.origin, "string");
      assert.equal(event.origin.length > 0, true);
      assert.equal(event.origin.startsWith("http://"), true);
      break;
    }
  });

  test("should throw on connection error", async () => {
    const url = TEST_SERVER_URL + "/sse/not-event-stream";
    const sse = new Rong.SSE(url, { reconnect: { enabled: false } });

    let threw = false;
    try {
      for await (const event of sse) {
        // should not reach here
      }
    } catch (e) {
      threw = true;
      assert.equal(e.message.includes("content-type") || e.message.includes("status"), true);
    }

    assert.equal(threw, true);
  });

  test("should stop receiving after break", async () => {
    const url = TEST_SERVER_URL + "/sse/many";
    const sse = new Rong.SSE(url, { reconnect: { enabled: false } });

    const events = [];
    for await (const event of sse) {
      events.push(event);
      if (events.length === 2) break;
    }

    assert.equal(events.length, 2);
  });

  test("should stop receiving after close()", async () => {
    const url = TEST_SERVER_URL + "/sse/many";
    const sse = new Rong.SSE(url, { reconnect: { enabled: false } });

    const events = [];
    for await (const event of sse) {
      events.push(event);
      if (events.length === 2) {
        sse.close();
      }
    }

    // close() signals the transport to stop, but already-buffered events
    // may still be yielded before the channel drains.
    assert.equal(events.length >= 2, true);
    assert.equal(events.length <= 5, true);
  });

  test("should deliver custom event types", async () => {
    const url = TEST_SERVER_URL + "/sse/custom";
    const sse = new Rong.SSE(url, { reconnect: { enabled: false } });

    const statusEvents = [];
    const progressEvents = [];
    const messageEvents = [];

    for await (const event of sse) {
      if (event.type === "status") statusEvents.push(event);
      else if (event.type === "progress") progressEvents.push(event);
      else if (event.type === "message") {
        messageEvents.push(event);
        break;
      }
    }

    assert.equal(statusEvents.length, 1);
    assert.equal(statusEvents[0].type, "status");
    assert.equal(statusEvents[0].data, "connected");

    assert.equal(progressEvents.length, 1);
    assert.equal(progressEvents[0].type, "progress");
    assert.equal(progressEvents[0].data, "50%");

    assert.equal(messageEvents.length, 1);
    assert.equal(messageEvents[0].data, "default message");
    assert.equal(messageEvents[0].id, "3");
  });

  test("should deliver small events before stream end", async () => {
    const url = TEST_SERVER_URL + "/sse/live-small";
    const sse = new Rong.SSE(url, { reconnect: { enabled: false } });
    const startedAt = Date.now();

    for await (const event of sse) {
      const elapsed = Date.now() - startedAt;
      assert.equal(event.data, "live-small");
      assert.equal(elapsed < 600, true, `message arrived too late: ${elapsed}ms`);
      break;
    }
  });

  const delay = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
  const hits = async (name) =>
    Number(await (await fetch(`${TEST_SERVER_URL}/sse/hits?${name}`)).text());

  // Iterates to the end; returns the events and the error that ended it, if any.
  async function drain(sse, limit = 100) {
    const events = [];
    try {
      for await (const event of sse) {
        events.push(event);
        if (events.length >= limit) break;
      }
    } catch (error) {
      return { events, error };
    }
    return { events, error: null };
  }

  test("sends method and string body; caller headers override defaults", async () => {
    const sse = new Rong.SSE(TEST_SERVER_URL + "/sse/echo", {
      method: "POST",
      body: '{"q":1}',
      headers: {
        accept: "application/x-ndjson, text/event-stream",
        "Cache-Control": "max-age=0",
        "x-test": "1",
      },
      reconnect: { enabled: false },
    });
    const { events, error } = await drain(sse);
    assert.equal(error, null);
    assert.equal(events.length, 1);
    const echo = JSON.parse(events[0].data);
    assert.equal(echo.method, "POST");
    assert.equal(echo.body, '{"q":1}');
    assert.equal(echo.accept, "application/x-ndjson, text/event-stream");
    assert.equal(echo.cacheControl, "max-age=0");
    assert.equal(echo.xTest, "1");
  });

  test("defaults to GET with Accept: text/event-stream and no body", async () => {
    const sse = new Rong.SSE(TEST_SERVER_URL + "/sse/echo", { reconnect: { enabled: false } });
    const { events } = await drain(sse);
    const echo = JSON.parse(events[0].data);
    assert.equal(echo.method, "GET");
    assert.equal(echo.body, "");
    assert.equal(echo.accept, "text/event-stream");
    assert.equal(echo.cacheControl, "no-cache");
  });

  test("sends Uint8Array and ArrayBuffer bodies", async () => {
    const bytes = new TextEncoder().encode("bytes-body");
    for (const body of [bytes, bytes.buffer]) {
      const sse = new Rong.SSE(TEST_SERVER_URL + "/sse/echo", {
        method: "PUT",
        body,
        reconnect: { enabled: false },
      });
      const { events } = await drain(sse);
      const echo = JSON.parse(events[0].data);
      assert.equal(echo.method, "PUT");
      assert.equal(echo.body, "bytes-body");
    }
  });

  test("rejects an invalid method or body type", () => {
    let error = null;
    try {
      new Rong.SSE(TEST_SERVER_URL + "/sse/echo", { method: "BAD METHOD" });
    } catch (e) {
      error = e;
    }
    assert.equal(error instanceof TypeError, true);

    error = null;
    try {
      new Rong.SSE(TEST_SERVER_URL + "/sse/echo", { method: "POST", body: 42 });
    } catch (e) {
      error = e;
    }
    assert.equal(error instanceof TypeError, true);
  });

  test("an error status fails at once with status, headers and capped body", async () => {
    const before = await hits("status");
    const sse = new Rong.SSE(TEST_SERVER_URL + "/sse/status", {
      reconnect: { enabled: true, baseDelayMs: 10, maxDelayMs: 20 },
    });
    const { events, error } = await drain(sse);
    assert.equal(events.length, 0);
    assert.equal(error.code, "E_NETWORK");
    assert.equal(error.reason, "http_status");
    assert.equal(error.data.status, 503);
    assert.equal(error.data.statusText, "Service Unavailable");
    assert.equal(error.data.headers["x-why"], "busy");
    assert.equal(error.data.headers["content-type"], "text/plain");
    assert.equal(error.data.body.length, 64 * 1024);
    assert.equal(error.data.bodyTruncated, true);
    await delay(150);
    assert.equal((await hits("status")) - before, 1);
  });

  test("a wrong content-type fails at once with the response", async () => {
    const before = await hits("not-event-stream");
    const sse = new Rong.SSE(TEST_SERVER_URL + "/sse/not-event-stream", {
      reconnect: { enabled: true, baseDelayMs: 10, maxDelayMs: 20 },
    });
    const { error } = await drain(sse);
    assert.equal(error.code, "E_NETWORK");
    assert.equal(error.reason, "content_type");
    assert.equal(error.data.status, 200);
    assert.equal(error.data.body, "not an event stream");
    assert.equal(error.data.bodyTruncated, false);
    await delay(150);
    assert.equal((await hits("not-event-stream")) - before, 1);
  });

  test("a 204 ends the stream without retrying", async () => {
    const before = await hits("no-content");
    const sse = new Rong.SSE(TEST_SERVER_URL + "/sse/no-content", {
      reconnect: { enabled: true, baseDelayMs: 10, maxDelayMs: 20 },
    });
    const { events, error } = await drain(sse);
    assert.equal(error, null);
    assert.equal(events.length, 0);
    await delay(150);
    assert.equal((await hits("no-content")) - before, 1);
  });

  test("a failed connection retries, then fails as connection_failed", async () => {
    const startedAt = Date.now();
    const sse = new Rong.SSE(CLOSED_SERVER_URL + "/events", {
      reconnect: { enabled: true, maxRetries: 2, baseDelayMs: 100, maxDelayMs: 1000 },
    });
    const { error } = await drain(sse);
    assert.equal(error.code, "E_NETWORK");
    assert.equal(error.reason, "connection_failed");
    assert.equal(error.data, undefined);
    // Two retries: 100 ms, then 200 ms.
    assert.equal(Date.now() - startedAt >= 280, true);
  });

  test("dropped streams reconnect with Last-Event-ID; the retry count resets on open", async () => {
    // maxRetries 1 allows one retry before each open, so four streams are
    // reached only if every open resets the count.
    const sse = new Rong.SSE(TEST_SERVER_URL + "/sse/drop-after-event", {
      reconnect: { enabled: true, maxRetries: 1, baseDelayMs: 10, maxDelayMs: 20 },
    });
    const { events, error } = await drain(sse, 4);
    assert.equal(error, null);
    assert.equal(events.map((e) => e.id).join(","), "1,2,3,4");
    // Each stream echoes the Last-Event-ID it was opened with.
    assert.equal(events.map((e) => e.data).join(","), ",1,2,3");
  });

  test("a dropped stream without reconnect fails as stream_failed", async () => {
    const sse = new Rong.SSE(TEST_SERVER_URL + "/sse/drop-after-event", {
      reconnect: { enabled: false },
    });
    const { events, error } = await drain(sse);
    assert.equal(events.length, 1);
    assert.equal(error.code, "E_NETWORK");
    assert.equal(error.reason, "stream_failed");
  });

  test("a clean close ends iteration when reconnect is off", async () => {
    const sse = new Rong.SSE(TEST_SERVER_URL + "/sse/basic", { reconnect: { enabled: false } });
    const { events, error } = await drain(sse);
    assert.equal(error, null);
    assert.equal(events.map((e) => e.data).join(","), "hello,world");
  });

  test("the server's retry field sets the next delay", async () => {
    const sse = new Rong.SSE(TEST_SERVER_URL + "/sse/retry-control", {
      reconnect: { enabled: true, baseDelayMs: 3000, maxDelayMs: 5000 },
    });
    const times = [];
    for await (const event of sse) {
      times.push(Date.now());
      if (event.id === "2") break;
    }
    // retry: 250 beats the 3000 ms base delay.
    assert.equal(times[1] - times[0] < 2000, true, `gap ${times[1] - times[0]}ms`);
  });

  test("the server's retry field is clamped to maxDelayMs", async () => {
    const sse = new Rong.SSE(TEST_SERVER_URL + "/sse/retry-big", {
      reconnect: { enabled: true, baseDelayMs: 10, maxDelayMs: 300 },
    });
    const times = [];
    for await (const event of sse) {
      times.push(Date.now());
      if (event.id === "2") break;
    }
    const gap = times[1] - times[0];
    assert.equal(gap >= 250 && gap < 3000, true, `gap ${gap}ms`);
  });

  test("heartbeats keep an idle stream; silence reconnects with Last-Event-ID", async () => {
    const before = await hits("heartbeat");
    const sse = new Rong.SSE(TEST_SERVER_URL + "/sse/heartbeat", {
      idleTimeoutMs: 150,
      // The head arrives at once; the 300 ms of comments outlast this.
      requestTimeoutMs: 100,
      reconnect: { enabled: true, baseDelayMs: 10, maxDelayMs: 20 },
    });
    const data = [];
    for await (const event of sse) {
      data.push(event.data);
      if (event.data === "a") assert.equal((await hits("heartbeat")) - before, 1);
      if (event.data === "b") break;
    }
    // "b" is only sent to a reconnect carrying Last-Event-ID: 1.
    assert.equal(data.join(","), "a,b");
  });

  test("idle timeout without reconnect throws a timeout error", async () => {
    const sse = new Rong.SSE(TEST_SERVER_URL + "/sse/heartbeat", {
      idleTimeoutMs: 150,
      reconnect: { enabled: false },
    });
    const { events, error } = await drain(sse);
    assert.equal(events.map((e) => e.data).join(","), "a");
    assert.equal(error.code, "E_TIMEOUT");
    assert.equal(error.reason, "idle_timeout");
  });

  test("request timeout throws a timeout error", async () => {
    const sse = new Rong.SSE(TEST_SERVER_URL + "/sse/stall", {
      requestTimeoutMs: 100,
      reconnect: { enabled: false },
    });
    const { error } = await drain(sse);
    assert.equal(error.code, "E_TIMEOUT");
    assert.equal(error.reason, "request_timeout");
  });

  test("leaving for-await early closes the connection", async () => {
    const sse = new Rong.SSE(TEST_SERVER_URL + "/sse/endless");
    let count = 0;
    for await (const event of sse) {
      if (++count === 1) assert.equal(await hits("endless-open"), 1);
      if (count === 3) break;
    }
    let open = await hits("endless-open");
    for (let i = 0; i < 100 && open !== 0; i++) {
      await delay(20);
      open = await hits("endless-open");
    }
    assert.equal(open, 0);
  });

  test("throwing inside for-await closes the connection", async () => {
    const sse = new Rong.SSE(TEST_SERVER_URL + "/sse/endless");
    let thrown = null;
    try {
      for await (const event of sse) {
        throw new Error("stop");
      }
    } catch (e) {
      thrown = e;
    }
    assert.equal(thrown.message, "stop");
    let open = await hits("endless-open");
    for (let i = 0; i < 100 && open !== 0; i++) {
      await delay(20);
      open = await hits("endless-open");
    }
    assert.equal(open, 0);
  });
});
