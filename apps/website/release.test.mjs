import test from "node:test";
import assert from "node:assert/strict";
import { validatedRelease, fetchRelease } from "./release.mjs";

function fixture() {
  const artifact = { os: "macos", arch: "aarch64", minimum_os: "12", name: "Nexum-0.1.0-aarch64.dmg", size: 42, sha256: "a".repeat(64), signing: "developer-id", notarized: true, gatekeeper_verified: true };
  const release = { tag_name: "v0.1.0", draft: false, prerelease: false, assets: [{ name: artifact.name, size: artifact.size, digest: `sha256:${artifact.sha256}`, state: "uploaded", browser_download_url: `https://github.com/liveait/Nexum/releases/download/v0.1.0/${artifact.name}` }] };
  const manifest = { schema_version: 1, version: "0.1.0", source_sha: "b".repeat(40), m3_accepted: true, artifacts: [artifact] };
  return { release, manifest };
}

test("only accepted artifacts with matching GitHub digest and size become downloads", () => {
  const { release, manifest } = fixture();
  const result = validatedRelease(release, manifest);
  assert.equal(result.available, true);
  assert.equal(result.artifacts[0].url, release.assets[0].browser_download_url);
  assert.equal(result.source_sha, manifest.source_sha);
});

test("rejects incomplete acceptance, mismatched artifacts, unsupported platforms and foreign URLs", () => {
  const mutations = [
    ({ manifest }) => { manifest.m3_accepted = false; },
    ({ manifest }) => { manifest.artifacts[0].notarized = false; },
    ({ manifest }) => { manifest.artifacts[0].signing = "ad-hoc"; },
    ({ manifest }) => { manifest.artifacts[0].gatekeeper_verified = false; },
    ({ manifest }) => { manifest.artifacts[0].os = "windows"; },
    ({ manifest }) => { manifest.artifacts[0].arch = "unknown"; },
    ({ manifest }) => { manifest.artifacts.push(manifest.artifacts[0]); },
    ({ manifest }) => { manifest.version = "0.2.0"; },
    ({ manifest }) => { manifest.artifacts[0].size++; },
    ({ manifest }) => { manifest.artifacts[0].sha256 = "c".repeat(64); },
    ({ release }) => { release.prerelease = true; },
    ({ release }) => { release.assets[0].browser_download_url = "https://example.com/installer.dmg"; },
    ({ release }) => { release.assets[0].digest = null; },
    ({ release }) => { release.assets[0].state = "new"; },
  ];
  for (const mutate of mutations) {
    const input = fixture();
    mutate(input);
    assert.throws(() => validatedRelease(input.release, input.manifest), /Invalid release metadata/);
  }
});

const noSleep = async () => {};

function withManifest(release) {
  release.assets.push({ name: "nexum-release.json", size: 1024, state: "uploaded", browser_download_url: "https://github.com/liveait/Nexum/releases/download/v0.1.0/nexum-release.json" });
  return release;
}

test("a repository without releases has no download link; API outages fail the build", async () => {
  assert.deepEqual(await fetchRelease(async () => new Response(null, { status: 404 }), { sleep: noSleep }), { available: false });
  await assert.rejects(fetchRelease(async () => new Response(null, { status: 503 }), { sleep: noSleep }), /lookup failed/);
});

test("authenticates the API lookup but never carries the token to the API-supplied manifest URL", async () => {
  const { release, manifest } = fixture();
  withManifest(release);
  const seen = [];
  let calls = 0;
  const fetcher = async (url, init) => {
    seen.push({ url, authorization: init?.headers?.Authorization });
    calls += 1;
    return new Response(JSON.stringify(calls === 1 ? release : manifest));
  };
  assert.equal((await fetchRelease(fetcher, { token: "gh_test_token", sleep: noSleep })).available, true);
  assert.equal(seen[0].url, "https://api.github.com/repos/liveait/Nexum/releases/latest");
  assert.equal(seen[0].authorization, "Bearer gh_test_token");
  assert.equal(seen[1].url, "https://github.com/liveait/Nexum/releases/download/v0.1.0/nexum-release.json");
  assert.equal(seen[1].authorization, undefined);
});

test("omits the Authorization header entirely when no token is configured", async () => {
  let headers;
  await fetchRelease(async (url, init) => { headers = init.headers; return new Response(null, { status: 404 }); }, { token: undefined, sleep: noSleep });
  assert.equal("Authorization" in headers, false);
  assert.equal(headers["X-GitHub-Api-Version"], "2022-11-28");
});

test("retries rate-limited lookups honouring Retry-After, and fails once the retry budget is spent", async () => {
  const { release, manifest } = fixture();
  withManifest(release);
  const delays = [];
  const sleep = async (ms) => { delays.push(ms); };
  let calls = 0;
  const throttled = async () => {
    calls += 1;
    if (calls <= 2) return new Response(JSON.stringify({ message: "API rate limit exceeded" }), { status: 429, headers: { "Retry-After": "2" } });
    return new Response(JSON.stringify(calls === 3 ? release : manifest));
  };
  assert.equal((await fetchRelease(throttled, { sleep })).available, true);
  assert.deepEqual(delays, [2_000, 2_000]);

  delays.length = 0;
  calls = 0;
  await assert.rejects(fetchRelease(async () => { calls += 1; return new Response(null, { status: 403 }); }, { sleep }), /lookup failed: 403/);
  assert.equal(calls, 3);
  assert.deepEqual(delays, [1_000, 2_000]);
});

test("fetches a bounded public manifest and rejects oversized streamed bodies", async () => {
  const { release, manifest } = fixture();
  release.assets.push({ name: "nexum-release.json", size: 1024, state: "uploaded", browser_download_url: "https://github.com/liveait/Nexum/releases/download/v0.1.0/nexum-release.json" });
  let requests = 0;
  const fetcher = async () => new Response(JSON.stringify(++requests === 1 ? release : manifest));
  assert.equal((await fetchRelease(fetcher)).available, true);
  requests = 0;
  await assert.rejects(fetchRelease(async () => new Response(++requests === 1 ? JSON.stringify(release) : " ".repeat(65537))), /too large/);
});
