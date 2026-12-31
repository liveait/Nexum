import assert from "node:assert/strict";
import test from "node:test";
import { addDownload, addDownloads, addFtpDownload, invokeTaskCommand } from "../src/taskCommands.ts";
import { taskDisplayName } from "../src/taskPresentation.ts";

test("adding a download lets the backend choose its ID and destination before queueing", async () => {
  const calls = [];
  const invoke = async (command, args) => {
    calls.push({ command, args });
    if (command === "task_create") return { id: "backend-id", destination: "/tmp/a (1).zip" };
    return true;
  };

  const result = await addDownload(invoke, "https://example.com/a.zip", "a.zip", "/tmp");
  assert.deepEqual(result, { id: "backend-id", destination: "/tmp/a (1).zip", queued: true });
  assert.deepEqual(calls, [
    { command: "task_create", args: { source: "https://example.com/a.zip", filename: "a.zip", directory: "/tmp" } },
    { command: "task_queue", args: { taskId: "backend-id" } },
  ]);
});

test("queue failure keeps the backend ID available without creating a second task", async () => {
  const calls = [];
  const failure = new Error("queue unavailable");
  const result = await addDownload(async (command, args) => {
    calls.push({ command, args });
    if (command === "task_queue") throw failure;
    return { id: "created-id", destination: "/tmp/a.zip" };
  }, "https://example.com/a.zip", "a.zip", "/tmp");

  assert.equal(result.queued, false);
  assert.equal(result.id, "created-id");
  assert.equal(result.error, failure);
  assert.deepEqual(calls.map(({ command }) => command), ["task_create", "task_queue"]);
  assert.equal(calls[1].args.taskId, "created-id");
});

test("retrying a created download only queues its original ID and preserves its allocated path", async () => {
  const calls = [];
  const result = await addDownload(async (command, args) => {
    calls.push({ command, args });
    if (command === "task_create") return { id: "duplicate-id", destination: "/tmp/a (2).zip" };
    return true;
  }, "https://example.com/a.zip", "a.zip", "/tmp", {
    created: { id: "created-id", destination: "/tmp/a (1).zip" },
  });
  assert.deepEqual(result, { id: "created-id", destination: "/tmp/a (1).zip", queued: true });
  assert.deepEqual(calls, [{ command: "task_queue", args: { taskId: "created-id" } }]);
});

test("a context invalidated while creation is pending cannot queue on the next connection", async () => {
  const calls = [];
  let current = true;
  await assert.rejects(addDownload(async (command, args) => {
    calls.push({ command, args });
    current = false;
    return { id: "old-context-id" };
  }, "https://example.com/a.zip", "a.zip", "/tmp", { isCurrent: () => current }), /connection changed/i);
  assert.deepEqual(calls.map(({ command }) => command), ["task_create"]);
});

test("queue refusal remains retryable instead of reporting a queued download", async () => {
  const result = await addDownload(async (command) => command === "task_create" ? { id: "created-id" } : false,
    "https://example.com/a.zip", "a.zip", "/tmp");
  assert.equal(result.queued, false);
  assert.equal(result.id, "created-id");
});

test("FTP create sends typed auth once and retries only queue with the created ID", async () => {
  const calls = [];
  let created = null;
  let queueAttempts = 0;
  const invoke = async (command, args) => {
    calls.push({ command, args });
    if (command === "task_create_ftp") return { id: "ftp-created", destination: "/downloads/file.zip" };
    return ++queueAttempts === 2;
  };
  const request = {
    sourceUrl: "ftp://mirror.example.org/pub/file.zip",
    filename: "file.zip",
    directory: "/downloads",
    pathMode: "login_relative",
    username: "mirror-user",
    password: "mirror-pass",
  };
  const first = await addFtpDownload(invoke, request, { onCreated: (value) => { created = value; } });
  assert.equal(first.queued, false);
  const retryRequest = { ...request };
  delete retryRequest.username;
  delete retryRequest.password;
  const second = await addFtpDownload(invoke, retryRequest, { created });
  assert.equal(second.queued, true);
  assert.equal(calls[0].command, "task_create_ftp");
  assert.deepEqual(calls[0].args, request);
  assert.deepEqual(calls.slice(1).map(({ command, args }) => ({ command, args })), [
    { command: "task_queue", args: { taskId: "ftp-created" } },
    { command: "task_queue", args: { taskId: "ftp-created" } },
  ]);
});

test("creation is retained before the first queue attempt and survives repeated queue failures", async () => {
  let created = null;
  const calls = [];
  let queueAttempts = 0;
  const invoke = async (command, args) => {
    calls.push({ command, args });
    if (command === "task_create") return { id: "created-once", destination: "/tmp/a (1).zip" };
    assert.equal(created?.id, "created-once");
    if (++queueAttempts < 3) throw new Error("temporarily unavailable");
    return true;
  };
  for (let attempt = 0; attempt < 3; attempt += 1) {
    const result = await addDownload(invoke, "https://example.com/a.zip", "a.zip", "/tmp", {
      created,
      onCreated: (value) => { created = value; },
    });
    assert.equal(result.queued, attempt === 2);
    assert.equal(result.id, "created-once");
  }
  assert.deepEqual(calls.map(({ command }) => command), ["task_create", "task_queue", "task_queue", "task_queue"]);
  assert.ok(calls.slice(1).every(({ args }) => args.taskId === "created-once"));
});

test("a closed or replaced Add attempt cannot retry its old ID", async () => {
  let calls = 0;
  await assert.rejects(addDownload(async () => { calls += 1; return true; }, "https://example.com/a.zip", "a.zip", "/tmp", {
    created: { id: "old-id" }, isCurrent: () => false,
  }), /connection changed/i);
  assert.equal(calls, 0);
});

test("invalidating an attempt when its created ID is retained still prevents queueing", async () => {
  const calls = [];
  let current = true;
  const result = await addDownload(async (command) => {
    calls.push(command);
    return { id: "old-id" };
  }, "https://example.com/a.zip", "a.zip", "/tmp", {
    isCurrent: () => current,
    onCreated: () => { current = false; },
  });
  assert.equal(result.queued, false);
  assert.match(result.error.message, /connection changed/i);
  assert.deepEqual(calls, ["task_create"]);
});

test("an invalid create response never queues an unspecified task", async () => {
  const calls = [];
  await assert.rejects(addDownload(async (command, args) => {
    calls.push({ command, args });
    return {};
  }, "https://example.com/a.zip", "a.zip", "/tmp"), /could not be created/);
  assert.deepEqual(calls.map(({ command }) => command), ["task_create"]);
});

test("every row action passes only taskId to the backend's current connection", async () => {
  for (const command of ["task_queue", "task_pause", "task_resume", "task_remove"]) {
    const calls = [];
    await invokeTaskCommand(async (name, args) => { calls.push({ name, args }); return true; }, command, "hidden-id");
    assert.deepEqual(calls, [{ name: command, args: { taskId: "hidden-id" } }]);
  }
});

test("download titles use destination filename, then source filename or host", () => {
  assert.equal(taskDisplayName({ destination: "/Users/me/Downloads/report.zip", source: "https://example.com/original.zip" }), "report.zip");
  assert.equal(taskDisplayName({ destination: "", source: "https://example.com/%E6%8A%A5%E5%91%8A.zip" }), "报告.zip");
  assert.equal(taskDisplayName({ destination: "", source: "https://example.com/" }), "example.com");
  assert.equal(taskDisplayName({ destination: "/", source: "magnet:?xt=abc" }), null);
});

test("batch add creates and queues every line in order with its own ID", async () => {
  const calls = [];
  let creates = 0;
  const invoke = async (command, args) => {
    calls.push({ command, args });
    if (command === "task_create") { creates += 1; return { id: `batch-id-${creates}`, destination: `/tmp/${args.filename}` }; }
    return true;
  };
  const seen = [];
  const results = await addDownloads(invoke, [
    { key: "0", source: "https://example.com/a.zip", filename: "a.zip", directory: "/tmp" },
    { key: "4", source: "https://example.com/b.zip", filename: "b.zip", directory: "/tmp" },
  ], { onCreated: (key, created) => { seen.push([key, created.id]); } });
  assert.deepEqual(results.map((r) => [r.key, r.queued, r.created?.id, r.error]), [
    ["0", true, "batch-id-1", undefined],
    ["4", true, "batch-id-2", undefined],
  ]);
  assert.deepEqual(seen, [["0", "batch-id-1"], ["4", "batch-id-2"]]);
  assert.deepEqual(calls, [
    { command: "task_create", args: { source: "https://example.com/a.zip", filename: "a.zip", directory: "/tmp" } },
    { command: "task_queue", args: { taskId: "batch-id-1" } },
    { command: "task_create", args: { source: "https://example.com/b.zip", filename: "b.zip", directory: "/tmp" } },
    { command: "task_queue", args: { taskId: "batch-id-2" } },
  ]);
});

test("a batch line whose create fails is reported without blocking the other lines", async () => {
  const calls = [];
  const failure = new Error("disk on fire");
  const results = await addDownloads(async (command, args) => {
    calls.push({ command, args });
    if (command === "task_create" && args.filename === "bad.zip") throw failure;
    if (command === "task_create") return { id: `ok-${args.filename}`, destination: `/tmp/${args.filename}` };
    return true;
  }, [
    { key: "0", source: "https://example.com/a.zip", filename: "a.zip", directory: "/tmp" },
    { key: "1", source: "https://example.com/bad.zip", filename: "bad.zip", directory: "/tmp" },
    { key: "2", source: "https://example.com/c.zip", filename: "c.zip", directory: "/tmp" },
  ]);
  assert.deepEqual(results.map((r) => [r.key, r.queued]), [["0", true], ["1", false], ["2", true]]);
  assert.equal(results[1].error, failure);
  assert.equal(results[1].created, null);
  assert.equal(calls[1].args.taskId, "ok-a.zip");
  assert.equal(calls[4].args.taskId, "ok-c.zip");
  assert.deepEqual(calls.map(({ command }) => command), ["task_create", "task_queue", "task_create", "task_create", "task_queue"]);
});

test("a batch retry requeues created lines from their retained IDs without recreating", async () => {
  const calls = [];
  let queueUnavailable = true;
  const invoke = async (command, args) => {
    calls.push({ command, args });
    if (command === "task_create") return { id: `created-${args.filename}`, destination: `/tmp/${args.filename}` };
    if (queueUnavailable && args.taskId === "created-b.zip") throw new Error("queue unavailable");
    return true;
  };
  const created = {};
  const options = { created, onCreated: (key, value) => { created[key] = value; } };
  const requests = [
    { key: "0", source: "https://example.com/a.zip", filename: "a.zip", directory: "/tmp" },
    { key: "1", source: "https://example.com/b.zip", filename: "b.zip", directory: "/tmp" },
  ];
  const first = await addDownloads(invoke, requests, options);
  assert.deepEqual(first.map((r) => [r.key, r.queued]), [["0", true], ["1", false]]);
  assert.deepEqual(created, {
    "0": { id: "created-a.zip", destination: "/tmp/a.zip" },
    "1": { id: "created-b.zip", destination: "/tmp/b.zip" },
  });
  queueUnavailable = false;
  const retry = await addDownloads(invoke, [requests[1]], options);
  assert.deepEqual(retry.map((r) => [r.key, r.queued]), [["1", true]]);
  assert.equal(calls.filter(({ command }) => command === "task_create").length, 2);
  assert.deepEqual(calls.at(-1), { command: "task_queue", args: { taskId: "created-b.zip" } });
});

test("an invalidated batch attempt stops before processing further lines", async () => {
  const calls = [];
  let current = true;
  const results = await addDownloads(async (command) => {
    calls.push(command);
    if (command === "task_create") { current = false; return { id: "old-id", destination: "/tmp/a.zip" }; }
    return true;
  }, [
    { key: "0", source: "https://example.com/a.zip", filename: "a.zip", directory: "/tmp" },
    { key: "1", source: "https://example.com/b.zip", filename: "b.zip", directory: "/tmp" },
  ], { isCurrent: () => current });
  assert.deepEqual(results.map((r) => [r.key, r.queued]), [["0", false]]);
  assert.match(results[0].error.message, /connection changed/i);
  assert.deepEqual(calls, ["task_create"]);
});
