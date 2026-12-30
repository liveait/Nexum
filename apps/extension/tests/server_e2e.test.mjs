// End-to-end record for ADR 0009 decision 6: the extension's bare-name
// submission against a real spawned Server through the HTTP JSON-RPC bridge —
// the same transport the extension uses. Requires a built server binary
// (cargo build -p nexum-server, or NEXUM_SERVER_BIN); the test skips with a
// visible reason when the binary is absent so `npm test` stays usable without
// a Rust toolchain. Run it with the binary present as the release record.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  realpathSync,
  rmSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import test, { after } from "node:test";
import { suggestFileName } from "../file_name.ts";

const serverBin =
  process.env.NEXUM_SERVER_BIN ??
  // Workspace target directory: apps/extension/tests → repo root.
  resolve(import.meta.dirname, "../../../target/debug/nexum-server");
const skip = existsSync(serverBin)
  ? false
  : "nexum-server binary not built; run cargo build -p nexum-server";

let root;
let child;

after(() => {
  child?.kill();
  if (root) rmSync(root, { recursive: true, force: true });
});

async function rpc(port, method, params) {
  const response = await fetch(`http://127.0.0.1:${port}/jsonrpc`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ jsonrpc: "2.0", id: 1, method, params }),
  });
  assert.equal(response.ok, true, `HTTP ${response.status}`);
  return response.json();
}

test(
  "extension bare-name submission lands in the managed download directory",
  { skip },
  async () => {
    root = mkdtempSync(join(tmpdir(), "nexum-extension-e2e-"));
    const dataDir = join(root, "data");
    const downloadDir = join(root, "dl");
    mkdirSync(dataDir);
    mkdirSync(downloadDir);
    const port = 20000 + Math.floor(Math.random() * 20000);
    child = spawn(
      serverBin,
      ["--port", String(port), "--data-dir", dataDir],
      {
        env: {
          ...process.env,
          NEXUM_ALLOWED_SAVE_DIRS: realpathSync(root),
          NEXUM_DOWNLOAD_DIR: downloadDir,
        },
        stdio: "ignore",
      },
    );
    child.unref();

    // Wait for the HTTP bridge to serve requests.
    let ready = false;
    const deadline = Date.now() + 10_000;
    while (Date.now() < deadline) {
      try {
        const probe = await rpc(port, "task.list", null);
        if (Array.isArray(probe.result)) {
          ready = true;
          break;
        }
      } catch {
        // Not listening yet.
      }
      await new Promise((done) => setTimeout(done, 100));
    }
    assert.equal(ready, true, "server did not become ready");

    // The exact payload shape background.ts sends: a URL-derived bare name.
    const source = "http://127.0.0.1:1/files/report.zip";
    const destination = suggestFileName(source);
    assert.equal(destination, "report.zip");
    const created = await rpc(port, "task.create", {
      id: "extension-e2e-1",
      source,
      destination,
    });
    assert.equal(created.error, undefined, JSON.stringify(created));
    assert.equal(
      created.result.destination,
      join(realpathSync(downloadDir), "report.zip"),
    );

    // An absolute path outside the allow list is refused statically, the same
    // way the extension's own validation would (UX only; the Server decides).
    const refused = await rpc(port, "task.create", {
      id: "extension-e2e-2",
      source: "http://127.0.0.1:1/files/evil.bin",
      destination: join(tmpdir(), "nexum-extension-e2e-evil.bin"),
    });
    assert.equal(refused.error.code, -32602);
    assert.equal(
      refused.error.message,
      "task.create destination is outside the allowed save directories",
    );
    assert.ok(!JSON.stringify(refused).includes("evil.bin"));
  },
);