import assert from "node:assert/strict";
import test from "node:test";
import { FALLBACK_FILE_NAME, isSafeFileName, suggestFileName } from "../file_name.ts";

test("isSafeFileName accepts ordinary file names", () => {
  assert.equal(isSafeFileName("report.zip"), true);
  assert.equal(isSafeFileName("archive.tar.gz"), true);
  assert.equal(isSafeFileName("报告.zip"), true);
  assert.equal(isSafeFileName("a b c.txt"), true);
});

test("isSafeFileName rejects padding, dots, separators and control characters", () => {
  assert.equal(isSafeFileName(""), false);
  assert.equal(isSafeFileName(" report.zip"), false);
  assert.equal(isSafeFileName("report.zip "), false);
  assert.equal(isSafeFileName("."), false);
  assert.equal(isSafeFileName(".."), false);
  assert.equal(isSafeFileName("a/b"), false);
  assert.equal(isSafeFileName("a\\b"), false);
  assert.equal(isSafeFileName("a\u0000b"), false);
  assert.equal(isSafeFileName("a\u202eb"), false);
  assert.equal(isSafeFileName("a\u2066b"), false);
});

test("isSafeFileName rejects names beyond the 255-byte cap", () => {
  assert.equal(isSafeFileName("a".repeat(255)), true);
  assert.equal(isSafeFileName("a".repeat(256)), false);
});

test("suggestFileName derives the last URL segment", () => {
  assert.equal(suggestFileName("https://example.com/pub/report.zip"), "report.zip");
  assert.equal(suggestFileName("https://example.com/a/b/file.tar.gz"), "file.tar.gz");
  assert.equal(suggestFileName("https://example.com/pub/%E6%8A%A5%E5%91%8A.zip"), "报告.zip");
});

test("suggestFileName falls back for directory URLs and unusable sources", () => {
  assert.equal(FALLBACK_FILE_NAME, "download");
  assert.equal(suggestFileName("https://example.com/pub/"), FALLBACK_FILE_NAME);
  assert.equal(suggestFileName("https://example.com"), FALLBACK_FILE_NAME);
  assert.equal(suggestFileName("not a url"), FALLBACK_FILE_NAME);
  assert.equal(suggestFileName("ftp://example.com/a.bin"), FALLBACK_FILE_NAME);
});

test("suggestFileName mirrors the Desktop source gate", () => {
  // WHATWG URL accepts the shorthand, but task.create rejects it: fall back.
  assert.equal(suggestFileName("https:example.com/report.zip"), FALLBACK_FILE_NAME);
  assert.equal(suggestFileName("http://example.com/a\r\nb.zip"), FALLBACK_FILE_NAME);
  // The scheme gate is case-insensitive, like the Desktop resolver.
  assert.equal(suggestFileName("HTTPS://example.com/Report.ZIP"), "Report.ZIP");
});

test("suggestFileName falls back when the decoded segment is unsafe", () => {
  // Percent-encoded separator decodes into a path — the Server must never see it.
  assert.equal(suggestFileName("https://example.com/a%2Fb.zip"), FALLBACK_FILE_NAME);
  assert.equal(suggestFileName("https://example.com/name\u202e.exe"), FALLBACK_FILE_NAME);
  assert.equal(suggestFileName("https://example.com/%E2%80%AEevil.exe"), FALLBACK_FILE_NAME);
});