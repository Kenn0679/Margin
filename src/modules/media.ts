export type PlaybackState = "idle" | "playing" | "paused";
export type MediaAction = "previous" | "play_pause" | "next";
export type IslandViewKind = "hidden" | "peek" | "compact" | "line" | "open";

export interface MediaControls {
  can_previous: boolean;
  can_play_pause: boolean;
  can_next: boolean;
}

export interface MediaPayload {
  status: PlaybackState;
  title: string;
  artist: string;
  app_name: string;
  position_ms: number;
  duration_ms: number;
  playback_rate: number;
  controls: MediaControls;
  reveal_seq: number;
  reveal_elapsed_ms: number | null;
  art_revision: number;
  cover_art?: string | null;
}

export interface TrackIdentity {
  appName: string;
  title: string;
  artist: string;
}

export interface IslandViewState {
  kind: IslandViewKind;
  status: PlaybackState;
}

export interface NotchHitRect {
  x: number;
  y: number;
  width: number;
  height: number;
  radius: number;
}

export const COMPACT_DURATION_MS = 3000;
export const CLOSE_DELAY_MS = 300;
export const HOT_ZONE_WIDTH = 220;
export const HOT_ZONE_HEIGHT = 6;

export const IDLE_MEDIA_PAYLOAD: MediaPayload = {
  status: "idle",
  title: "",
  artist: "",
  app_name: "",
  position_ms: 0,
  duration_ms: 0,
  playback_rate: 1,
  controls: {
    can_previous: false,
    can_play_pause: false,
    can_next: false,
  },
  reveal_seq: 0,
  reveal_elapsed_ms: null,
  art_revision: 0,
  cover_art: null,
};

/**
 * Pure state machine for the island notch view given playback status, pointer hover,
 * and milliseconds elapsed since the last play start or track identity change.
 */
export function deriveIslandViewState(
  status: PlaybackState,
  hovered: boolean,
  elapsedSinceChangeMs: number | null,
): IslandViewState {
  if (status === "idle") {
    return {
      kind: hovered ? "peek" : "hidden",
      status,
    };
  }

  if (hovered) {
    return {
      kind: "open",
      status,
    };
  }

  if (
    elapsedSinceChangeMs !== null &&
    Number.isFinite(elapsedSinceChangeMs) &&
    elapsedSinceChangeMs >= 0 &&
    elapsedSinceChangeMs < COMPACT_DURATION_MS
  ) {
    return {
      kind: "compact",
      status,
    };
  }

  return {
    kind: "line",
    status,
  };
}

/**
 * Compares two optional track identities using normalized (trimmed) fields so
 * repeated property or timeline events do not count as a track change.
 */
export function sameTrackIdentity(
  a: TrackIdentity | null,
  b: TrackIdentity | null,
): boolean {
  if (a === null && b === null) return true;
  if (a === null || b === null) return false;
  return (
    a.appName.trim() === b.appName.trim() &&
    a.title.trim() === b.title.trim() &&
    a.artist.trim() === b.artist.trim()
  );
}

/**
 * Formats media position/duration in milliseconds as `M:SS` or `H:MM:SS`.
 */
export function formatMediaTime(ms: number): string {
  if (!Number.isFinite(ms) || ms <= 0) {
    return "0:00";
  }
  const totalSeconds = Math.floor(ms / 1000);
  const hours = Math.floor(totalSeconds / 3600);
  const minutes = Math.floor((totalSeconds % 3600) / 60);
  const seconds = totalSeconds % 60;
  const ss = String(seconds).padStart(2, "0");
  if (hours > 0) {
    const mm = String(minutes).padStart(2, "0");
    return `${hours}:${mm}:${ss}`;
  }
  return `${minutes}:${ss}`;
}

/**
 * Advances playback position smoothly while playing without high-rate Rust polling.
 */
export function interpolatePositionMs(
  positionMs: number,
  durationMs: number,
  elapsedSinceSyncMs: number,
  status: PlaybackState,
  playbackRate: number,
): number {
  const base = Number.isFinite(positionMs) && positionMs > 0 ? positionMs : 0;
  const dur = Number.isFinite(durationMs) && durationMs > 0 ? durationMs : 0;

  let current = base;
  if (status === "playing") {
    const delta =
      Number.isFinite(elapsedSinceSyncMs) && elapsedSinceSyncMs > 0
        ? elapsedSinceSyncMs
        : 0;
    const rate =
      Number.isFinite(playbackRate) && playbackRate > 0 ? playbackRate : 1;
    current = base + delta * rate;
  }

  return dur > 0 ? Math.min(current, dur) : current;
}

export function computeProgressPercent(
  positionMs: number,
  durationMs: number,
): number {
  if (!Number.isFinite(durationMs) || durationMs <= 0) {
    return 0;
  }
  if (!Number.isFinite(positionMs) || positionMs <= 0) {
    return 0;
  }
  return Math.max(0, Math.min(100, (positionMs / durationMs) * 100));
}

export function formatMediaSubtitle(artist: string, appName: string): string {
  const cleanArtist = artist.trim();
  const cleanApp = appName.trim();
  if (cleanArtist && cleanApp) {
    return `${cleanArtist} · ${cleanApp}`;
  }
  return cleanArtist || cleanApp;
}

/**
 * Computes the logical click-through hit rect inside the island stage for the active state.
 */
export function computeHitRectForView(
  kind: IslandViewKind,
  stageWidth: number,
): NotchHitRect {
  const w = Number.isFinite(stageWidth) && stageWidth > 0 ? stageWidth : 480;
  switch (kind) {
    case "hidden":
    case "line":
      return {
        x: Math.max(0, (w - HOT_ZONE_WIDTH) / 2),
        y: 0,
        width: HOT_ZONE_WIDTH,
        height: HOT_ZONE_HEIGHT,
        radius: 0,
      };
    case "peek":
      return {
        x: Math.max(0, (w - 200) / 2),
        y: 0,
        width: 200,
        height: 30,
        radius: 15,
      };
    case "compact":
      return {
        x: Math.max(0, (w - 190) / 2),
        y: 0,
        width: 190,
        height: 30,
        radius: 15,
      };
    case "open":
      return {
        x: Math.max(0, (w - 360) / 2),
        y: 0,
        width: 360,
        height: 132,
        radius: 22,
      };
  }
}

export function mergeCoverArt(
  prevCoverArt: string | null,
  prevArtRevision: number,
  payload: MediaPayload,
): { coverArt: string | null; artRevision: number; needsResync: boolean } {
  if (payload.cover_art !== undefined) {
    return {
      coverArt: payload.cover_art,
      artRevision: payload.art_revision,
      needsResync: false,
    };
  }
  if (payload.art_revision === prevArtRevision) {
    return {
      coverArt: prevCoverArt,
      artRevision: prevArtRevision,
      needsResync: false,
    };
  }
  return {
    coverArt: prevCoverArt,
    artRevision: prevArtRevision,
    needsResync: true,
  };
}
