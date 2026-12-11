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
import {
  INITIAL_NOTES_PAYLOAD,
  MAX_NOTES_ITEMS,
  MAX_NOTE_TEXT_CHARS,
  NOTES_ROW_HEIGHT_PX,
  NOTES_VISIBLE_ROWS,
  countOpenNotes,
  formatNotesOpenCount,
  isNotesAtLimit,
  normalizeDraftForSubmit,
  shouldCancelNoteFocusKeyDown,
  shouldSubmitNoteKeyDown,
} from "../src/modules/notes.ts";
import {
  INITIAL_WEATHER_PAYLOAD,
  WEATHER_ICON_SIZE,
  formatHighLow,
  formatOfflineTime,
  formatTemperature,
  formatWeatherAriaLabel,
} from "../src/modules/weather.ts";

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

test("notes helpers enforce caps, open count, untrusted text, and IME-safe Enter/Escape", () => {
  assert.equal(MAX_NOTES_ITEMS, 200);
  assert.equal(MAX_NOTE_TEXT_CHARS, 500);
  assert.equal(NOTES_VISIBLE_ROWS, 6);
  assert.equal(NOTES_ROW_HEIGHT_PX, 28);

  const items = [
    { id: "1", text: "Open 1", done: false },
    { id: "2", text: "Done 1", done: true },
    { id: "3", text: "Open 2", done: false },
  ];
  assert.equal(countOpenNotes(items), 2);
  assert.equal(
    formatNotesOpenCount({ ...INITIAL_NOTES_PAYLOAD, available: true, items, open_count: 2 }),
    "2",
  );
  assert.equal(
    formatNotesOpenCount({ ...INITIAL_NOTES_PAYLOAD, available: false, items: [], open_count: 0 }),
    "—",
  );

  assert.equal(
    isNotesAtLimit({ ...INITIAL_NOTES_PAYLOAD, available: true, items, max_items: 3 }),
    true,
  );
  assert.equal(
    isNotesAtLimit({ ...INITIAL_NOTES_PAYLOAD, available: false, items, max_items: 3 }),
    false,
  );

  // Draft normalization: strips controls, preserves Vietnamese & untrusted markup as text, caps at 500 chars.
  assert.equal(normalizeDraftForSubmit("   \r\n\t\0  "), "");
  assert.equal(normalizeDraftForSubmit("  Mua cà phê sữa đá  "), "Mua cà phê sữa đá");
  assert.equal(
    normalizeDraftForSubmit("<img src=x onerror=alert(1)>"),
    "<img src=x onerror=alert(1)>",
  );
  const longText = "ệ".repeat(MAX_NOTE_TEXT_CHARS + 25);
  assert.equal(Array.from(normalizeDraftForSubmit(longText)).length, MAX_NOTE_TEXT_CHARS);

  // Enter submits only outside IME composition and without modifiers.
  assert.equal(shouldSubmitNoteKeyDown({ key: "Enter" }, false), true);
  assert.equal(shouldSubmitNoteKeyDown({ key: "Enter", isComposing: true }, false), false);
  assert.equal(shouldSubmitNoteKeyDown({ key: "Enter" }, true), false);
  assert.equal(shouldSubmitNoteKeyDown({ key: "Enter", keyCode: 229 }, false), false);
  assert.equal(shouldSubmitNoteKeyDown({ key: "Enter", shiftKey: true }, false), false);
  assert.equal(shouldSubmitNoteKeyDown({ key: "Enter", ctrlKey: true }, false), false);
  assert.equal(shouldSubmitNoteKeyDown({ key: "a" }, false), false);

  // Escape cancels focus only outside IME composition.
  assert.equal(shouldCancelNoteFocusKeyDown({ key: "Escape" }, false), true);
  assert.equal(shouldCancelNoteFocusKeyDown({ key: "Escape", isComposing: true }, false), false);
  assert.equal(shouldCancelNoteFocusKeyDown({ key: "Escape" }, true), false);
  assert.equal(shouldCancelNoteFocusKeyDown({ key: "Escape", keyCode: 229 }, false), false);
  assert.equal(shouldCancelNoteFocusKeyDown({ key: "Enter" }, false), false);
});

test("weather helpers format temperatures, high/low, offline timestamps, and aria labels", () => {
  assert.equal(WEATHER_ICON_SIZE, 40);
  assert.equal(formatTemperature(31.4), "31°");
  assert.equal(formatTemperature(-0.2), "0°");
  assert.equal(formatTemperature(-5.6), "-6°");
  assert.equal(formatTemperature(null), "--°");
  assert.equal(formatTemperature(Number.NaN), "--°");

  assert.equal(formatHighLow(33, 25), "H 33° · L 25°");
  assert.equal(formatHighLow(33, null), "H 33°");
  assert.equal(formatHighLow(null, 25), "L 25°");
  assert.equal(formatHighLow(null, null), null);

  assert.equal(formatOfflineTime("14:30"), "Offline · 14:30");
  assert.equal(formatOfflineTime("  "), "Offline");
  assert.equal(formatOfflineTime(null), null);

  assert.equal(
    formatWeatherAriaLabel(INITIAL_WEATHER_PAYLOAD),
    "Weather: Set a city in config.toml",
  );
  assert.equal(
    formatWeatherAriaLabel({
      status: "unavailable",
      configured_city: "Ho Chi Minh City",
      units: "celsius",
      offline: true,
      reading: null,
    }),
    "Ho Chi Minh City: Weather unavailable",
  );
  assert.equal(
    formatWeatherAriaLabel({
      status: "ready",
      configured_city: "Ho Chi Minh City",
      units: "celsius",
      offline: true,
      reading: {
        city: "Ho Chi Minh City",
        temperature: 31,
        high: 34,
        low: 26,
        units: "celsius",
        weather_code: 2,
        condition: "Partly cloudy",
        icon: "partly_cloudy_day",
        updated_at: "14:30",
      },
    }),
    "Ho Chi Minh City: 31°C, Partly cloudy, H 34° · L 26°, Offline · 14:30",
  );
});
