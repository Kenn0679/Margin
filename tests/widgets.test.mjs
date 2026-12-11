import test from "node:test";
import assert from "node:assert/strict";
import {
  bytesToGiB,
  clampPercent,
  formatCpuPercent,
  formatGigabytes,
  formatRamSummary,
} from "../src/modules/systemStats.ts";
import {
  BATTERY_RING_CIRCUMFERENCE,
  BATTERY_RING_RADIUS,
  BATTERY_RING_SIZE,
  BATTERY_RING_STROKE,
  clampBatteryPercent,
  computeRingDashOffset,
  formatBatteryCaption,
  getBatteryRingTone,
} from "../src/modules/batteries.ts";

test("systemStats formats CPU percent, GiB values, and RAM summary safely", () => {
  assert.equal(formatCpuPercent(null), "--%");
  assert.equal(formatCpuPercent(Number.NaN), "--%");
  assert.equal(formatCpuPercent(0), "0%");
  assert.equal(formatCpuPercent(42.4), "42%");
  assert.equal(formatCpuPercent(120), "100%");
  assert.equal(clampPercent(-5), 0);

  const gib = 1024 ** 3;
  assert.equal(bytesToGiB(32 * gib), 32);
  assert.equal(formatGigabytes(32, true), "32");
  assert.equal(formatGigabytes(31.8, true), "31.8");
  assert.equal(formatGigabytes(18, false), "18.0");

  assert.equal(
    formatRamSummary(18.4 * gib, 32 * gib, 58),
    "18.4 / 32 GB · 58%",
  );
  assert.equal(
    formatRamSummary(12.25 * gib, 15.9 * gib, 77),
    "12.3 / 15.9 GB · 77%",
  );
  assert.equal(formatRamSummary(0, 0, 0), "-- / -- GB");
});

test("batteries ring geometry, tone thresholds, and Plugged in captions match DESIGN_FROZEN", () => {
  assert.equal(BATTERY_RING_SIZE, 56);
  assert.equal(BATTERY_RING_STROKE, 5);
  assert.equal(BATTERY_RING_RADIUS, 25.5);

  // Track-only when no battery ("Plugged in").
  assert.equal(getBatteryRingTone(null, false), "none");
  assert.deepEqual(formatBatteryCaption(null), {
    text: "Plugged in",
    isPluggedIn: true,
  });
  assert.equal(computeRingDashOffset(null), BATTERY_RING_CIRCUMFERENCE);

  // Warn at 20% or less when not charging; accent above 20% or whenever charging.
  assert.equal(getBatteryRingTone(20, false), "warn");
  assert.equal(getBatteryRingTone(5, false), "warn");
  assert.equal(getBatteryRingTone(0, false), "warn");
  assert.equal(getBatteryRingTone(21, false), "accent");
  assert.equal(getBatteryRingTone(100, false), "accent");
  assert.equal(getBatteryRingTone(12, true), "accent");
  assert.equal(getBatteryRingTone(20, true), "accent");

  assert.deepEqual(formatBatteryCaption(85), { text: "85%", isPluggedIn: false });
  assert.equal(clampBatteryPercent(150), 100);
  assert.equal(clampBatteryPercent(-10), 0);

  // Ring offset at 0%, 50%, 100%.
  assert.ok(Math.abs(computeRingDashOffset(0) - BATTERY_RING_CIRCUMFERENCE) < 1e-6);
  assert.ok(Math.abs(computeRingDashOffset(50) - BATTERY_RING_CIRCUMFERENCE / 2) < 1e-6);
  assert.ok(Math.abs(computeRingDashOffset(100)) < 1e-6);
});
