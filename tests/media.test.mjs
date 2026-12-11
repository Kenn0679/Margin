import test from "node:test";
import assert from "node:assert/strict";
import {
  COMPACT_DURATION_MS,
  CONTROL_GRACE_MS,
  IDLE_GRACE_MS,
  IDLE_MEDIA_PAYLOAD,
  PILL_HEIGHT,
  PILL_RADIUS,
  PILL_WIDTH,
  advanceIslandTimers,
  canSendMediaControl,
  computeHitRectForView,
  computeProgressPercent,
  createInitialIslandState,
  deriveIslandViewState,
  formatMediaSubtitle,
  formatMediaTime,
  interpolatePositionMs,
  mergeCoverArt,
  nextIslandDeadlineMs,
  reduceHoverChange,
  reduceHoverControl,
  reduceMediaPayload,
  sameMediaApp,
  sameTrackIdentity,
  selectIslandView,
} from "../src/modules/media.ts";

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
    reveal_seq: 1,
    reveal_elapsed_ms: 0,
    art_revision: 1,
    cover_art: "data:image/png;base64,AAAA",
    ...overrides,
  };
}

test("deriveIslandViewState covers idle, playing, paused, hover, 3s compact->pill, and open lock", () => {
  assert.deepEqual(deriveIslandViewState("idle", false, null), {
    kind: "hidden",
    status: "idle",
  });
  assert.deepEqual(deriveIslandViewState("idle", true, null), {
    kind: "peek",
    status: "idle",
  });
  assert.deepEqual(deriveIslandViewState("idle", true, null, true), {
    kind: "open",
    status: "idle",
  });

  assert.deepEqual(deriveIslandViewState("playing", false, 0), {
    kind: "compact",
    status: "playing",
  });
  assert.deepEqual(
    deriveIslandViewState("playing", false, COMPACT_DURATION_MS - 1),
    {
      kind: "compact",
      status: "playing",
    },
  );
  assert.deepEqual(
    deriveIslandViewState("playing", false, COMPACT_DURATION_MS),
    {
      kind: "pill",
      status: "playing",
    },
  );
  assert.deepEqual(deriveIslandViewState("playing", false, null), {
    kind: "pill",
    status: "playing",
  });
  assert.deepEqual(deriveIslandViewState("playing", true, 5000), {
    kind: "open",
    status: "playing",
  });

  assert.deepEqual(deriveIslandViewState("paused", false, 1500), {
    kind: "compact",
    status: "paused",
  });
  assert.deepEqual(
    deriveIslandViewState("paused", false, COMPACT_DURATION_MS),
    {
      kind: "pill",
      status: "paused",
    },
  );
  assert.deepEqual(deriveIslandViewState("paused", true, 5000), {
    kind: "open",
    status: "paused",
  });
});

test("skipping in Hover across a ~1s idle gap stays Hover, updates in place, and skips 3s notch on leave", () => {
  const trackA = makeTrackPayload({
    title: "Song A",
    reveal_seq: 1,
    reveal_elapsed_ms: 5000,
    art_revision: 1,
    cover_art: "data:image/png;base64,ART_A",
  });
  const idleGap = {
    ...IDLE_MEDIA_PAYLOAD,
    reveal_seq: 1,
    art_revision: 2,
    cover_art: null,
  };
  const trackB = makeTrackPayload({
    title: "Song B",
    artist: "Artist B",
    reveal_seq: 2,
    reveal_elapsed_ms: 0,
    art_revision: 3,
    cover_art: "data:image/png;base64,ART_B",
  });

  // Playing Song A in collapsed pill, then user hovers -> Hover opens.
  let s = createInitialIslandState(0);
  s = reduceMediaPayload(s, trackA, 0);
  assert.deepEqual(selectIslandView(s, 0), { kind: "pill", status: "playing" });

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

  // Pointer leaves Hover 500ms later -> Song B was already seen in Hover, so go straight to pill.
  s = reduceHoverChange(s, false, 2650);
  assert.deepEqual(selectIslandView(s, 2650), { kind: "pill", status: "playing" });
});

test("real session loss past grace keeps Hover open with nothing playing and disabled buttons, no stale track", () => {
  const trackA = makeTrackPayload({
    title: "Song A",
    reveal_seq: 1,
    reveal_elapsed_ms: 5000,
    art_revision: 1,
    cover_art: "data:image/png;base64,ART_A",
  });
  const idlePayload = {
    ...IDLE_MEDIA_PAYLOAD,
    reveal_seq: 1,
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

  // Pointer finally leaves -> normal idle view (hidden).
  s = reduceHoverChange(s, false, expiredAt + 500);
  assert.deepEqual(selectIslandView(s, expiredAt + 500), {
    kind: "hidden",
    status: "idle",
  });

  // Re-entering top-centre hot zone while idle opens peek (200x30), not Hover.
  s = reduceHoverChange(s, true, expiredAt + 1000);
  assert.deepEqual(selectIslandView(s, expiredAt + 1000), {
    kind: "peek",
    status: "idle",
  });
});

test("short idle gap when NOT hovered keeps showing last track without flashing hidden or peek", () => {
  const trackA = makeTrackPayload({
    title: "Song A",
    reveal_seq: 1,
    reveal_elapsed_ms: 5000,
    art_revision: 1,
  });
  const trackB = makeTrackPayload({
    title: "Song B",
    reveal_seq: 2,
    reveal_elapsed_ms: 0,
    art_revision: 3,
    cover_art: "data:image/png;base64,BBBB",
  });

  let s = createInitialIslandState(0);
  s = reduceMediaPayload(s, trackA, 0);
  assert.deepEqual(selectIslandView(s, 0), { kind: "pill", status: "playing" });

  // Brief idle gap (1s) while unhovered -> stays pill showing Track A.
  s = reduceMediaPayload(s, { ...IDLE_MEDIA_PAYLOAD, art_revision: 2 }, 1000);
  assert.deepEqual(selectIslandView(s, 1000), { kind: "pill", status: "playing" });
  assert.deepEqual(selectIslandView(s, 1900), { kind: "pill", status: "playing" });
  assert.equal(s.displayMedia.title, "Song A");

  // New track arrives within grace -> triggers the 3s compact song notch, then shrinks to pill.
  s = reduceMediaPayload(s, trackB, 2000);
  assert.deepEqual(selectIslandView(s, 2000), { kind: "compact", status: "playing" });
  assert.deepEqual(selectIslandView(s, 4999), { kind: "compact", status: "playing" });
  s = advanceIslandTimers(s, 5000);
  assert.deepEqual(selectIslandView(s, 5000), { kind: "pill", status: "playing" });

  // Same track resuming after a brief glitch does NOT spuriously re-trigger compact.
  s = reduceMediaPayload(s, { ...IDLE_MEDIA_PAYLOAD, art_revision: 4 }, 6000);
  s = reduceMediaPayload(s, { ...trackB, reveal_seq: 3, reveal_elapsed_ms: 0 }, 6500);
  assert.deepEqual(selectIslandView(s, 6500), { kind: "pill", status: "playing" });

  // Real session loss when unhovered transitions cleanly to hidden after grace with no stale track.
  s = reduceMediaPayload(s, { ...IDLE_MEDIA_PAYLOAD, art_revision: 5 }, 7000);
  assert.deepEqual(selectIslandView(s, 7000 + IDLE_GRACE_MS - 1), {
    kind: "pill",
    status: "playing",
  });
  s = advanceIslandTimers(s, 7000 + IDLE_GRACE_MS);
  assert.deepEqual(selectIslandView(s, 7000 + IDLE_GRACE_MS), {
    kind: "hidden",
    status: "idle",
  });
  assert.equal(s.displayMedia.title, "");
  assert.equal(s.displayCoverArt, null);
});

test("hovering during idle grace, direct track change in Hover, and Peek upgrade all behave consistently", () => {
  // 1. Direct track change while hovered (e.g. Spotify) does not trigger compact on leave,
  //    but a subsequent track change after leaving DOES trigger compact.
  const trackA = makeTrackPayload({ title: "Song A", reveal_seq: 1, reveal_elapsed_ms: 0 });
  const trackB = makeTrackPayload({ title: "Song B", reveal_seq: 2, reveal_elapsed_ms: 0 });
  const trackC = makeTrackPayload({ title: "Song C", reveal_seq: 3, reveal_elapsed_ms: 0 });

  let s = createInitialIslandState(0);
  s = reduceMediaPayload(s, trackA, 0);
  assert.deepEqual(selectIslandView(s, 0), { kind: "compact", status: "playing" });

  // Hover during Song A's compact notch -> sees Song A, then Song B arrives in Hover.
  s = reduceHoverChange(s, true, 500);
  assert.deepEqual(selectIslandView(s, 500), { kind: "open", status: "playing" });
  s = reduceMediaPayload(s, trackB, 1000);
  assert.deepEqual(selectIslandView(s, 1000), { kind: "open", status: "playing" });

  // Leave Hover -> straight to pill (Song B was seen in Hover).
  s = reduceHoverChange(s, false, 1200);
  assert.deepEqual(selectIslandView(s, 1200), { kind: "pill", status: "playing" });

  // Track C arrives after leaving -> shows 3s compact notch!
  s = reduceMediaPayload(s, trackC, 2000);
  assert.deepEqual(selectIslandView(s, 2000), { kind: "compact", status: "playing" });

  // 2. Hovering pill during idle grace opens Hover with last track, then switches to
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

  // 3. New track starting while Hover shows nothing playing updates in place and skips compact on leave.
  s = reduceMediaPayload(
    s,
    makeTrackPayload({ title: "Song D", reveal_seq: 4, reveal_elapsed_ms: 0 }),
    9000,
  );
  assert.deepEqual(selectIslandView(s, 9000), { kind: "open", status: "playing" });
  assert.equal(s.displayMedia.title, "Song D");
  s = reduceHoverChange(s, false, 9500);
  assert.deepEqual(selectIslandView(s, 9500), { kind: "pill", status: "playing" });

  // 4. Peek while idle upgrades to Hover when media starts, and locks open past grace.
  let idleState = createInitialIslandState(0);
  idleState = reduceHoverChange(idleState, true, 100);
  assert.deepEqual(selectIslandView(idleState, 100), { kind: "peek", status: "idle" });
  idleState = reduceMediaPayload(idleState, trackA, 200);
  assert.deepEqual(selectIslandView(idleState, 200), { kind: "open", status: "playing" });
  idleState = reduceMediaPayload(idleState, IDLE_MEDIA_PAYLOAD, 300);
  idleState = advanceIslandTimers(idleState, 300 + IDLE_GRACE_MS);
  assert.deepEqual(selectIslandView(idleState, 300 + IDLE_GRACE_MS), {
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
      reveal_seq: 2,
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
      reveal_seq: 2,
      art_revision: 2,
      cover_art: null,
    }),
    1550,
    false,
  );
  assert.equal(s.displayCoverArt, null);
  assert.equal(s.pendingResyncRevision, null);
});

test("sameTrackIdentity compares trimmed appName, title, and artist", () => {
  const track = { appName: "Spotify", title: "Night Drive", artist: "Sample" };
  assert.equal(sameTrackIdentity(null, null), true);
  assert.equal(sameTrackIdentity(track, null), false);
  assert.equal(sameTrackIdentity(null, track), false);
  assert.equal(
    sameTrackIdentity(track, {
      appName: " Spotify ",
      title: "Night Drive  ",
      artist: " Sample",
    }),
    true,
  );
  assert.equal(
    sameTrackIdentity(track, { ...track, title: "Day Drive" }),
    false,
  );
  assert.equal(
    sameTrackIdentity(track, { ...track, artist: "Other Artist" }),
    false,
  );
  assert.equal(
    sameTrackIdentity(track, { ...track, appName: "YouTube Music" }),
    false,
  );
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

test("computeHitRectForView returns small 64x18 pill hit target and exact notch shapes", () => {
  assert.deepEqual(computeHitRectForView("hidden", 480), {
    x: 130,
    y: 0,
    width: 220,
    height: 6,
    radius: 0,
    includeHotZone: true,
    expandsToOpen: false,
  });
  assert.deepEqual(computeHitRectForView("peek", 480), {
    x: 140,
    y: 0,
    width: 200,
    height: 30,
    radius: 15,
    includeHotZone: true,
    expandsToOpen: false,
  });
  assert.deepEqual(computeHitRectForView("compact", 480), {
    x: 145,
    y: 0,
    width: 190,
    height: 30,
    radius: 15,
    includeHotZone: false,
    expandsToOpen: true,
  });
  assert.deepEqual(computeHitRectForView("pill", 480), {
    x: (480 - PILL_WIDTH) / 2,
    y: 0,
    width: PILL_WIDTH,
    height: PILL_HEIGHT,
    radius: PILL_RADIUS,
    includeHotZone: false,
    expandsToOpen: true,
  });
  assert.deepEqual(computeHitRectForView("open", 480), {
    x: 60,
    y: 0,
    width: 360,
    height: 132,
    radius: 22,
    includeHotZone: false,
    expandsToOpen: true,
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
    reveal_seq: 1,
    reveal_elapsed_ms: 5000,
    art_revision: 1,
    cover_art: "data:image/png;base64,ART_A1",
  });
  const idleGap = {
    ...IDLE_MEDIA_PAYLOAD,
    reveal_seq: 1,
    art_revision: 2,
    cover_art: null,
  };
  const pausedB = makeTrackPayload({
    status: "paused",
    title: "B Song",
    artist: "Artist B",
    app_name: "Spotify",
    source_app_id: "SpotifyAB.SpotifyMusic!Spotify",
    reveal_seq: 2,
    reveal_elapsed_ms: 0,
    art_revision: 3,
    cover_art: "data:image/png;base64,ART_B",
  });
  const trackA2 = makeTrackPayload({
    title: "A Song 2",
    artist: "Artist A",
    app_name: "YouTube Music",
    source_app_id: "MSEdge",
    reveal_seq: 3,
    reveal_elapsed_ms: 0,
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

  // Leaving Hover skips 3s compact because A Song 2 was already seen in Hover.
  s = reduceHoverChange(s, false, 2300);
  assert.deepEqual(selectIslandView(s, 2300), { kind: "pill", status: "playing" });

  // Same trace when NOT hovered, and even if idle is coalesced directly into paused B.
  let u = createInitialIslandState(0);
  u = reduceMediaPayload(u, trackA1, 0);
  assert.deepEqual(selectIslandView(u, 0), { kind: "pill", status: "playing" });
  u = reduceMediaPayload(u, pausedB, 1000);
  assert.deepEqual(selectIslandView(u, 1000), { kind: "pill", status: "playing" });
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
    reveal_seq: 1,
    reveal_elapsed_ms: 5000,
    art_revision: 1,
    cover_art: "data:image/png;base64,ART_A",
  });
  const idleGap = {
    ...IDLE_MEDIA_PAYLOAD,
    reveal_seq: 1,
    art_revision: 2,
    cover_art: null,
  };
  const pausedB = makeTrackPayload({
    status: "paused",
    title: "B Song",
    artist: "Artist B",
    app_name: "Spotify",
    source_app_id: "SpotifyAB.SpotifyMusic!Spotify",
    reveal_seq: 2,
    reveal_elapsed_ms: 0,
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

  // Leaving Hover goes straight to paused pill (B was seen in Hover).
  s = reduceHoverChange(s, false, expiredAt + 300);
  assert.deepEqual(selectIslandView(s, expiredAt + 300), { kind: "pill", status: "paused" });

  // If B also disappears (back to idle) before grace expires, expiry transitions to idle.
  let bothClosed = createInitialIslandState(0);
  bothClosed = reduceMediaPayload(bothClosed, trackA, 0);
  bothClosed = reduceMediaPayload(bothClosed, idleGap, 1000);
  bothClosed = reduceMediaPayload(bothClosed, pausedB, 1003);
  bothClosed = reduceMediaPayload(bothClosed, { ...IDLE_MEDIA_PAYLOAD, art_revision: 4, cover_art: null }, 1500);
  assert.equal(bothClosed.idleSinceMs, 1000);
  bothClosed = advanceIslandTimers(bothClosed, 1000 + IDLE_GRACE_MS);
  assert.deepEqual(selectIslandView(bothClosed, 1000 + IDLE_GRACE_MS), {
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
    reveal_seq: 2,
    art_revision: 3,
    cover_art: "data:image/png;base64,ART_B",
  });
  const playingB = makeTrackPayload({
    status: "playing",
    title: "B Song",
    app_name: "Spotify",
    source_app_id: "SpotifyAB.SpotifyMusic!Spotify",
    reveal_seq: 3,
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
    reveal_seq: 1,
    reveal_elapsed_ms: 5000,
    art_revision: 1,
    cover_art: "data:image/png;base64,ART_A1",
  });
  const pausedB = makeTrackPayload({
    status: "paused",
    title: "B Song",
    app_name: "Spotify",
    source_app_id: "SpotifyAB.SpotifyMusic!Spotify",
    reveal_seq: 2,
    art_revision: 3,
    cover_art: "data:image/png;base64,ART_B",
  });
  const playingA2 = makeTrackPayload({
    status: "playing",
    title: "A Song 2",
    app_name: "YouTube Music",
    source_app_id: "MSEdge",
    reveal_seq: 3,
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
    reveal_seq: 1,
    reveal_elapsed_ms: 5000,
    art_revision: 1,
    cover_art: "data:image/png;base64,ART_A",
  });
  const pausedA = { ...playingA, status: "paused" };
  const pausedB = makeTrackPayload({
    status: "paused",
    title: "B Song",
    app_name: "Spotify",
    source_app_id: "SpotifyAB.SpotifyMusic!Spotify",
    reveal_seq: 2,
    reveal_elapsed_ms: 0,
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
