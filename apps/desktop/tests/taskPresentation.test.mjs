import assert from "node:assert/strict";
import test from "node:test";
import { showsFileMissing } from "../src/taskPresentation.ts";

test("a completed task flagged by the backend shows the file-missing badge", () => {
  assert.equal(showsFileMissing({ state: "Completed", file_missing: true }), true);
});

test("completed tasks without the flag show no badge", () => {
  assert.equal(showsFileMissing({ state: "Completed" }), false);
  assert.equal(showsFileMissing({ state: "Completed", file_missing: false }), false);
});

test("a flag on a non-completed or malformed row never shows the badge", () => {
  assert.equal(showsFileMissing({ state: "Downloading", file_missing: true }), false);
  assert.equal(showsFileMissing({ state: "Queued", file_missing: true }), false);
  assert.equal(showsFileMissing({ file_missing: true }), false);
  assert.equal(showsFileMissing({ state: "Completed", file_missing: "true" }), false);
});