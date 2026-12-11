import test from "node:test";
import assert from "node:assert/strict";
import {
  CONTROL_GRACE_MS,
  DEFAULT_BAR_HEIGHT,
  IDLE_GRACE_MS,
  IDLE_MEDIA_PAYLOAD,
  ISLAND_COMPACT_WIDTH,
  ISLAND_DATE_WIDTH,
  ISLAND_OPEN_HEIGHT,
  ISLAND_OPEN_RADIUS,
  ISLAND_OPEN_WIDTH,
  ISLAND_SHOW_TITLE,
  ISLAND_TOP_OFFSET,
  PILL_HEIGHT,
  PILL_RADIUS,
  PILL_WIDTH,
  advanceIslandTimers,
  canSendMediaControl,
  computeCollapsedPillMetrics,
  computeHitRectForView,
  computeProgressPercent,
  createInitialIslandState,
  deriveIslandViewState,
  formatMediaSubtitle,
  formatMediaTime,
  formatMediaTitle,
  interpolatePositionMs,
  isSafeCoverArtUri,
  isWidgetMediaVisible,
  mergeCoverArt,
  nextIslandDeadlineMs,
  nextProgressTickDelayMs,
  reduceHoverChange,
  reduceHoverControl,
  reduceMediaPayload,
  sameMediaApp,
  selectIslandView,
  shouldAnimateIslandEqualiser,
  shouldRunIslandProgressLoop,
} from "../src/modules/media.ts";
import {
  formatClock,
  formatIslandShortDate,
  formatWidgetDate,
  msUntilNextMinute,
} from "../src/modules/clockFormat.ts";

function makeTrackPayload(overrides = {}) {
  return {
    ...IDLE_MEDIA_PAYLOAD,
    status: "playing",
    title: "Track A",
    artist: "Artist A",
    app_name: "YouTube Music",
    position_ms: 15_000,
    duration_ms: 210_000,
    playback_rate: 1,
    controls: {
      can_previous: true,
      can_play_pause: true,
      can_next: true,
    },
    art_revision: 1,
    cover_art: "data:image/png;base64,AAAA",
    ...overrides,
  };
}

test("deriveIslandViewState shows idle date on top bar, hidden on other edges, never opens Hover on idle, and preserves open lock", () => {
  assert.equal(ISLAND_SHOW_TITLE, true);

  // Idle on top bar: date pill, pointing at it does nothing (never opens Hover).
  assert.deepEqual(deriveIslandViewState("idle", false, false, true, false, true), {
    kind: "date",
    status: "idle",
  });
  assert.deepEqual(deriveIslandViewState("idle", true, false, true, false, true), {
    kind: "date",
    status: "idle",
  });

  // Idle on non-top bar (bottom/left/right): hidden, pointing does nothing.
  assert.deepEqual(deriveIslandViewState("idle", false, false, true, false, false), {
    kind: "hidden",
    status: "idle",
  });
  assert.deepEqual(deriveIslandViewState("idle", true, false, true, false, false), {
    kind: "hidden",
    status: "idle",
  });

  // Locked-open Hover stays open even if media drops to idle while pointer stays inside.
  assert.deepEqual(deriveIslandViewState("idle", true, true, true, false, true), {
    kind: "open",
    status: "idle",
  });
  assert.deepEqual(deriveIslandViewState("idle", true, true, true, false, false), {
    kind: "open",
    status: "idle",
  });

  // Default (ISLAND_SHOW_TITLE = true): 190px compact pill when collapsed, Hover when hovered.
  assert.deepEqual(deriveIslandViewState("playing", false), {
    kind: "compact",
    status: "playing",
  });
  assert.deepEqual(deriveIslandViewState("paused", false), {
    kind: "compact",
    status: "paused",
  });
  assert.deepEqual(deriveIslandViewState("playing", true), {
    kind: "open",
    status: "playing",
  });
  assert.deepEqual(deriveIslandViewState("paused", true), {
    kind: "open",
    status: "paused",
  });

  // Future setting off (showTitle = false): 64x18 equaliser-only pill when collapsed.
  assert.deepEqual(deriveIslandViewState("playing", false, false, false), {
    kind: "pill",
    status: "playing",
  });
  assert.deepEqual(deriveIslandViewState("paused", false, false, false), {
    kind: "pill",
    status: "paused",
  });
  assert.deepEqual(deriveIslandViewState("playing", true, false, false), {
    kind: "open",
    status: "playing",
  });
});

test("collapsed Island stays compact permanently without a reveal timer and stays reachable as pill", () => {
  const trackA = makeTrackPayload({ title: "Song A", art_revision: 1 });
  let s = createInitialIslandState(0);
  s = reduceMediaPayload(s, trackA, 0);

  assert.deepEqual(selectIslandView(s, 0), { kind: "compact", status: "playing" });
  assert.deepEqual(selectIslandView(s, 10_000), { kind: "compact", status: "playing" });
  assert.equal(nextIslandDeadlineMs(s, 0), null);

  // Future setting off yields pill for both playing and paused.
  assert.deepEqual(selectIslandView(s, 10_000, false), {
    kind: "pill",
    status: "playing",
  });

  s = reduceMediaPayload(s, { ...trackA, status: "paused" }, 12_000);
  assert.deepEqual(selectIslandView(s, 12_000), { kind: "compact", status: "paused" });
  assert.deepEqual(selectIslandView(s, 30_000), { kind: "compact", status: "paused" });
  assert.deepEqual(selectIslandView(s, 30_000, false), {
    kind: "pill",
    status: "paused",
  });
  assert.equal(nextIslandDeadlineMs(s, 12_000), null);
});

test("skipping in Hover across a ~1s idle gap stays Hover, updates in place, and collapses to compact on leave", () => {
  const trackA = makeTrackPayload({
    title: "Song A",
    art_revision: 1,
    cover_art: "data:image/png;base64,ART_A",
  });
  const idleGap = {
    ...IDLE_MEDIA_PAYLOAD,
    art_revision: 2,
    cover_art: null,
  };
  const trackB = makeTrackPayload({
    title: "Song B",
    artist: "Artist B",
    art_revision: 3,
    cover_art: "data:image/png;base64,ART_B",
  });

  // Playing Song A in collapsed compact notch, then user hovers -> Hover opens.
  let s = createInitialIslandState(0);
  s = reduceMediaPayload(s, trackA, 0);
  assert.deepEqual(selectIslandView(s, 0), { kind: "compact", status: "playing" });

  s = reduceHoverChange(s, true, 1000);
  assert.deepEqual(selectIslandView(s, 1000), { kind: "open", status: "playing" });

  // User presses Next -> YouTube Music reports idle for 950ms.
  s = reduceMediaPayload(s, idleGap, 1200);
  assert.deepEqual(selectIslandView(s, 1200), { kind: "open", status: "playing" });
  assert.deepEqual(selectIslandView(s, 2100), { kind: "open", status: "playing" });
  assert.equal(s.displayMedia.title, "Song A");
  assert.equal(s.displayCoverArt, "data:image/png;base64,ART_A");
  assert.equal(nextIslandDeadlineMs(s, 1500), 1200 + IDLE_GRACE_MS);

  // Song B arrives 950ms later (inside 2s grace) -> updates in place, stays Hover.
  s = reduceMediaPayload(s, trackB, 2150);
  assert.deepEqual(selectIslandView(s, 2150), { kind: "open", status: "playing" });
  assert.equal(s.displayMedia.title, "Song B");
  assert.equal(s.displayCoverArt, "data:image/png;base64,ART_B");
  assert.equal(s.idleSinceMs, null);

  // Pointer leaves Hover 500ms later -> returns to collapsed compact notch (or pill if showTitle=false).
  s = reduceHoverChange(s, false, 2650);
  assert.deepEqual(selectIslandView(s, 2650), { kind: "compact", status: "playing" });
  assert.deepEqual(selectIslandView(s, 2650, false), { kind: "pill", status: "playing" });
});

test("real session loss past grace keeps Hover open with nothing playing and disabled buttons, no stale track", () => {
  const trackA = makeTrackPayload({
    title: "Song A",
    art_revision: 1,
    cover_art: "data:image/png;base64,ART_A",
  });
  const idlePayload = {
    ...IDLE_MEDIA_PAYLOAD,
    art_revision: 2,
    cover_art: null,
  };

  let s = createInitialIslandState(0);
  s = reduceMediaPayload(s, trackA, 0);
  s = reduceHoverChange(s, true, 500);
  assert.deepEqual(selectIslandView(s, 500), { kind: "open", status: "playing" });

  // Player closes at t=1000.
  s = reduceMediaPayload(s, idlePayload, 1000);
  // Repeated idle notifications during grace must not push back the deadline.
  s = reduceMediaPayload(s, idlePayload, 1800);
  assert.equal(s.idleSinceMs, 1000);

  // Just before grace expires: still shows Song A in Hover.
  assert.deepEqual(selectIslandView(s, 1000 + IDLE_GRACE_MS - 1), {
    kind: "open",
    status: "playing",
  });
  assert.equal(s.displayMedia.title, "Song A");

  // Grace expires while pointer is STILL inside Hover.
  const expiredAt = 1000 + IDLE_GRACE_MS;
  s = advanceIslandTimers(s, expiredAt);
  assert.deepEqual(selectIslandView(s, expiredAt), {
    kind: "open",
    status: "idle",
  });
  assert.equal(s.displayMedia.status, "idle");
  assert.equal(s.displayMedia.title, "");
  assert.equal(s.displayMedia.artist, "");
  assert.equal(s.displayCoverArt, null);
  assert.deepEqual(s.displayMedia.controls, {
    can_previous: false,
    can_play_pause: false,
    can_next: false,
  });

  // Pointer finally leaves -> normal idle view (date on top bar, hidden on other edges).
  s = reduceHoverChange(s, false, expiredAt + 500);
  assert.deepEqual(selectIslandView(s, expiredAt + 500, true, false, true), {
    kind: "date",
    status: "idle",
  });
  assert.deepEqual(selectIslandView(s, expiredAt + 500, true, false, false), {
    kind: "hidden",
    status: "idle",
  });

  // Pointing at the idle date pill does NOT open Hover.
  s = reduceHoverChange(s, true, expiredAt + 1000);
  assert.deepEqual(selectIslandView(s, expiredAt + 1000, true, false, true), {
    kind: "date",
    status: "idle",
  });
  assert.deepEqual(selectIslandView(s, expiredAt + 1000, true, false, false), {
    kind: "hidden",
    status: "idle",
  });
});

test("short idle gap when NOT hovered keeps showing last track without flashing hidden or peek", () => {
  const trackA = makeTrackPayload({
    title: "Song A",
    art_revision: 1,
  });
  const trackB = makeTrackPayload({
    title: "Song B",
    art_revision: 3,
    cover_art: "data:image/png;base64,BBBB",
  });

  let s = createInitialIslandState(0);
  s = reduceMediaPayload(s, trackA, 0);
  assert.deepEqual(selectIslandView(s, 0), { kind: "compact", status: "playing" });

  // Brief idle gap (1s) while unhovered -> stays compact showing Track A.
  s = reduceMediaPayload(s, { ...IDLE_MEDIA_PAYLOAD, art_revision: 2 }, 1000);
  assert.deepEqual(selectIslandView(s, 1000), { kind: "compact", status: "playing" });
  assert.deepEqual(selectIslandView(s, 1900), { kind: "compact", status: "playing" });
  assert.equal(s.displayMedia.title, "Song A");

  // New track arrives within grace -> updates title and art in place, stays compact permanently.
  s = reduceMediaPayload(s, trackB, 2000);
  assert.deepEqual(selectIslandView(s, 2000), { kind: "compact", status: "playing" });
  assert.deepEqual(selectIslandView(s, 10_000), { kind: "compact", status: "playing" });
  assert.equal(s.displayMedia.title, "Song B");

  // Real session loss when unhovered transitions cleanly to idle (date on top bar, hidden otherwise) after grace.
  s = reduceMediaPayload(s, { ...IDLE_MEDIA_PAYLOAD, art_revision: 5 }, 7000);
  assert.deepEqual(selectIslandView(s, 7000 + IDLE_GRACE_MS - 1), {
    kind: "compact",
    status: "playing",
  });
  s = advanceIslandTimers(s, 7000 + IDLE_GRACE_MS);
  assert.deepEqual(selectIslandView(s, 7000 + IDLE_GRACE_MS, true, false, true), {
    kind: "date",
    status: "idle",
  });
  assert.deepEqual(selectIslandView(s, 7000 + IDLE_GRACE_MS, true, false, false), {
    kind: "hidden",
    status: "idle",
  });
  assert.equal(s.displayMedia.title, "");
  assert.equal(s.displayCoverArt, null);
});

test("hovering during idle grace, direct track change in Hover, and Peek upgrade all behave consistently", () => {
  // 1. Direct track change while hovered (e.g. Spotify) updates in place and returns to compact on leave.
  const trackA = makeTrackPayload({ title: "Song A" });
  const trackB = makeTrackPayload({ title: "Song B" });
  const trackC = makeTrackPayload({ title: "Song C" });

  let s = createInitialIslandState(0);
  s = reduceMediaPayload(s, trackA, 0);
  assert.deepEqual(selectIslandView(s, 0), { kind: "compact", status: "playing" });

  s = reduceHoverChange(s, true, 500);
  assert.deepEqual(selectIslandView(s, 500), { kind: "open", status: "playing" });
  s = reduceMediaPayload(s, trackB, 1000);
  assert.deepEqual(selectIslandView(s, 1000), { kind: "open", status: "playing" });
  assert.equal(s.displayMedia.title, "Song B");

  s = reduceHoverChange(s, false, 1200);
  assert.deepEqual(selectIslandView(s, 1200), { kind: "compact", status: "playing" });

  s = reduceMediaPayload(s, trackC, 2000);
  assert.deepEqual(selectIslandView(s, 2000), { kind: "compact", status: "playing" });
  assert.equal(s.displayMedia.title, "Song C");

  // 2. Hovering collapsed notch during idle grace opens Hover with last track, then switches to
  //    nothing playing in-place when grace expires.
  s = advanceIslandTimers(s, 6000);
  s = reduceMediaPayload(s, { ...IDLE_MEDIA_PAYLOAD, art_revision: 10 }, 6000);
  s = reduceHoverChange(s, true, 6500);
  assert.deepEqual(selectIslandView(s, 6500), { kind: "open", status: "playing" });
  assert.equal(s.displayMedia.title, "Song C");
  s = advanceIslandTimers(s, 6000 + IDLE_GRACE_MS);
  assert.deepEqual(selectIslandView(s, 6000 + IDLE_GRACE_MS), {
    kind: "open",
    status: "idle",
  });
  assert.equal(s.displayMedia.title, "");

  // 3. New track starting while Hover shows nothing playing updates in place and returns to compact on leave.
  s = reduceMediaPayload(s, makeTrackPayload({ title: "Song D" }), 9000);
  assert.deepEqual(selectIslandView(s, 9000), { kind: "open", status: "playing" });
  assert.equal(s.displayMedia.title, "Song D");
  s = reduceHoverChange(s, false, 9500);
  assert.deepEqual(selectIslandView(s, 9500), { kind: "compact", status: "playing" });

  // 4. Starting media while idle upgrades cleanly to Hover if already hovered, and locks open past grace.
  let idleState = createInitialIslandState(0);
  idleState = reduceHoverChange(idleState, true, 100);
  assert.deepEqual(selectIslandView(idleState, 100, true, false, true), {
    kind: "date",
    status: "idle",
  });
  idleState = reduceMediaPayload(idleState, trackA, 200);
  assert.deepEqual(selectIslandView(idleState, 200, true, false, true), {
    kind: "open",
    status: "playing",
  });
  idleState = reduceMediaPayload(idleState, IDLE_MEDIA_PAYLOAD, 300);
  idleState = advanceIslandTimers(idleState, 300 + IDLE_GRACE_MS);
  assert.deepEqual(selectIslandView(idleState, 300 + IDLE_GRACE_MS, true, false, true), {
    kind: "open",
    status: "idle",
  });
});

test("cover art resync triggers when a track without art recovers after an idle gap", () => {
  let s = createInitialIslandState(0);
  s = reduceMediaPayload(
    s,
    makeTrackPayload({
      title: "Song A",
      art_revision: 1,
      cover_art: "data:image/png;base64,ART_A",
    }),
    0,
  );
  // Idle cleared art on backend (art_revision bumped to 2), held during grace.
  s = reduceMediaPayload(
    s,
    { ...IDLE_MEDIA_PAYLOAD, art_revision: 2, cover_art: null },
    1000,
  );
  assert.equal(s.displayCoverArt, "data:image/png;base64,ART_A");

  // Track B has no art, so backend omits cover_art with art_revision=2.
  s = reduceMediaPayload(
    s,
    makeTrackPayload({
      title: "Song B",
      art_revision: 2,
      cover_art: undefined,
    }),
    1500,
    true,
  );
  assert.equal(s.pendingResyncRevision, 2);

  // Resync snapshot arrives with explicit null cover_art -> clears stale art.
  s = reduceMediaPayload(
    s,
    makeTrackPayload({
      title: "Song B",
      art_revision: 2,
      cover_art: null,
    }),
    1550,
    false,
  );
  assert.equal(s.displayCoverArt, null);
  assert.equal(s.pendingResyncRevision, null);
});

test("formatMediaTime formats seconds, minutes, hours, and clamps invalid values", () => {
  assert.equal(formatMediaTime(-1000), "0:00");
  assert.equal(formatMediaTime(Number.NaN), "0:00");
  assert.equal(formatMediaTime(0), "0:00");
  assert.equal(formatMediaTime(999), "0:00");
  assert.equal(formatMediaTime(5000), "0:05");
  assert.equal(formatMediaTime(59999), "0:59");
  assert.equal(formatMediaTime(60000), "1:00");
  assert.equal(formatMediaTime(102000), "1:42");
  assert.equal(formatMediaTime(243000), "4:03");
  assert.equal(formatMediaTime(3599000), "59:59");
  assert.equal(formatMediaTime(3600000), "1:00:00");
  assert.equal(formatMediaTime(3725000), "1:02:05");
});

test("interpolatePositionMs advances while playing, holds when paused, and clamps to duration", () => {
  assert.equal(
    interpolatePositionMs(30_000, 120_000, 5_000, "playing", 1),
    35_000,
  );
  assert.equal(
    interpolatePositionMs(30_000, 120_000, 5_000, "playing", 1.5),
    37_500,
  );
  assert.equal(
    interpolatePositionMs(30_000, 120_000, 5_000, "paused", 1),
    30_000,
  );
  assert.equal(
    interpolatePositionMs(118_000, 120_000, 5_000, "playing", 1),
    120_000,
  );
  assert.equal(computeProgressPercent(60_000, 120_000), 50);
  assert.equal(computeProgressPercent(10_000, 0), 0);
});

test("formatMediaSubtitle joins artist and app without stray separators", () => {
  assert.equal(
    formatMediaSubtitle("Sample Artist", "YouTube Music"),
    "Sample Artist · YouTube Music",
  );
  assert.equal(formatMediaSubtitle("Sample Artist", ""), "Sample Artist");
  assert.equal(formatMediaSubtitle("", "Spotify"), "Spotify");
  assert.equal(formatMediaSubtitle("  ", "  "), "");
});

test("computeHitRectForView returns pill-aligned geometry across bar.height 24..64", () => {
  assert.deepEqual(computeCollapsedPillMetrics(24), { height: 14, radius: 7 });
  assert.deepEqual(computeCollapsedPillMetrics(30), { height: 20, radius: 10 });
  assert.deepEqual(computeCollapsedPillMetrics(DEFAULT_BAR_HEIGHT), { height: 28, radius: 10 });
  assert.deepEqual(computeCollapsedPillMetrics(64), { height: 54, radius: 10 });
  // Clamps out-of-range inputs safely.
  assert.deepEqual(computeCollapsedPillMetrics(10), { height: 14, radius: 7 });
  assert.deepEqual(computeCollapsedPillMetrics(99), { height: 54, radius: 10 });

  assert.deepEqual(computeHitRectForView("hidden", 480, 38), {
    x: 0,
    y: 0,
    width: 0,
    height: 0,
    radius: 0,
    expandsToOpen: false,
    isOpen: false,
  });
  assert.deepEqual(computeHitRectForView("date", 480, 38), {
    x: (480 - ISLAND_DATE_WIDTH) / 2,
    y: ISLAND_TOP_OFFSET,
    width: ISLAND_DATE_WIDTH,
    height: 28,
    radius: 10,
    expandsToOpen: false,
    isOpen: false,
  });
  assert.deepEqual(computeHitRectForView("compact", 480, 38), {
    x: (480 - ISLAND_COMPACT_WIDTH) / 2,
    y: ISLAND_TOP_OFFSET,
    width: ISLAND_COMPACT_WIDTH,
    height: 28,
    radius: 10,
    expandsToOpen: true,
    isOpen: false,
  });
  assert.deepEqual(computeHitRectForView("compact", 480, 24), {
    x: (480 - ISLAND_COMPACT_WIDTH) / 2,
    y: ISLAND_TOP_OFFSET,
    width: ISLAND_COMPACT_WIDTH,
    height: 14,
    radius: 7,
    expandsToOpen: true,
    isOpen: false,
  });
  assert.deepEqual(computeHitRectForView("compact", 480, 64), {
    x: (480 - ISLAND_COMPACT_WIDTH) / 2,
    y: ISLAND_TOP_OFFSET,
    width: ISLAND_COMPACT_WIDTH,
    height: 54,
    radius: 10,
    expandsToOpen: true,
    isOpen: false,
  });
  assert.deepEqual(computeHitRectForView("pill", 480, 38), {
    x: (480 - PILL_WIDTH) / 2,
    y: ISLAND_TOP_OFFSET,
    width: PILL_WIDTH,
    height: PILL_HEIGHT,
    radius: PILL_RADIUS,
    expandsToOpen: true,
    isOpen: false,
  });
  assert.deepEqual(computeHitRectForView("open", 480, 38), {
    x: (480 - ISLAND_OPEN_WIDTH) / 2,
    y: ISLAND_TOP_OFFSET,
    width: ISLAND_OPEN_WIDTH,
    height: ISLAND_OPEN_HEIGHT,
    radius: ISLAND_OPEN_RADIUS,
    expandsToOpen: true,
    isOpen: true,
  });
});

test("mergeCoverArt preserves cached art on omitted updates and requests resync on revision mismatch", () => {
  const art = "data:image/png;base64,AAAA";
  assert.deepEqual(
    mergeCoverArt(art, 2, {
      ...IDLE_MEDIA_PAYLOAD,
      status: "playing",
      art_revision: 2,
      cover_art: undefined,
    }),
    { coverArt: art, artRevision: 2, needsResync: false },
  );

  assert.deepEqual(
    mergeCoverArt(art, 2, {
      ...IDLE_MEDIA_PAYLOAD,
      status: "playing",
      art_revision: 3,
      cover_art: undefined,
    }),
    { coverArt: art, artRevision: 2, needsResync: true },
  );

  assert.deepEqual(
    mergeCoverArt(art, 2, {
      ...IDLE_MEDIA_PAYLOAD,
      status: "idle",
      art_revision: 3,
      cover_art: null,
    }),
    { coverArt: null, artRevision: 3, needsResync: false },
  );
});

test("skipping in playing A across idle -> paused B fallback keeps showing A and blocks controls to B", () => {
  const trackA1 = makeTrackPayload({
    title: "A Song 1",
    artist: "Artist A",
    app_name: "YouTube Music",
    source_app_id: "MSEdge",
    art_revision: 1,
    cover_art: "data:image/png;base64,ART_A1",
  });
  const idleGap = {
    ...IDLE_MEDIA_PAYLOAD,
    art_revision: 2,
    cover_art: null,
  };
  const pausedB = makeTrackPayload({
    status: "paused",
    title: "B Song",
    artist: "Artist B",
    app_name: "Spotify",
    source_app_id: "SpotifyAB.SpotifyMusic!Spotify",
    art_revision: 3,
    cover_art: "data:image/png;base64,ART_B",
  });
  const trackA2 = makeTrackPayload({
    title: "A Song 2",
    artist: "Artist A",
    app_name: "YouTube Music",
    source_app_id: "MSEdge",
    art_revision: 4,
    cover_art: "data:image/png;base64,ART_A2",
  });

  // Live trace in Hover: A playing -> idle -> 3ms later paused B -> 0.9s later playing A2.
  let s = createInitialIslandState(0);
  s = reduceMediaPayload(s, trackA1, 0);
  s = reduceHoverChange(s, true, 500);
  assert.equal(canSendMediaControl(s, 500), true);

  // User skips in A -> idle at t=1000.
  s = reduceMediaPayload(s, idleGap, 1000);
  assert.equal(s.displayMedia.title, "A Song 1");
  assert.equal(s.displayCoverArt, "data:image/png;base64,ART_A1");
  assert.equal(canSendMediaControl(s, 1000), false);

  // 3ms later Windows makes paused B current -> same grace, still shows A, controls blocked.
  s = reduceMediaPayload(s, pausedB, 1003);
  assert.deepEqual(selectIslandView(s, 1003), { kind: "open", status: "playing" });
  assert.equal(s.displayMedia.title, "A Song 1");
  assert.equal(s.displayMedia.app_name, "YouTube Music");
  assert.equal(s.displayCoverArt, "data:image/png;base64,ART_A1");
  assert.equal(s.idleSinceMs, 1000);
  assert.equal(nextIslandDeadlineMs(s, 1003), 1000 + IDLE_GRACE_MS);
  assert.equal(canSendMediaControl(s, 1500), false);

  // Another timeline/property tick from paused B must not push back the grace deadline.
  s = reduceMediaPayload(s, { ...pausedB, position_ms: 15_500, cover_art: undefined }, 1500);
  assert.equal(s.idleSinceMs, 1000);
  assert.equal(s.displayMedia.title, "A Song 1");
  assert.equal(canSendMediaControl(s, 1500), false);

  // 0.9s later A returns with the next track -> updates in place in Hover, controls re-enabled.
  s = reduceMediaPayload(s, trackA2, 1927);
  assert.deepEqual(selectIslandView(s, 1927), { kind: "open", status: "playing" });
  assert.equal(s.displayMedia.title, "A Song 2");
  assert.equal(s.displayCoverArt, "data:image/png;base64,ART_A2");
  assert.equal(s.idleSinceMs, null);
  assert.equal(canSendMediaControl(s, 1927), true);

  // Leaving Hover collapses to compact notch showing A Song 2.
  s = reduceHoverChange(s, false, 2300);
  assert.deepEqual(selectIslandView(s, 2300), { kind: "compact", status: "playing" });

  // Same trace when NOT hovered, and even if idle is coalesced directly into paused B.
  let u = createInitialIslandState(0);
  u = reduceMediaPayload(u, trackA1, 0);
  assert.deepEqual(selectIslandView(u, 0), { kind: "compact", status: "playing" });
  u = reduceMediaPayload(u, pausedB, 1000);
  assert.deepEqual(selectIslandView(u, 1000), { kind: "compact", status: "playing" });
  assert.equal(u.displayMedia.title, "A Song 1");
  assert.equal(canSendMediaControl(u, 1500), false);
  u = reduceMediaPayload(u, trackA2, 1900);
  assert.deepEqual(selectIslandView(u, 1900), { kind: "compact", status: "playing" });
  assert.equal(u.displayMedia.title, "A Song 2");
});

test("when A does not return within grace, fallback B becomes the real current session", () => {
  const trackA = makeTrackPayload({
    title: "A Song",
    app_name: "YouTube Music",
    source_app_id: "MSEdge",
    art_revision: 1,
    cover_art: "data:image/png;base64,ART_A",
  });
  const idleGap = {
    ...IDLE_MEDIA_PAYLOAD,
    art_revision: 2,
    cover_art: null,
  };
  const pausedB = makeTrackPayload({
    status: "paused",
    title: "B Song",
    artist: "Artist B",
    app_name: "Spotify",
    source_app_id: "SpotifyAB.SpotifyMusic!Spotify",
    art_revision: 3,
    cover_art: "data:image/png;base64,ART_B",
  });

  // Hovered: A closes -> idle -> paused B -> after 2s grace, Hover shows B and allows controlling B.
  let s = createInitialIslandState(0);
  s = reduceMediaPayload(s, trackA, 0);
  s = reduceHoverChange(s, true, 500);
  s = reduceMediaPayload(s, idleGap, 1000);
  s = reduceMediaPayload(s, pausedB, 1003);
  // Subsequent omitted-art update for B during grace preserves B's cover art.
  s = reduceMediaPayload(s, { ...pausedB, position_ms: 20_000, cover_art: undefined }, 1500);

  // Just before expiry: still showing A, controls still blocked.
  assert.equal(s.displayMedia.title, "A Song");
  assert.equal(canSendMediaControl(s, 1000 + IDLE_GRACE_MS - 1), false);

  // Grace expires at t=3000 -> B is now the real session with its art and controls.
  const expiredAt = 1000 + IDLE_GRACE_MS;
  s = advanceIslandTimers(s, expiredAt);
  assert.deepEqual(selectIslandView(s, expiredAt), { kind: "open", status: "paused" });
  assert.equal(s.displayMedia.title, "B Song");
  assert.equal(s.displayMedia.app_name, "Spotify");
  assert.equal(s.displayMedia.position_ms, 20_000);
  assert.equal(s.displayCoverArt, "data:image/png;base64,ART_B");
  assert.equal(s.idleSinceMs, null);
  assert.equal(canSendMediaControl(s, expiredAt), true);

  // Leaving Hover goes to paused compact notch (and paused pill when showTitle=false).
  s = reduceHoverChange(s, false, expiredAt + 300);
  assert.deepEqual(selectIslandView(s, expiredAt + 300), { kind: "compact", status: "paused" });
  assert.deepEqual(selectIslandView(s, expiredAt + 300, false), {
    kind: "pill",
    status: "paused",
  });

  // If B also disappears (back to idle) before grace expires, expiry transitions to idle.
  let bothClosed = createInitialIslandState(0);
  bothClosed = reduceMediaPayload(bothClosed, trackA, 0);
  bothClosed = reduceMediaPayload(bothClosed, idleGap, 1000);
  bothClosed = reduceMediaPayload(bothClosed, pausedB, 1003);
  bothClosed = reduceMediaPayload(bothClosed, { ...IDLE_MEDIA_PAYLOAD, art_revision: 4, cover_art: null }, 1500);
  assert.equal(bothClosed.idleSinceMs, 1000);
  bothClosed = advanceIslandTimers(bothClosed, 1000 + IDLE_GRACE_MS);
  assert.deepEqual(selectIslandView(bothClosed, 1000 + IDLE_GRACE_MS, true, false, true), {
    kind: "date",
    status: "idle",
  });
  assert.deepEqual(selectIslandView(bothClosed, 1000 + IDLE_GRACE_MS, true, false, false), {
    kind: "hidden",
    status: "idle",
  });
  assert.equal(bothClosed.displayMedia.status, "idle");
  assert.equal(bothClosed.displayCoverArt, null);
});

test("a different app that is actually playing takes over immediately", () => {
  const trackA = makeTrackPayload({
    title: "A Song",
    app_name: "YouTube Music",
    source_app_id: "MSEdge",
    art_revision: 1,
    cover_art: "data:image/png;base64,ART_A",
  });
  const pausedB = makeTrackPayload({
    status: "paused",
    title: "B Song",
    app_name: "Spotify",
    source_app_id: "SpotifyAB.SpotifyMusic!Spotify",
    art_revision: 3,
    cover_art: "data:image/png;base64,ART_B",
  });
  const playingB = makeTrackPayload({
    status: "playing",
    title: "B Song",
    app_name: "Spotify",
    source_app_id: "SpotifyAB.SpotifyMusic!Spotify",
    art_revision: 3,
    cover_art: undefined,
  });

  // 1. Direct takeover: playing A -> playing B takes over at once.
  let direct = createInitialIslandState(0);
  direct = reduceMediaPayload(direct, trackA, 0);
  direct = reduceMediaPayload(
    direct,
    { ...playingB, cover_art: "data:image/png;base64,ART_B" },
    500,
  );
  assert.equal(direct.displayMedia.title, "B Song");
  assert.equal(direct.displayMedia.app_name, "Spotify");
  assert.equal(direct.idleSinceMs, null);
  assert.equal(canSendMediaControl(direct, 500), true);

  // 2. During fallback grace: paused B starts playing -> takes over at once with B's cached art.
  let duringGrace = createInitialIslandState(0);
  duringGrace = reduceMediaPayload(duringGrace, trackA, 0);
  duringGrace = reduceHoverChange(duringGrace, true, 100);
  duringGrace = reduceMediaPayload(
    duringGrace,
    { ...IDLE_MEDIA_PAYLOAD, art_revision: 2, cover_art: null },
    1000,
  );
  duringGrace = reduceMediaPayload(duringGrace, pausedB, 1003);
  assert.equal(duringGrace.displayMedia.title, "A Song");
  assert.equal(canSendMediaControl(duringGrace, 1200), false);

  // B starts playing at t=1400 (with omitted cover_art at same art_revision=3) -> takes over at once!
  duringGrace = reduceMediaPayload(duringGrace, playingB, 1400);
  assert.deepEqual(selectIslandView(duringGrace, 1400), { kind: "open", status: "playing" });
  assert.equal(duringGrace.displayMedia.title, "B Song");
  assert.equal(duringGrace.displayMedia.app_name, "Spotify");
  assert.equal(duringGrace.displayCoverArt, "data:image/png;base64,ART_B");
  assert.equal(duringGrace.pendingResyncRevision, null);
  assert.equal(duringGrace.idleSinceMs, null);
  assert.equal(canSendMediaControl(duringGrace, 1400), true);
});

test("paused session just controlled in Hover is also shielded from fallback B during grace", () => {
  const pausedA = makeTrackPayload({
    status: "paused",
    title: "A Song 1",
    app_name: "YouTube Music",
    source_app_id: "MSEdge",
    art_revision: 1,
    cover_art: "data:image/png;base64,ART_A1",
  });
  const pausedB = makeTrackPayload({
    status: "paused",
    title: "B Song",
    app_name: "Spotify",
    source_app_id: "SpotifyAB.SpotifyMusic!Spotify",
    art_revision: 3,
    cover_art: "data:image/png;base64,ART_B",
  });
  const playingA2 = makeTrackPayload({
    status: "playing",
    title: "A Song 2",
    app_name: "YouTube Music",
    source_app_id: "MSEdge",
    art_revision: 4,
    cover_art: "data:image/png;base64,ART_A2",
  });

  let s = createInitialIslandState(0);
  s = reduceMediaPayload(s, pausedA, 0);
  s = reduceHoverChange(s, true, 500);

  // User clicks Next (or Play) on paused A in Hover at t=1000.
  assert.equal(canSendMediaControl(s, 1000), true);
  s = reduceHoverControl(s, 1000);

  // A drops -> idle at t=1050 -> Windows falls back to paused B at t=1053.
  s = reduceMediaPayload(s, { ...IDLE_MEDIA_PAYLOAD, art_revision: 2, cover_art: null }, 1050);
  s = reduceMediaPayload(s, pausedB, 1053);
  assert.equal(s.displayMedia.title, "A Song 1");
  assert.equal(s.idleSinceMs, 1050);
  assert.equal(canSendMediaControl(s, 1100), false);

  // A returns with next track at t=1900 -> updates in place.
  s = reduceMediaPayload(s, playingA2, 1900);
  assert.equal(s.displayMedia.title, "A Song 2");
  assert.equal(s.idleSinceMs, null);
  assert.equal(canSendMediaControl(s, 1900), true);

  // If A never returns after a Hover control on paused A, B appears once grace expires.
  let noReturn = createInitialIslandState(0);
  noReturn = reduceMediaPayload(noReturn, pausedA, 0);
  noReturn = reduceHoverChange(noReturn, true, 500);
  noReturn = reduceHoverControl(noReturn, 1000);
  noReturn = reduceMediaPayload(noReturn, pausedB, 1500);
  // Even past lastControlledAtMs + CONTROL_GRACE_MS (3000), ongoing grace still holds until 1500+2000.
  noReturn = reduceMediaPayload(noReturn, { ...pausedB, position_ms: 9000, cover_art: undefined }, 3100);
  assert.equal(noReturn.displayMedia.title, "A Song 1");
  noReturn = advanceIslandTimers(noReturn, 1500 + IDLE_GRACE_MS);
  assert.equal(noReturn.displayMedia.title, "B Song");
  assert.equal(canSendMediaControl(noReturn, 1500 + IDLE_GRACE_MS), true);
});

test("pausing A or deliberately switching from uncontrolled paused A to paused B is not delayed", () => {
  const playingA = makeTrackPayload({
    status: "playing",
    title: "A Song",
    app_name: "YouTube Music",
    source_app_id: "MSEdge",
    art_revision: 1,
    cover_art: "data:image/png;base64,ART_A",
  });
  const pausedA = { ...playingA, status: "paused" };
  const pausedB = makeTrackPayload({
    status: "paused",
    title: "B Song",
    app_name: "Spotify",
    source_app_id: "SpotifyAB.SpotifyMusic!Spotify",
    art_revision: 3,
    cover_art: "data:image/png;base64,ART_B",
  });

  // 1. User pauses A (same app) -> immediate, zero delay (even after Hover control).
  let s = createInitialIslandState(0);
  s = reduceMediaPayload(s, playingA, 0);
  s = reduceHoverChange(s, true, 500);
  s = reduceHoverControl(s, 1000);
  s = reduceMediaPayload(s, pausedA, 1020);
  assert.deepEqual(selectIslandView(s, 1020), { kind: "open", status: "paused" });
  assert.equal(s.displayMedia.status, "paused");
  assert.equal(s.idleSinceMs, null);

  // 2. Deliberate switch from paused A (not recently controlled) directly to paused B -> immediate!
  const afterControlWindow = 1000 + CONTROL_GRACE_MS + 100;
  s = reduceMediaPayload(s, pausedB, afterControlWindow);
  assert.equal(s.displayMedia.title, "B Song");
  assert.equal(s.displayMedia.app_name, "Spotify");
  assert.equal(s.displayCoverArt, "data:image/png;base64,ART_B");
  assert.equal(s.idleSinceMs, null);
  assert.equal(canSendMediaControl(s, afterControlWindow), true);

  // 3. Deliberate switch from uncontrolled paused A via brief idle -> paused B -> immediate!
  let viaIdle = createInitialIslandState(0);
  viaIdle = reduceMediaPayload(viaIdle, pausedA, 0);
  viaIdle = reduceMediaPayload(
    viaIdle,
    { ...IDLE_MEDIA_PAYLOAD, art_revision: 2, cover_art: null },
    1000,
  );
  viaIdle = reduceMediaPayload(viaIdle, pausedB, 1003);
  assert.equal(viaIdle.displayMedia.title, "B Song");
  assert.equal(viaIdle.displayMedia.app_name, "Spotify");
  assert.equal(viaIdle.idleSinceMs, null);
  assert.equal(canSendMediaControl(viaIdle, 1003), true);
});

test("sameMediaApp prefers source_app_id when present and falls back to trimmed app_name", () => {
  const a1 = makeTrackPayload({ app_name: "Browser", source_app_id: "MSEdge" });
  const a2 = makeTrackPayload({ app_name: "Browser", source_app_id: "Chrome" });
  const a3 = makeTrackPayload({ app_name: "Edge", source_app_id: " MSEdge " });
  const noId1 = makeTrackPayload({ app_name: " Spotify " });
  const noId2 = makeTrackPayload({ app_name: "Spotify" });
  const noId3 = makeTrackPayload({ app_name: "VLC" });

  assert.equal(sameMediaApp(a1, a2), false);
  assert.equal(sameMediaApp(a1, a3), true);
  assert.equal(sameMediaApp(noId1, noId2), true);
  assert.equal(sameMediaApp(noId1, noId3), false);
  assert.equal(sameMediaApp(IDLE_MEDIA_PAYLOAD, a1), false);
});

test("isSafeCoverArtUri accepts only inline base64 raster data URIs and rejects untrusted schemes/SVG", () => {
  assert.equal(isSafeCoverArtUri("data:image/png;base64,iVBORw0KGgo="), true);
  assert.equal(isSafeCoverArtUri("data:image/jpeg;base64,/9j/4AAQ"), true);
  assert.equal(isSafeCoverArtUri("data:image/webp;base64,UklGRg=="), true);
  assert.equal(isSafeCoverArtUri("data:image/gif;base64,R0lGODlh"), true);
  assert.equal(isSafeCoverArtUri("data:image/bmp;base64,Qk0="), true);

  assert.equal(isSafeCoverArtUri(null), false);
  assert.equal(isSafeCoverArtUri(undefined), false);
  assert.equal(isSafeCoverArtUri(""), false);
  assert.equal(isSafeCoverArtUri("data:image/svg+xml;base64,PHN2Zz48L3N2Zz4="), false);
  assert.equal(isSafeCoverArtUri("https://example.com/cover.png"), false);
  assert.equal(isSafeCoverArtUri("javascript:alert(1)"), false);
  assert.equal(isSafeCoverArtUri("data:image/png;base64,"), false);
  assert.equal(isSafeCoverArtUri("data:image/png;base64,not valid!"), false);
});

test("isWidgetMediaVisible shares track-skip grace and second-player fallback with the Island", () => {
  const trackA = makeTrackPayload({
    title: "Song A",
    app_name: "YouTube Music",
    source_app_id: "MSEdge",
  });
  const pausedB = makeTrackPayload({
    status: "paused",
    title: "Song B",
    app_name: "Spotify",
    source_app_id: "SpotifyAB.SpotifyMusic!Spotify",
  });

  let s = createInitialIslandState(0);
  assert.equal(isWidgetMediaVisible(s, 0), false);

  // Playing -> visible.
  s = reduceMediaPayload(s, trackA, 100);
  assert.equal(isWidgetMediaVisible(s, 100), true);
  assert.equal(formatMediaTitle(s.displayMedia), "Song A");

  // Brief idle gap during track skip -> stays visible with Song A inside 2s grace.
  s = reduceMediaPayload(s, IDLE_MEDIA_PAYLOAD, 1000);
  assert.equal(isWidgetMediaVisible(s, 1000 + IDLE_GRACE_MS - 1), true);
  assert.equal(s.displayMedia.title, "Song A");
  assert.equal(canSendMediaControl(s, 1500), false);

  // Fallback to paused B during grace -> stays on Song A until grace expires.
  s = reduceMediaPayload(s, pausedB, 1050);
  assert.equal(isWidgetMediaVisible(s, 2000), true);
  assert.equal(s.displayMedia.title, "Song A");

  // Grace expires -> switches to paused B (still visible because paused).
  const afterGrace = 1000 + IDLE_GRACE_MS;
  assert.equal(isWidgetMediaVisible(s, afterGrace), true);
  s = advanceIslandTimers(s, afterGrace);
  assert.equal(s.displayMedia.title, "Song B");

  // Real stop -> hidden after grace expires.
  s = reduceMediaPayload(s, IDLE_MEDIA_PAYLOAD, 5000);
  assert.equal(isWidgetMediaVisible(s, 5000 + IDLE_GRACE_MS - 1), true);
  assert.equal(isWidgetMediaVisible(s, 5000 + IDLE_GRACE_MS), false);
});

test("formatMediaTitle falls back cleanly when title or app is missing", () => {
  assert.equal(formatMediaTitle(IDLE_MEDIA_PAYLOAD), "nothing playing");
  assert.equal(
    formatMediaTitle(makeTrackPayload({ title: "Track", app_name: "App" })),
    "Track",
  );
  assert.equal(
    formatMediaTitle(makeTrackPayload({ title: "", app_name: "Spotify" })),
    "Spotify",
  );
  assert.equal(
    formatMediaTitle(makeTrackPayload({ title: "", app_name: "" })),
    "Now playing",
  );
});

test("nextProgressTickDelayMs aligns to whole seconds and stops at track end", () => {
  assert.equal(nextProgressTickDelayMs(1000, 60_000, 1), 1000);
  assert.equal(nextProgressTickDelayMs(1400, 60_000, 1), 616);
  assert.equal(nextProgressTickDelayMs(1500, 60_000, 2), 266);
  assert.equal(nextProgressTickDelayMs(60_000, 60_000, 1), null);
  assert.equal(nextProgressTickDelayMs(65_000, 60_000, 1), null);
  // Unknown duration (0) continues ticking cleanly.
  assert.equal(nextProgressTickDelayMs(12_250, 0, 1), 766);
});

test("widget clock and island date format HH:mm, Fri 11 Dec, midnight rollover, and minute-aligned delay", () => {
  // Friday, 11 December 2026 09:05:12.250 local time
  const sample = new Date(2026, 11, 11, 9, 5, 12, 250);
  assert.equal(formatClock(sample, "%H:%M"), "09:05");
  assert.equal(formatIslandShortDate(sample), "Fri 11 Dec");
  assert.equal(formatWidgetDate(sample), "Friday, 11 December");
  assert.equal(msUntilNextMinute(sample), (60 - 12) * 1000 - 250 + 50);

  // Midnight rollover updates short date without restart.
  const beforeMidnight = new Date(2026, 11, 11, 23, 59, 59, 950);
  const afterMidnight = new Date(2026, 11, 12, 0, 0, 0, 50);
  assert.equal(formatIslandShortDate(beforeMidnight), "Fri 11 Dec");
  assert.equal(formatIslandShortDate(afterMidnight), "Sat 12 Dec");
  assert.equal(msUntilNextMinute(beforeMidnight), 100);

  // Single-digit day has no leading zero.
  assert.equal(formatIslandShortDate(new Date(2026, 0, 5, 8, 0, 0)), "Mon 5 Jan");

  // Near minute boundary: never returns < 50ms.
  const endOfMinute = new Date(2026, 11, 11, 9, 5, 59, 999);
  assert.equal(msUntilNextMinute(endOfMinute), 51);
});

test("Island view priority: media > timer > date (top bar) / hidden (other edges)", () => {
  // No media + timer active -> timer beats both date (top bar) and hidden (other edges).
  assert.deepEqual(deriveIslandViewState("idle", false, false, true, true, true), {
    kind: "timer",
    status: "idle",
  });
  assert.deepEqual(deriveIslandViewState("idle", true, false, true, true, true), {
    kind: "timer",
    status: "idle",
  });
  assert.deepEqual(deriveIslandViewState("idle", false, false, true, true, false), {
    kind: "timer",
    status: "idle",
  });

  // No media + timer inactive -> date pill on top bar, hidden on other edges; pointing does nothing.
  assert.deepEqual(deriveIslandViewState("idle", false, false, true, false, true), {
    kind: "date",
    status: "idle",
  });
  assert.deepEqual(deriveIslandViewState("idle", true, false, true, false, true), {
    kind: "date",
    status: "idle",
  });
  assert.deepEqual(deriveIslandViewState("idle", false, false, true, false, false), {
    kind: "hidden",
    status: "idle",
  });
  assert.deepEqual(deriveIslandViewState("idle", true, false, true, false, false), {
    kind: "hidden",
    status: "idle",
  });

  // Media playing or paused ALWAYS beats timer and date (compact, pill, and Hover open).
  assert.deepEqual(deriveIslandViewState("playing", false, false, true, true, true), {
    kind: "compact",
    status: "playing",
  });
  assert.deepEqual(deriveIslandViewState("paused", false, false, true, true, false), {
    kind: "compact",
    status: "paused",
  });
  assert.deepEqual(deriveIslandViewState("playing", false, false, false, true, true), {
    kind: "pill",
    status: "playing",
  });
  assert.deepEqual(deriveIslandViewState("paused", false, false, false, true, false), {
    kind: "pill",
    status: "paused",
  });
  assert.deepEqual(deriveIslandViewState("playing", true, true, true, true, true), {
    kind: "open",
    status: "playing",
  });
  assert.deepEqual(deriveIslandViewState("paused", true, true, true, true, false), {
    kind: "open",
    status: "paused",
  });

  // Locked-open Hover stays open while pointer remains inside even after media disappears;
  // leaving Hover reveals the active timer pill.
  const trackA = makeTrackPayload({ title: "Song A", art_revision: 1 });
  let s = createInitialIslandState(0);
  s = reduceMediaPayload(s, trackA, 0);
  s = reduceHoverChange(s, true, 100);
  assert.deepEqual(selectIslandView(s, 100, true, true, true), {
    kind: "open",
    status: "playing",
  });

  // Media drops -> during 2s grace media still wins; after grace Hover stays open while hovered.
  s = reduceMediaPayload(s, { ...IDLE_MEDIA_PAYLOAD, art_revision: 2 }, 500);
  assert.deepEqual(selectIslandView(s, 500 + IDLE_GRACE_MS - 1, true, true, true), {
    kind: "open",
    status: "playing",
  });
  assert.deepEqual(selectIslandView(s, 500 + IDLE_GRACE_MS, true, true, true), {
    kind: "open",
    status: "idle",
  });

  // Pointer leaves Hover -> now timer takes over the Island.
  s = reduceHoverChange(s, false, 500 + IDLE_GRACE_MS + 100);
  assert.deepEqual(selectIslandView(s, 500 + IDLE_GRACE_MS + 100, true, true, true), {
    kind: "timer",
    status: "idle",
  });

  // Unhovered track-skip grace does not flicker to timer; real stop switches to timer after grace.
  let u = createInitialIslandState(0);
  u = reduceMediaPayload(u, trackA, 0);
  assert.deepEqual(selectIslandView(u, 0, true, true, true), {
    kind: "compact",
    status: "playing",
  });
  u = reduceMediaPayload(u, { ...IDLE_MEDIA_PAYLOAD, art_revision: 2 }, 1000);
  assert.deepEqual(selectIslandView(u, 1000 + IDLE_GRACE_MS - 1, true, true, true), {
    kind: "compact",
    status: "playing",
  });
  assert.deepEqual(selectIslandView(u, 1000 + IDLE_GRACE_MS, true, true, true), {
    kind: "timer",
    status: "idle",
  });

  // Media starting (or paused) immediately preempts the timer pill.
  u = reduceMediaPayload(u, makeTrackPayload({ status: "paused", title: "Paused Track" }), 4000);
  assert.deepEqual(selectIslandView(u, 4000, true, true, true), {
    kind: "compact",
    status: "paused",
  });

  // Timer hit rect covers the visible 190x28 pill aligned at y=5 (does not expand to Hover).
  assert.deepEqual(computeHitRectForView("timer", 480, 38), {
    x: 145,
    y: 5,
    width: 190,
    height: 28,
    radius: 10,
    expandsToOpen: false,
    isOpen: false,
  });
});

test("Island progress RAF loop and equaliser animation only run when visibly rendered", () => {
  const allViews = ["hidden", "date", "compact", "pill", "open", "timer"];

  // Progress RAF runs ONLY in open view while playing and document is visible.
  for (const kind of allViews) {
    assert.equal(
      shouldRunIslandProgressLoop(kind, "playing", "playing", true),
      kind === "open",
      `visible playing in ${kind}`,
    );
    assert.equal(
      shouldRunIslandProgressLoop(kind, "playing", "playing", false),
      false,
      `hidden document in ${kind}`,
    );
    assert.equal(
      shouldRunIslandProgressLoop(kind, "paused", "paused", true),
      false,
      `paused in ${kind}`,
    );
    assert.equal(
      shouldRunIslandProgressLoop(kind, "idle", "playing", true),
      false,
      `idle view status in ${kind}`,
    );
  }

  // Equaliser animation runs ONLY in compact or pill views while playing and document is visible.
  for (const kind of allViews) {
    assert.equal(
      shouldAnimateIslandEqualiser(kind, "playing", true),
      kind === "compact" || kind === "pill",
      `visible playing equaliser in ${kind}`,
    );
    assert.equal(
      shouldAnimateIslandEqualiser(kind, "playing", false),
      false,
      `hidden document equaliser in ${kind}`,
    );
    assert.equal(
      shouldAnimateIslandEqualiser(kind, "paused", true),
      false,
      `paused equaliser in ${kind}`,
    );
    assert.equal(
      shouldAnimateIslandEqualiser(kind, "idle", true),
      false,
      `idle equaliser in ${kind}`,
    );
  }
});
