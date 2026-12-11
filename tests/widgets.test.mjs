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
import {
  DEFAULT_POMODORO_PAYLOAD,
  formatPomodoroPhase,
  formatPomodoroRound,
  formatPomodoroTime,
  isPomodoroVisibleInIsland,
} from "../src/modules/pomodoro.ts";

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

test("pomodoro formats phase labels, rounds, MM:SS time, and island visibility rules", () => {
  assert.equal(formatPomodoroPhase("focus"), "Focus");
  assert.equal(formatPomodoroPhase("break"), "Break");
  assert.equal(formatPomodoroPhase("long_break"), "Long break");

  assert.equal(formatPomodoroRound(1, 4), "1 of 4");
  assert.equal(formatPomodoroRound(2, 4), "2 of 4");
  assert.equal(formatPomodoroRound(4, 4), "4 of 4");
  assert.equal(formatPomodoroRound(0, 4), "1 of 4");
  assert.equal(formatPomodoroRound(9, 4), "4 of 4");

  assert.equal(formatPomodoroTime(25 * 60 * 1000), "25:00");
  assert.equal(formatPomodoroTime(5 * 60 * 1000), "05:00");
  assert.equal(formatPomodoroTime(15 * 60 * 1000), "15:00");
  assert.equal(formatPomodoroTime(180 * 60 * 1000), "180:00");
  assert.equal(formatPomodoroTime(1001), "00:02");
  assert.equal(formatPomodoroTime(1000), "00:01");
  assert.equal(formatPomodoroTime(1), "00:01");
  assert.equal(formatPomodoroTime(0), "00:00");
  assert.equal(formatPomodoroTime(-5000), "00:00");
  assert.equal(formatPomodoroTime(Number.NaN), "00:00");

  // Island visibility: only running or finished with island_visible && show_in_island.
  assert.equal(isPomodoroVisibleInIsland(DEFAULT_POMODORO_PAYLOAD), false);
  assert.equal(
    isPomodoroVisibleInIsland({
      ...DEFAULT_POMODORO_PAYLOAD,
      status: "running",
      island_visible: true,
    }),
    true,
  );
  assert.equal(
    isPomodoroVisibleInIsland({
      ...DEFAULT_POMODORO_PAYLOAD,
      status: "finished",
      island_visible: true,
    }),
    true,
  );
  assert.equal(
    isPomodoroVisibleInIsland({
      ...DEFAULT_POMODORO_PAYLOAD,
      status: "paused",
      island_visible: true,
    }),
    false,
  );
  assert.equal(
    isPomodoroVisibleInIsland({
      ...DEFAULT_POMODORO_PAYLOAD,
      status: "running",
      show_in_island: false,
      island_visible: true,
    }),
    false,
  );
  assert.equal(
    isPomodoroVisibleInIsland({
      ...DEFAULT_POMODORO_PAYLOAD,
      status: "running",
      island_visible: false,
    }),
    false,
  );
});
