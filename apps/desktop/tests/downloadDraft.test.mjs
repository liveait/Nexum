import assert from "node:assert/strict";
import test from "node:test";
import { hasHardLineBreak, isFtpSource, isHttpSource, isValidFileName, suggestedFileName } from "../src/downloadDraft.ts";
import * as draft from "../src/downloadDraft.ts";

test("FTP queue retries bypass create-only capability and credential checks", () => {
  assert.equal(typeof draft.ftpCreateValidationError, "function");
  if (typeof draft.ftpCreateValidationError !== "function") return;
  assert.equal(draft.ftpCreateValidationError({
    taskAlreadyCreated: true,
    previewAvailable: false,
    authentication: "password",
    username: "",
    password: "",
    verifiedTls: false,
  }), null);
});

test("new FTP creates require preview and valid password transport", () => {
  assert.equal(typeof draft.ftpCreateValidationError, "function");
  if (typeof draft.ftpCreateValidationError !== "function") return;
  const input = {
    taskAlreadyCreated: false,
    previewAvailable: false,
    authentication: "password",
    username: "mirror-user",
    password: "mirror-pass",
    verifiedTls: false,
  };
  assert.equal(draft.ftpCreateValidationError(input), "FTP preview is unavailable on this Server.");
  assert.equal(draft.ftpCreateValidationError({ ...input, previewAvailable: true }), "FTP passwords require a verified TLS Server connection.");
  assert.equal(draft.ftpCreateValidationError({ ...input, previewAvailable: true, verifiedTls: true }), null);
});

test("FTP source is strict, credential-free, and suggests a decoded path filename", () => {
  assert.equal(isFtpSource("ftp://mirror.example.org/pub/%E6%8A%A5%E5%91%8A.zip"), true);
  assert.equal(isFtpSource("ftp://mirror.example.org/"), false);
  assert.equal(isFtpSource("ftp://user:secret@mirror.example.org/pub/file.zip"), false);
  assert.equal(isFtpSource("ftp://@mirror.example.org/pub/file.zip"), false);
  assert.equal(isFtpSource("ftp://mirror.example.org/pub/file.zip?token=secret"), false);
  assert.equal(isFtpSource("ftps://mirror.example.org/pub/file.zip"), false);
  assert.equal(isFtpSource("ftp://mirror.example.org/pub/file.zip\n"), false);
  assert.equal(suggestedFileName("ftp://mirror.example.org/pub/%E6%8A%A5%E5%91%8A.zip", "ftp"), "报告.zip");
  assert.equal(suggestedFileName("ftp://mirror.example.org/pub/file.zip?token=x", "ftp"), "");
});

test("suggests a decoded URL path basename without treating a query as a filename", () => {
  assert.equal(suggestedFileName("https://example.com/files/%E6%8A%A5%E5%91%8A%20v2.zip?token=abc"), "报告 v2.zip");
  assert.equal(suggestedFileName("https://example.com/download?name=report.zip"), "download");
  assert.equal(suggestedFileName("https://example.com/"), "");
  assert.equal(suggestedFileName("https://example.com/folder/"), "");
  assert.equal(suggestedFileName("https://example.com/a%2Fb.zip"), "");
  assert.equal(suggestedFileName("https:example.com/file.zip"), "");
  assert.equal(suggestedFileName("https:///example.com/file.zip"), "");
  assert.equal(suggestedFileName("not a URL"), "");
});

test("rejects paths and control characters in editable filenames", () => {
  for (const name of ["", "  ", ".", "..", "../secret", "dir/file", "dir\\file", "bad\nname", "bad\u0000name", "padded name ", " padded", "re\u202bport.zip"]) {
    assert.equal(isValidFileName(name), false, name);
  }
  assert.equal(isValidFileName("My report 2026.zip"), true);
  assert.equal(isValidFileName("报告.zip"), true);
});

test("URL textarea hard line breaks are rejected", () => {
  assert.equal(hasHardLineBreak("https://example.com/a.zip"), false);
  assert.equal(hasHardLineBreak("https://example.com/a.zip\nhttps://example.com/b.zip"), true);
  assert.equal(hasHardLineBreak("https://example.com/a.zip\r"), true);
  assert.equal(suggestedFileName("https://example.com/a.zip\n"), "");
  assert.equal(isHttpSource("https://example.com/a.zip"), true);
  assert.equal(isHttpSource("ftp://example.com/a.zip"), false);
  assert.equal(isHttpSource("https:example.com/a.zip"), false);
  assert.equal(isHttpSource("https:///example.com/a.zip"), false);
  assert.equal(isHttpSource("https://example.com/a.zip\nhttps://example.com/b.zip"), false);
});
