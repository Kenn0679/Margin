import test from "node:test";
import assert from "node:assert/strict";
import {
  CONTROL_GRACE_MS,
  IDLE_GRACE_MS,
  IDLE_MEDIA_PAYLOAD,
  advanceMediaTimers,
  canSendMediaControl,
  computeProgressPercent,
  createInitialMediaState,
  formatMediaSubtitle,
  formatMediaTime,
  formatMediaTitle,
  interpolatePositionMs,
  isSafeCoverArtUri,
  isWidgetMediaVisible,
  mergeCoverArt,
  nextMediaDeadlineMs,
  nextProgressTickDelayMs,
  reduceMediaControl,
  reduceMediaPayload,
  sameMediaApp,
} from "../src/modules/media.ts";
import {
  formatClock,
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

test("Now playing widget track-skip grace and second-player fallback preserve track across brief gaps", () => {
  const trackA = makeTrackPayload({
    title: "Song A",
    app_name: "YouTube Music",
    source_app_id: "MSEdge",
    art_revision: 1,
    cover_art: "data:image/png;base64,ART_A",
  });
  const pausedB = makeTrackPayload({
    status: "paused",
    title: "Song B",
    app_name: "Spotify",
    source_app_id: "SpotifyAB.SpotifyMusic!Spotify",
    art_revision: 3,
    cover_art: "data:image/png;base64,ART_B",
  });

  let s = createInitialMediaState(0);
  assert.equal(isWidgetMediaVisible(s, 0), false);

  s = reduceMediaPayload(s, trackA, 100);
  assert.equal(isWidgetMediaVisible(s, 100), true);
  assert.equal(formatMediaTitle(s.displayMedia), "Song A");

  // Brief idle gap during track skip -> stays visible with Song A inside 2s grace.
  s = reduceMediaPayload(s, { ...IDLE_MEDIA_PAYLOAD, art_revision: 2 }, 1000);
  assert.equal(isWidgetMediaVisible(s, 1000 + IDLE_GRACE_MS - 1), true);
  assert.equal(s.displayMedia.title, "Song A");
  assert.equal(nextMediaDeadlineMs(s, 1500), 1000 + IDLE_GRACE_MS);
  assert.equal(canSendMediaControl(s, 1500), false);

  // Fallback to paused B during grace -> stays on Song A until grace expires.
  s = reduceMediaPayload(s, pausedB, 1050);
  assert.equal(isWidgetMediaVisible(s, 2000), true);
  assert.equal(s.displayMedia.title, "Song A");

  // Grace expires -> switches to paused B.
  const afterGrace = 1000 + IDLE_GRACE_MS;
  assert.equal(isWidgetMediaVisible(s, afterGrace), true);
  s = advanceMediaTimers(s, afterGrace);
  assert.equal(s.displayMedia.title, "Song B");
  assert.equal(canSendMediaControl(s, afterGrace), true);

  // Real stop -> hidden after grace expires.
  s = reduceMediaPayload(s, IDLE_MEDIA_PAYLOAD, 5000);
  assert.equal(isWidgetMediaVisible(s, 5000 + IDLE_GRACE_MS - 1), true);
  assert.equal(isWidgetMediaVisible(s, 5000 + IDLE_GRACE_MS), false);
});

test("recently controlled paused session is shielded from fallback B, uncontrolled switch is immediate", () => {
  const pausedA = makeTrackPayload({
    status: "paused",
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

  let s = createInitialMediaState(0);
  s = reduceMediaPayload(s, pausedA, 0);
  s = reduceMediaControl(s, 1000);
  s = reduceMediaPayload(s, pausedB, 1500);
  assert.equal(s.displayMedia.title, "A Song");
  assert.equal(canSendMediaControl(s, 1600), false);

  s = advanceMediaTimers(s, 1500 + IDLE_GRACE_MS);
  assert.equal(s.displayMedia.title, "B Song");

  // Uncontrolled paused switch after CONTROL_GRACE_MS is immediate.
  let direct = createInitialMediaState(0);
  direct = reduceMediaPayload(direct, pausedA, 0);
  direct = reduceMediaPayload(direct, pausedB, CONTROL_GRACE_MS + 100);
  assert.equal(direct.displayMedia.title, "B Song");
  assert.equal(direct.idleSinceMs, null);
});

test("cover art resync, mergeCoverArt, and isSafeCoverArtUri validate safely", () => {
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

  assert.equal(isSafeCoverArtUri("data:image/png;base64,iVBORw0KGgo="), true);
  assert.equal(isSafeCoverArtUri("data:image/jpeg;base64,/9j/4AAQ"), true);
  assert.equal(isSafeCoverArtUri("data:image/webp;base64,UklGRg=="), true);
  assert.equal(isSafeCoverArtUri("data:image/svg+xml;base64,PHN2Zz48L3N2Zz4="), false);
  assert.equal(isSafeCoverArtUri("https://example.com/cover.png"), false);
  assert.equal(isSafeCoverArtUri(null), false);
});

test("media formatting, interpolation, sameMediaApp, and widget clock formatting match spec", () => {
  assert.equal(formatMediaTime(-1000), "0:00");
  assert.equal(formatMediaTime(0), "0:00");
  assert.equal(formatMediaTime(102000), "1:42");
  assert.equal(formatMediaTime(3725000), "1:02:05");

  assert.equal(interpolatePositionMs(30_000, 120_000, 5_000, "playing", 1.5), 37_500);
  assert.equal(interpolatePositionMs(30_000, 120_000, 5_000, "paused", 1), 30_000);
  assert.equal(computeProgressPercent(60_000, 120_000), 50);
  assert.equal(computeProgressPercent(10_000, 0), 0);

  assert.equal(formatMediaSubtitle("Sample Artist", "YouTube Music"), "Sample Artist · YouTube Music");
  assert.equal(formatMediaSubtitle("Sample Artist", ""), "Sample Artist");
  assert.equal(formatMediaSubtitle("", "Spotify"), "Spotify");
  assert.equal(formatMediaTitle(IDLE_MEDIA_PAYLOAD), "nothing playing");
  assert.equal(formatMediaTitle(makeTrackPayload({ title: "", app_name: "Spotify" })), "Spotify");

  assert.equal(
    sameMediaApp(
      makeTrackPayload({ source_app_id: "MSEdge" }),
      makeTrackPayload({ source_app_id: "Chrome" }),
    ),
    false,
  );
  assert.equal(
    sameMediaApp(
      makeTrackPayload({ source_app_id: "MSEdge" }),
      makeTrackPayload({ source_app_id: " MSEdge " }),
    ),
    true,
  );

  assert.equal(nextProgressTickDelayMs(1000, 60_000, 1), 1000);
  assert.equal(nextProgressTickDelayMs(1400, 60_000, 1), 616);
  assert.equal(nextProgressTickDelayMs(60_000, 60_000, 1), null);

  const sample = new Date(2026, 11, 11, 9, 5, 12, 250);
  assert.equal(formatClock(sample, "%H:%M"), "09:05");
  assert.equal(formatWidgetDate(sample), "Friday, 11 December");
  assert.equal(msUntilNextMinute(sample), (60 - 12) * 1000 - 250 + 50);
});
