import test from "node:test";
import assert from "node:assert/strict";
import {
  COMPACT_DURATION_MS,
  IDLE_MEDIA_PAYLOAD,
  computeHitRectForView,
  computeProgressPercent,
  deriveIslandViewState,
  formatMediaSubtitle,
  formatMediaTime,
  interpolatePositionMs,
  mergeCoverArt,
  sameTrackIdentity,
} from "../src/modules/media.ts";

test("deriveIslandViewState covers idle, playing, paused, hover, and 3s shrink", () => {
  assert.deepEqual(deriveIslandViewState("idle", false, null), {
    kind: "hidden",
    status: "idle",
  });
  assert.deepEqual(deriveIslandViewState("idle", true, null), {
    kind: "peek",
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
      kind: "line",
      status: "playing",
    },
  );
  assert.deepEqual(deriveIslandViewState("playing", false, null), {
    kind: "line",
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
      kind: "line",
      status: "paused",
    },
  );
  assert.deepEqual(deriveIslandViewState("paused", true, 5000), {
    kind: "open",
    status: "paused",
  });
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

test("computeHitRectForView returns top-centre hot zone when hidden/line and exact notch otherwise", () => {
  assert.deepEqual(computeHitRectForView("hidden", 480), {
    x: 130,
    y: 0,
    width: 220,
    height: 6,
    radius: 0,
  });
  assert.deepEqual(computeHitRectForView("line", 480), {
    x: 130,
    y: 0,
    width: 220,
    height: 6,
    radius: 0,
  });
  assert.deepEqual(computeHitRectForView("peek", 480), {
    x: 140,
    y: 0,
    width: 200,
    height: 30,
    radius: 15,
  });
  assert.deepEqual(computeHitRectForView("compact", 480), {
    x: 145,
    y: 0,
    width: 190,
    height: 30,
    radius: 15,
  });
  assert.deepEqual(computeHitRectForView("open", 480), {
    x: 60,
    y: 0,
    width: 360,
    height: 132,
    radius: 22,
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
