export type PlaybackState = "idle" | "playing" | "paused";
export type MediaAction = "previous" | "play_pause" | "next";
export type IslandViewKind = "hidden" | "peek" | "compact" | "pill" | "open";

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
  source_app_id?: string;
  position_ms: number;
  duration_ms: number;
  playback_rate: number;
  controls: MediaControls;
  reveal_seq: number;
  reveal_elapsed_ms: number | null;
  art_revision: number;
  cover_art?: string | null;
}

export interface PendingFallbackState {
  media: MediaPayload;
  coverArt: string | null;
  artRevision: number;
  positionSyncedAtMs: number;
  needsResync: boolean;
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
  includeHotZone: boolean;
  expandsToOpen: boolean;
}

export interface IslandControllerState {
  hovered: boolean;
  /**
   * True once Hover (360x132) has been entered; remains true until hovered becomes false.
   * Keeps Hover open at full size/hit region even if the media session drops past the grace period.
   */
  hoverOpenLocked: boolean;
  /** Effective media shown in the UI (preserves last active track during the idle grace period). */
  displayMedia: MediaPayload;
  /** Effective cover art URI shown in the UI (preserved during grace, cleared after grace). */
  displayCoverArt: string | null;
  displayArtRevision: number;
  /** Monotonic timestamp (ms) when displayMedia.position_ms was synced. */
  positionSyncedAtMs: number;
  /** Monotonic timestamp (ms) when session loss / non-playing fallback grace began; null outside grace. */
  idleSinceMs: number | null;
  /**
   * True when the active grace period also shields the shown session from a fallback
   * to a different, non-playing app (shown session was playing or just controlled in Hover).
   */
  graceProtectsFallback: boolean;
  /** Latest backend session (idle or non-playing different app) queued during grace to show on expiry. */
  pendingFallback: PendingFallbackState | null;
  /** Monotonic timestamp (ms) when the user last sent a control to displayMedia from Hover. */
  lastControlledAtMs: number | null;
  /** Monotonic timestamp (ms) when the 3s compact song notch began; null if inactive/suppressed. */
  compactRevealAtMs: number | null;
  lastRevealSeq: number;
  /** True when the current track/reveal has already been seen while Hover was open. */
  seenInHover: boolean;
  /** Non-null when an omitted cover_art update had a newer art_revision and needs resync. */
  pendingResyncRevision: number | null;
  lastResyncedRevision: number | null;
}

export const COMPACT_DURATION_MS = 3000;
export const IDLE_GRACE_MS = 2000;
export const CONTROL_GRACE_MS = IDLE_GRACE_MS;
export const CLOSE_DELAY_MS = 300;
export const HOT_ZONE_WIDTH = 220;
export const HOT_ZONE_HEIGHT = 6;
export const PILL_WIDTH = 64;
export const PILL_HEIGHT = 18;
export const PILL_RADIUS = 9;

export const IDLE_MEDIA_PAYLOAD: MediaPayload = {
  status: "idle",
  title: "",
  artist: "",
  app_name: "",
  source_app_id: "",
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

export function createInitialIslandState(nowMs = 0): IslandControllerState {
  return {
    hovered: false,
    hoverOpenLocked: false,
    displayMedia: IDLE_MEDIA_PAYLOAD,
    displayCoverArt: null,
    displayArtRevision: 0,
    positionSyncedAtMs: nowMs,
    idleSinceMs: null,
    graceProtectsFallback: false,
    pendingFallback: null,
    lastControlledAtMs: null,
    compactRevealAtMs: null,
    lastRevealSeq: 0,
    seenInHover: false,
    pendingResyncRevision: null,
    lastResyncedRevision: null,
  };
}

/**
 * Returns true when two active payloads belong to the same media app.
 * Prefers Windows AUMID (`source_app_id`) when both payloads provide it,
 * falling back to trimmed `app_name`.
 */
export function sameMediaApp(a: MediaPayload, b: MediaPayload): boolean {
  if (a.status === "idle" || b.status === "idle") {
    return false;
  }
  const aId = a.source_app_id?.trim() ?? "";
  const bId = b.source_app_id?.trim() ?? "";
  if (aId && bId) {
    return aId === bId;
  }
  return a.app_name.trim() === b.app_name.trim();
}

function isRecentlyControlled(
  state: IslandControllerState,
  nowMs: number,
): boolean {
  if (state.lastControlledAtMs === null) {
    return false;
  }
  return (
    nowMs >= state.lastControlledAtMs &&
    nowMs - state.lastControlledAtMs < CONTROL_GRACE_MS
  );
}

function isProtectedSession(
  state: IslandControllerState,
  nowMs: number,
): boolean {
  if (state.displayMedia.status === "playing") {
    return true;
  }
  if (state.displayMedia.status === "paused") {
    return isRecentlyControlled(state, nowMs);
  }
  return false;
}

function updatePendingFallback(
  state: IslandControllerState,
  payload: MediaPayload,
  nowMs: number,
  allowResync: boolean,
): PendingFallbackState {
  if (payload.status === "idle") {
    return {
      media: {
        ...IDLE_MEDIA_PAYLOAD,
        reveal_seq: payload.reveal_seq,
        art_revision: payload.art_revision,
      },
      coverArt: null,
      artRevision: payload.art_revision,
      positionSyncedAtMs: nowMs,
      needsResync: false,
    };
  }

  const baseCoverArt = state.pendingFallback
    ? state.pendingFallback.coverArt
    : state.displayCoverArt;
  const baseArtRevision = state.pendingFallback
    ? state.pendingFallback.artRevision
    : state.displayArtRevision;

  const merged = mergeCoverArt(baseCoverArt, baseArtRevision, payload);
  const coverArt =
    merged.needsResync && !state.pendingFallback ? null : merged.coverArt;

  return {
    media: payload,
    coverArt,
    artRevision: merged.artRevision,
    positionSyncedAtMs: nowMs,
    needsResync:
      merged.needsResync &&
      allowResync &&
      state.lastResyncedRevision !== payload.art_revision,
  };
}

function trackFromPayload(payload: MediaPayload): TrackIdentity | null {
  if (payload.status === "idle") {
    return null;
  }
  return {
    appName: payload.app_name,
    title: payload.title,
    artist: payload.artist,
  };
}

/**
 * Pure state machine for the island notch view given effective playback status, pointer hover,
 * milliseconds elapsed since the last unseen play start or track identity change, and whether
 * Hover (360x132) is currently locked open until the pointer leaves.
 */
export function deriveIslandViewState(
  status: PlaybackState,
  hovered: boolean,
  elapsedSinceChangeMs: number | null,
  hoverOpenLocked = false,
): IslandViewState {
  if (hovered && hoverOpenLocked) {
    return {
      kind: "open",
      status,
    };
  }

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
    kind: "pill",
    status,
  };
}

/**
 * Advances timed transitions (idle grace expiry and 3s compact reveal expiry) at `nowMs`.
 * Returns the original object reference if nothing expired.
 */
export function advanceIslandTimers(
  state: IslandControllerState,
  nowMs: number,
): IslandControllerState {
  let next = state;

  if (next.idleSinceMs !== null && nowMs >= next.idleSinceMs + IDLE_GRACE_MS) {
    const fb = next.pendingFallback;
    if (fb === null || fb.media.status === "idle") {
      const resolvedArtRevision = fb?.artRevision ?? next.displayArtRevision;
      const resolvedRevealSeq = fb?.media.reveal_seq ?? next.lastRevealSeq;
      next = {
        ...next,
        displayMedia: {
          ...IDLE_MEDIA_PAYLOAD,
          reveal_seq: resolvedRevealSeq,
          art_revision: resolvedArtRevision,
        },
        displayCoverArt: null,
        displayArtRevision: resolvedArtRevision,
        positionSyncedAtMs: nowMs,
        idleSinceMs: null,
        graceProtectsFallback: false,
        pendingFallback: null,
        lastControlledAtMs: null,
        compactRevealAtMs: null,
        lastRevealSeq: resolvedRevealSeq,
        seenInHover: false,
        pendingResyncRevision: null,
      };
    } else {
      const pendingResyncRevision =
        fb.needsResync && next.lastResyncedRevision !== fb.media.art_revision
          ? fb.media.art_revision
          : null;
      const hoverOpenLocked = next.hovered ? true : next.hoverOpenLocked;
      next = {
        ...next,
        hoverOpenLocked,
        displayMedia: fb.media,
        displayCoverArt: fb.coverArt,
        displayArtRevision: fb.artRevision,
        positionSyncedAtMs: fb.positionSyncedAtMs,
        idleSinceMs: null,
        graceProtectsFallback: false,
        pendingFallback: null,
        lastControlledAtMs: null,
        compactRevealAtMs: null,
        lastRevealSeq: fb.media.reveal_seq,
        seenInHover: next.hovered,
        pendingResyncRevision,
      };
    }
  }

  if (
    next.compactRevealAtMs !== null &&
    nowMs >= next.compactRevealAtMs + COMPACT_DURATION_MS
  ) {
    next = {
      ...next,
      compactRevealAtMs: null,
    };
  }

  return next;
}

/**
 * Applies an incoming media payload at `nowMs`.
 * - Short session losses (< IDLE_GRACE_MS) keep showing the last track and cover art.
 * - Track changes while Hover is open update in place and suppress the 3s compact notch on leave.
 */
export function reduceMediaPayload(
  prevState: IslandControllerState,
  payload: MediaPayload,
  nowMs: number,
  allowResync = true,
): IslandControllerState {
  const state = advanceIslandTimers(prevState, nowMs);

  if (payload.status === "idle") {
    if (state.displayMedia.status === "idle") {
      return {
        ...state,
        displayMedia: {
          ...IDLE_MEDIA_PAYLOAD,
          reveal_seq: payload.reveal_seq,
          art_revision: payload.art_revision,
        },
        displayCoverArt: null,
        displayArtRevision: payload.art_revision,
        positionSyncedAtMs: nowMs,
        idleSinceMs: null,
        graceProtectsFallback: false,
        pendingFallback: null,
        lastControlledAtMs: null,
        compactRevealAtMs: null,
        lastRevealSeq: payload.reveal_seq,
        seenInHover: false,
        pendingResyncRevision: null,
      };
    }

    // Active -> idle: start (or continue) the grace period while keeping the last track visible.
    const graceProtectsFallback =
      state.idleSinceMs !== null
        ? state.graceProtectsFallback
        : isProtectedSession(state, nowMs);
    return {
      ...state,
      idleSinceMs: state.idleSinceMs ?? nowMs,
      graceProtectsFallback,
      pendingFallback: updatePendingFallback(state, payload, nowMs, allowResync),
    };
  }

  // Incoming active (playing or paused) payload.
  const wasInIdleGrace = state.idleSinceMs !== null;
  const differentApp =
    state.displayMedia.status !== "idle" &&
    !sameMediaApp(state.displayMedia, payload);

  // When the shown session (playing, or just controlled in Hover) briefly disappears,
  // a fallback to a different non-playing app counts as part of the same 2s grace.
  const shouldHoldFallback =
    payload.status !== "playing" &&
    differentApp &&
    (wasInIdleGrace
      ? state.graceProtectsFallback
      : isProtectedSession(state, nowMs));

  if (shouldHoldFallback) {
    return {
      ...state,
      idleSinceMs: state.idleSinceMs ?? nowMs,
      graceProtectsFallback: true,
      pendingFallback: updatePendingFallback(state, payload, nowMs, allowResync),
    };
  }

  const prevStatus = state.displayMedia.status;
  const prevTrack = trackFromPayload(state.displayMedia);
  const nextTrack = trackFromPayload(payload);

  const reuseFallbackArt =
    payload.cover_art === undefined &&
    state.pendingFallback !== null &&
    state.pendingFallback.media.status !== "idle" &&
    !state.pendingFallback.needsResync &&
    sameMediaApp(state.pendingFallback.media, payload) &&
    state.pendingFallback.artRevision === payload.art_revision;

  const merged = reuseFallbackArt
    ? {
        coverArt: state.pendingFallback!.coverArt,
        artRevision: state.pendingFallback!.artRevision,
        needsResync: false,
      }
    : mergeCoverArt(state.displayCoverArt, state.displayArtRevision, payload);
  const resolvedCoverArt =
    merged.needsResync && differentApp ? null : merged.coverArt;
  const pendingResyncRevision =
    merged.needsResync &&
    allowResync &&
    state.lastResyncedRevision !== payload.art_revision
      ? payload.art_revision
      : null;
  const lastResyncedRevision = !allowResync
    ? payload.art_revision
    : pendingResyncRevision !== null
      ? state.lastResyncedRevision
      : null;

  const hoverOpenLocked = state.hovered ? true : state.hoverOpenLocked;
  const lastControlledAtMs =
    differentApp || prevStatus === "idle" ? null : state.lastControlledAtMs;

  let compactRevealAtMs = state.compactRevealAtMs;
  let seenInHover = state.seenInHover;

  if (state.hovered) {
    // Already visible in Hover: update in place and never trigger the 3s notch on leave.
    compactRevealAtMs = null;
    seenInHover = true;
  } else if (wasInIdleGrace) {
    // Recovered within the idle grace window: only reveal on genuine track change or play start.
    const trackChanged = !sameTrackIdentity(prevTrack, nextTrack);
    const playStarted = prevStatus !== "playing" && payload.status === "playing";
    if (trackChanged || playStarted) {
      const elapsed =
        payload.reveal_elapsed_ms !== null &&
        Number.isFinite(payload.reveal_elapsed_ms)
          ? Math.max(0, payload.reveal_elapsed_ms)
          : 0;
      compactRevealAtMs =
        elapsed < COMPACT_DURATION_MS ? nowMs - elapsed : null;
      seenInHover = false;
    }
  } else {
    const isNewReveal =
      prevStatus === "idle" || payload.reveal_seq !== state.lastRevealSeq;
    if (payload.reveal_elapsed_ms === null) {
      compactRevealAtMs = null;
    } else if (isNewReveal) {
      const elapsed = Number.isFinite(payload.reveal_elapsed_ms)
        ? Math.max(0, payload.reveal_elapsed_ms)
        : 0;
      compactRevealAtMs =
        elapsed < COMPACT_DURATION_MS ? nowMs - elapsed : null;
      seenInHover = false;
    }
  }

  return {
    ...state,
    hoverOpenLocked,
    displayMedia: payload,
    displayCoverArt: resolvedCoverArt,
    displayArtRevision: merged.artRevision,
    positionSyncedAtMs: nowMs,
    idleSinceMs: null,
    graceProtectsFallback: false,
    pendingFallback: null,
    lastControlledAtMs,
    compactRevealAtMs,
    lastRevealSeq: payload.reveal_seq,
    seenInHover,
    pendingResyncRevision,
    lastResyncedRevision,
  };
}

/**
 * Applies a pointer hover transition (after any close delay) at `nowMs`.
 */
export function reduceHoverChange(
  prevState: IslandControllerState,
  hovered: boolean,
  nowMs: number,
): IslandControllerState {
  const state = advanceIslandTimers(prevState, nowMs);

  if (hovered) {
    if (state.displayMedia.status !== "idle") {
      return {
        ...state,
        hovered: true,
        hoverOpenLocked: true,
        compactRevealAtMs: null,
        seenInHover: true,
      };
    }
    return {
      ...state,
      hovered: true,
    };
  }

  if (!state.hovered && !state.hoverOpenLocked) {
    return state;
  }

  return {
    ...state,
    hovered: false,
    hoverOpenLocked: false,
  };
}

/**
 * Returns true when a playback control click from Hover may be dispatched to the backend.
 * Returns false while idle or during grace (including fallback to a different non-playing app)
 * so clicks meant for the shown player A are never forwarded to fallback player B.
 */
export function canSendMediaControl(
  state: IslandControllerState,
  nowMs: number,
): boolean {
  const effective = advanceIslandTimers(state, nowMs);
  return (
    effective.displayMedia.status !== "idle" && effective.idleSinceMs === null
  );
}

/**
 * Records that the user just triggered a playback control in Hover for the currently shown
 * session so a brief disappearance immediately afterwards is shielded from non-playing fallbacks.
 * No-op while idle or already in grace.
 */
export function reduceHoverControl(
  prevState: IslandControllerState,
  nowMs: number,
): IslandControllerState {
  const state = advanceIslandTimers(prevState, nowMs);
  if (state.displayMedia.status === "idle" || state.idleSinceMs !== null) {
    return state;
  }
  return {
    ...state,
    lastControlledAtMs: nowMs,
  };
}

/**
 * Selects the current visual view state at `nowMs`.
 */
export function selectIslandView(
  state: IslandControllerState,
  nowMs: number,
): IslandViewState {
  const effective = advanceIslandTimers(state, nowMs);
  const elapsedSinceReveal =
    effective.compactRevealAtMs !== null
      ? Math.max(0, nowMs - effective.compactRevealAtMs)
      : null;
  return deriveIslandViewState(
    effective.displayMedia.status,
    effective.hovered,
    elapsedSinceReveal,
    effective.hoverOpenLocked,
  );
}

/**
 * Returns the earliest monotonic timestamp (ms) when a timer should re-evaluate state
 * (idle grace expiry or 3s compact notch expiry), or null if no timer is pending.
 */
export function nextIslandDeadlineMs(
  state: IslandControllerState,
  nowMs: number,
): number | null {
  let earliest: number | null = null;

  if (state.idleSinceMs !== null) {
    const idleDeadline = state.idleSinceMs + IDLE_GRACE_MS;
    earliest = idleDeadline > nowMs ? idleDeadline : nowMs;
  }

  if (
    !state.hovered &&
    state.displayMedia.status !== "idle" &&
    state.compactRevealAtMs !== null
  ) {
    const compactDeadline = state.compactRevealAtMs + COMPACT_DURATION_MS;
    const candidate = compactDeadline > nowMs ? compactDeadline : nowMs;
    earliest = earliest === null ? candidate : Math.min(earliest, candidate);
  }

  return earliest;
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
      return {
        x: Math.max(0, (w - HOT_ZONE_WIDTH) / 2),
        y: 0,
        width: HOT_ZONE_WIDTH,
        height: HOT_ZONE_HEIGHT,
        radius: 0,
        includeHotZone: true,
        expandsToOpen: false,
      };
    case "peek":
      return {
        x: Math.max(0, (w - 200) / 2),
        y: 0,
        width: 200,
        height: 30,
        radius: 15,
        includeHotZone: true,
        expandsToOpen: false,
      };
    case "compact":
      return {
        x: Math.max(0, (w - 190) / 2),
        y: 0,
        width: 190,
        height: 30,
        radius: 15,
        includeHotZone: false,
        expandsToOpen: true,
      };
    case "pill":
      return {
        x: Math.max(0, (w - PILL_WIDTH) / 2),
        y: 0,
        width: PILL_WIDTH,
        height: PILL_HEIGHT,
        radius: PILL_RADIUS,
        includeHotZone: false,
        expandsToOpen: true,
      };
    case "open":
      return {
        x: Math.max(0, (w - 360) / 2),
        y: 0,
        width: 360,
        height: 132,
        radius: 22,
        includeHotZone: false,
        expandsToOpen: true,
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
