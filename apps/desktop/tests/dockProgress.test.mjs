import assert from "node:assert/strict";
import test from "node:test";
import { aggregateDockProgress } from "../src/dockProgress.ts";

const downloading = (downloaded, total) => ({ state: "Downloading", downloaded_bytes: downloaded, total_bytes: total });
const inState = (state) => ({ state, downloaded_bytes: 50, total_bytes: 100 });

test("disabled setting clears the ring even with active downloads", () => {
  assert.equal(aggregateDockProgress(false, [downloading(50, 100)]), null);
});

test("no tasks or no downloading tasks clear the ring", () => {
  assert.equal(aggregateDockProgress(true, []), null);
  assert.equal(aggregateDockProgress(true, [inState("Completed"), inState("Queued"), inState("Paused")]), null);
});

test("single active download maps to its rounded percent", () => {
  assert.equal(aggregateDockProgress(true, [downloading(50, 100)]), 50);
  assert.equal(aggregateDockProgress(true, [downloading(1, 3)]), 33);
});

test("multiple active downloads average, rounded once", () => {
  // 25% and 50% mean to 37.5, which rounds to 38 (not the mean of rounded values).
  assert.equal(aggregateDockProgress(true, [downloading(25, 100), downloading(50, 100)]), 38);
  assert.equal(aggregateDockProgress(true, [downloading(1, 2), downloading(1, 4)]), 38);
});

test("downloads without a usable total are skipped", () => {
  assert.equal(aggregateDockProgress(true, [downloading(50, null), downloading(50, 100)]), 50);
  assert.equal(aggregateDockProgress(true, [downloading(50, 0), downloading(10, 100)]), 10);
});

test("all-active-but-unknown-size clears the ring", () => {
  assert.equal(aggregateDockProgress(true, [downloading(50, null), downloading(10, null)]), null);
});

test("out-of-range byte counts clamp instead of breaking the ring", () => {
  assert.equal(aggregateDockProgress(true, [downloading(150, 100)]), 100);
  assert.equal(aggregateDockProgress(true, [downloading(-5, 100)]), 0);
});

test("non-finite or non-positive sizes and missing counts are skipped", () => {
  // NaN / infinite totals, negative totals, and NaN / missing downloaded counts
  // all mean "no usable size": skipped without breaking the other downloads.
  assert.equal(aggregateDockProgress(true, [downloading(50, Number.NaN), downloading(50, 100)]), 50);
  assert.equal(aggregateDockProgress(true, [downloading(50, Number.POSITIVE_INFINITY)]), null);
  assert.equal(aggregateDockProgress(true, [downloading(50, -100)]), null);
  assert.equal(aggregateDockProgress(true, [downloading(Number.NaN, 100)]), null);
  assert.equal(aggregateDockProgress(true, [downloading(undefined, 100)]), null);
});
