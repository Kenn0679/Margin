export type PlaybackState = "idle" | "playing" | "paused";
export type MediaAction = "previous" | "play_pause" | "next";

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

export interface MediaSessionState {
  /** Effective media shown in the Now playing widget (preserves last active track during grace). */
  displayMedia: MediaPayload;
  /** Effective cover art URI shown in the widget (preserved during grace, cleared after grace). */
  displayCoverArt: string | null;
  displayArtRevision: number;
  /** Monotonic timestamp (ms) when displayMedia.position_ms was synced. */
  positionSyncedAtMs: number;
  /** Monotonic timestamp (ms) when session loss / non-playing fallback grace began; null outside grace. */
  idleSinceMs: number | null;
  /**
   * True when the active grace period also shields the shown session from a fallback
   * to a different, non-playing app (shown session was playing or just controlled).
   */
  graceProtectsFallback: boolean;
  /** Latest backend session (idle or non-playing different app) queued during grace to show on expiry. */
  pendingFallback: PendingFallbackState | null;
  /** Monotonic timestamp (ms) when the user last sent a control to displayMedia. */
  lastControlledAtMs: number | null;
  /** Non-null when an omitted cover_art update had a newer art_revision and needs resync. */
  pendingResyncRevision: number | null;
  lastResyncedRevision: number | null;
}

export const IDLE_GRACE_MS = 2000;
export const CONTROL_GRACE_MS = IDLE_GRACE_MS;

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
  art_revision: 0,
  cover_art: null,
};

export function createInitialMediaState(nowMs = 0): MediaSessionState {
  return {
    displayMedia: IDLE_MEDIA_PAYLOAD,
    displayCoverArt: null,
    displayArtRevision: 0,
    positionSyncedAtMs: nowMs,
    idleSinceMs: null,
    graceProtectsFallback: false,
    pendingFallback: null,
    lastControlledAtMs: null,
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

function isRecentlyControlled(state: MediaSessionState, nowMs: number): boolean {
  if (state.lastControlledAtMs === null) {
    return false;
  }
  return (
    nowMs >= state.lastControlledAtMs &&
    nowMs - state.lastControlledAtMs < CONTROL_GRACE_MS
  );
}

function isProtectedSession(state: MediaSessionState, nowMs: number): boolean {
  if (state.displayMedia.status === "playing") {
    return true;
  }
  if (state.displayMedia.status === "paused") {
    return isRecentlyControlled(state, nowMs);
  }
  return false;
}

function updatePendingFallback(
  state: MediaSessionState,
  payload: MediaPayload,
  nowMs: number,
  allowResync: boolean,
): PendingFallbackState {
  if (payload.status === "idle") {
    return {
      media: {
        ...IDLE_MEDIA_PAYLOAD,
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

/**
 * Advances timed transitions (idle/fallback grace expiry) at `nowMs`.
 * Returns the original object reference if nothing expired.
 */
export function advanceMediaTimers(
  state: MediaSessionState,
  nowMs: number,
): MediaSessionState {
  if (state.idleSinceMs === null || nowMs < state.idleSinceMs + IDLE_GRACE_MS) {
    return state;
  }

  const fb = state.pendingFallback;
  if (fb === null || fb.media.status === "idle") {
    const resolvedArtRevision = fb?.artRevision ?? state.displayArtRevision;
    return {
      ...state,
      displayMedia: {
        ...IDLE_MEDIA_PAYLOAD,
        art_revision: resolvedArtRevision,
      },
      displayCoverArt: null,
      displayArtRevision: resolvedArtRevision,
      positionSyncedAtMs: nowMs,
      idleSinceMs: null,
      graceProtectsFallback: false,
      pendingFallback: null,
      lastControlledAtMs: null,
      pendingResyncRevision: null,
    };
  }

  const pendingResyncRevision =
    fb.needsResync && state.lastResyncedRevision !== fb.media.art_revision
      ? fb.media.art_revision
      : null;
  return {
    ...state,
    displayMedia: fb.media,
    displayCoverArt: fb.coverArt,
    displayArtRevision: fb.artRevision,
    positionSyncedAtMs: fb.positionSyncedAtMs,
    idleSinceMs: null,
    graceProtectsFallback: false,
    pendingFallback: null,
    lastControlledAtMs: null,
    pendingResyncRevision,
  };
}

/**
 * Applies an incoming media payload at `nowMs`.
 * Short session losses (< IDLE_GRACE_MS) keep showing the last track and cover art.
 */
export function reduceMediaPayload(
  prevState: MediaSessionState,
  payload: MediaPayload,
  nowMs: number,
  allowResync = true,
): MediaSessionState {
  const state = advanceMediaTimers(prevState, nowMs);

  if (payload.status === "idle") {
    if (state.displayMedia.status === "idle") {
      return {
        ...state,
        displayMedia: {
          ...IDLE_MEDIA_PAYLOAD,
          art_revision: payload.art_revision,
        },
        displayCoverArt: null,
        displayArtRevision: payload.art_revision,
        positionSyncedAtMs: nowMs,
        idleSinceMs: null,
        graceProtectsFallback: false,
        pendingFallback: null,
        lastControlledAtMs: null,
        pendingResyncRevision: null,
      };
    }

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

  const wasInIdleGrace = state.idleSinceMs !== null;
  const differentApp =
    state.displayMedia.status !== "idle" &&
    !sameMediaApp(state.displayMedia, payload);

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

  const lastControlledAtMs =
    differentApp || prevStatus === "idle" ? null : state.lastControlledAtMs;

  return {
    ...state,
    displayMedia: payload,
    displayCoverArt: resolvedCoverArt,
    displayArtRevision: merged.artRevision,
    positionSyncedAtMs: nowMs,
    idleSinceMs: null,
    graceProtectsFallback: false,
    pendingFallback: null,
    lastControlledAtMs,
    pendingResyncRevision,
    lastResyncedRevision,
  };
}

/**
 * Returns true when a playback control click may be dispatched to the backend.
 */
export function canSendMediaControl(
  state: MediaSessionState,
  nowMs: number,
): boolean {
  const effective = advanceMediaTimers(state, nowMs);
  return (
    effective.displayMedia.status !== "idle" && effective.idleSinceMs === null
  );
}

/**
 * Records that the user just triggered a playback control for the currently shown
 * session so a brief disappearance immediately afterwards is shielded from non-playing fallbacks.
 */
export function reduceMediaControl(
  prevState: MediaSessionState,
  nowMs: number,
): MediaSessionState {
  const state = advanceMediaTimers(prevState, nowMs);
  if (state.displayMedia.status === "idle" || state.idleSinceMs !== null) {
    return state;
  }
  return {
    ...state,
    lastControlledAtMs: nowMs,
  };
}

/**
 * Returns the monotonic timestamp (ms) when the idle grace timer expires,
 * or null if no timer is pending.
 */
export function nextMediaDeadlineMs(
  state: MediaSessionState,
  nowMs: number,
): number | null {
  if (state.idleSinceMs === null) {
    return null;
  }
  const idleDeadline = state.idleSinceMs + IDLE_GRACE_MS;
  return idleDeadline > nowMs ? idleDeadline : nowMs;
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
 * Advances playback position while playing without high-rate Rust polling.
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

const SAFE_COVER_ART_RE =
  /^data:image\/(?:png|jpeg|gif|webp|bmp);base64,[A-Za-z0-9+/]+={0,2}$/i;

/**
 * Validates that a cover art URI is a safe inline raster data URI (never SVG, HTML, or network URL).
 */
export function isSafeCoverArtUri(uri: string | null | undefined): uri is string {
  return typeof uri === "string" && SAFE_COVER_ART_RE.test(uri);
}

/**
 * Resolves the display title for a non-idle media payload with safe fallbacks.
 */
export function formatMediaTitle(media: MediaPayload): string {
  if (media.status === "idle") {
    return "nothing playing";
  }
  return media.title || media.app_name || "Now playing";
}

/**
 * Returns true when the desktop Now playing widget card should be visible at `nowMs`.
 */
export function isWidgetMediaVisible(
  state: MediaSessionState,
  nowMs: number,
): boolean {
  return advanceMediaTimers(state, nowMs).displayMedia.status !== "idle";
}

/**
 * Computes the wall-clock delay (ms) until the next whole-second playback display tick,
 * or null if playback has already reached the end of the track.
 */
export function nextProgressTickDelayMs(
  positionMs: number,
  durationMs: number,
  playbackRate: number,
): number | null {
  const pos = Number.isFinite(positionMs) && positionMs > 0 ? positionMs : 0;
  const dur = Number.isFinite(durationMs) && durationMs > 0 ? durationMs : 0;
  if (dur > 0 && pos >= dur) {
    return null;
  }
  const rate =
    Number.isFinite(playbackRate) && playbackRate > 0 ? playbackRate : 1;
  const nextWholeSecMs = (Math.floor(pos / 1000) + 1) * 1000;
  const remainingMediaMs = Math.max(1, nextWholeSecMs - pos);
  const wallMs = Math.ceil(remainingMediaMs / rate) + 16;
  return Math.max(100, Math.min(1000, wallMs));
}
