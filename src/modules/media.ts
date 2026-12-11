export type PlaybackState = "idle" | "playing" | "paused";
export type MediaAction = "previous" | "play_pause" | "next";
export type IslandViewKind = "hidden" | "date" | "compact" | "pill" | "open" | "timer";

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

export interface IslandViewState {
  kind: IslandViewKind;
  status: PlaybackState;
}

export interface IslandHitRect {
  x: number;
  y: number;
  width: number;
  height: number;
  radius: number;
  expandsToOpen: boolean;
  isOpen: boolean;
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
  /** Non-null when an omitted cover_art update had a newer art_revision and needs resync. */
  pendingResyncRevision: number | null;
  lastResyncedRevision: number | null;
}

/**
 * Internal switch for the collapsed Island shape while playing or paused:
 * - `true` (default): 190px pill aligned with bar modules (cover art, truncated title, four equaliser bars).
 * - `false`: 64x18 equaliser-only pill (reachable for a future user setting).
 */
export const ISLAND_SHOW_TITLE = true;

export const IDLE_GRACE_MS = 2000;
export const CONTROL_GRACE_MS = IDLE_GRACE_MS;
export const CLOSE_DELAY_MS = 300;
export const DEFAULT_BAR_HEIGHT = 38;
export const MIN_BAR_HEIGHT = 24;
export const MAX_BAR_HEIGHT = 64;
export const ISLAND_TOP_OFFSET = 5;
export const ISLAND_DATE_WIDTH = 128;
export const ISLAND_COMPACT_WIDTH = 190;
export const ISLAND_MAX_RADIUS = 10;
export const ISLAND_OPEN_WIDTH = 360;
export const ISLAND_OPEN_HEIGHT = 132;
export const ISLAND_OPEN_RADIUS = 22;
export const PILL_WIDTH = 64;
export const PILL_HEIGHT = 18;
export const PILL_RADIUS = 9;

/**
 * Computes collapsed Island pill height (`bar.height - 10`) and corner radius (`min(10, height / 2)`),
 * clamped to the valid `bar.height` range (`24..=64`).
 */
export function computeCollapsedPillMetrics(barHeight = DEFAULT_BAR_HEIGHT): {
  height: number;
  radius: number;
} {
  const safeBarHeight = Number.isFinite(barHeight)
    ? Math.max(MIN_BAR_HEIGHT, Math.min(MAX_BAR_HEIGHT, barHeight))
    : DEFAULT_BAR_HEIGHT;
  const height = safeBarHeight - ISLAND_TOP_OFFSET * 2;
  const radius = Math.min(ISLAND_MAX_RADIUS, height / 2);
  return { height, radius };
}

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
 * Pure state machine for the island view given effective playback status, pointer hover,
 * whether Hover (360x132) is currently locked open until the pointer leaves, whether the
 * collapsed Island shows cover art and title (`compact`, 190px) or only equaliser bars (`pill`, 64x18),
 * whether the Focus timer is active in the Island (running or just finished, with `show_in_island`),
 * and whether the primary bar sits on the top edge (determines idle `date` pill vs `hidden`).
 *
 * Priority: media (playing/paused or locked-open Hover), then timer, then idle date (top bar) / hidden.
 */
export function deriveIslandViewState(
  status: PlaybackState,
  hovered: boolean,
  hoverOpenLocked = false,
  showTitle = ISLAND_SHOW_TITLE,
  timerInIsland = false,
  primaryBarOnTop = true,
): IslandViewState {
  if (hovered && hoverOpenLocked) {
    return {
      kind: "open",
      status,
    };
  }

  if (status === "idle") {
    if (timerInIsland) {
      return {
        kind: "timer",
        status,
      };
    }
    return {
      kind: primaryBarOnTop ? "date" : "hidden",
      status,
    };
  }

  if (hovered) {
    return {
      kind: "open",
      status,
    };
  }

  return {
    kind: showTitle ? "compact" : "pill",
    status,
  };
}

/**
 * Advances timed transitions (idle grace expiry) at `nowMs`.
 * Returns the original object reference if nothing expired.
 */
export function advanceIslandTimers(
  state: IslandControllerState,
  nowMs: number,
): IslandControllerState {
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
  const hoverOpenLocked = state.hovered ? true : state.hoverOpenLocked;
  return {
    ...state,
    hoverOpenLocked,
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
 * - Short session losses (< IDLE_GRACE_MS) keep showing the last track and cover art.
 * - Track changes while Hover is open update in place.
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
  showTitle = ISLAND_SHOW_TITLE,
  timerInIsland = false,
  primaryBarOnTop = true,
): IslandViewState {
  const effective = advanceIslandTimers(state, nowMs);
  return deriveIslandViewState(
    effective.displayMedia.status,
    effective.hovered,
    effective.hoverOpenLocked,
    showTitle,
    timerInIsland,
    primaryBarOnTop,
  );
}

/**
 * Returns the monotonic timestamp (ms) when the idle grace timer expires,
 * or null if no timer is pending.
 */
export function nextIslandDeadlineMs(
  state: IslandControllerState,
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
 * Computes the logical visible pill rect inside the island stage for the active state.
 */
export function computeHitRectForView(
  kind: IslandViewKind,
  stageWidth: number,
  barHeight = DEFAULT_BAR_HEIGHT,
): IslandHitRect {
  const w = Number.isFinite(stageWidth) && stageWidth > 0 ? stageWidth : 480;
  const { height, radius } = computeCollapsedPillMetrics(barHeight);
  switch (kind) {
    case "hidden":
      return {
        x: 0,
        y: 0,
        width: 0,
        height: 0,
        radius: 0,
        expandsToOpen: false,
        isOpen: false,
      };
    case "date":
      return {
        x: Math.max(0, (w - ISLAND_DATE_WIDTH) / 2),
        y: ISLAND_TOP_OFFSET,
        width: ISLAND_DATE_WIDTH,
        height,
        radius,
        expandsToOpen: false,
        isOpen: false,
      };
    case "compact":
      return {
        x: Math.max(0, (w - ISLAND_COMPACT_WIDTH) / 2),
        y: ISLAND_TOP_OFFSET,
        width: ISLAND_COMPACT_WIDTH,
        height,
        radius,
        expandsToOpen: true,
        isOpen: false,
      };
    case "pill":
      return {
        x: Math.max(0, (w - PILL_WIDTH) / 2),
        y: ISLAND_TOP_OFFSET,
        width: PILL_WIDTH,
        height: PILL_HEIGHT,
        radius: PILL_RADIUS,
        expandsToOpen: true,
        isOpen: false,
      };
    case "timer":
      return {
        x: Math.max(0, (w - ISLAND_COMPACT_WIDTH) / 2),
        y: ISLAND_TOP_OFFSET,
        width: ISLAND_COMPACT_WIDTH,
        height,
        radius,
        expandsToOpen: false,
        isOpen: false,
      };
    case "open":
      return {
        x: Math.max(0, (w - ISLAND_OPEN_WIDTH) / 2),
        y: ISLAND_TOP_OFFSET,
        width: ISLAND_OPEN_WIDTH,
        height: ISLAND_OPEN_HEIGHT,
        radius: ISLAND_OPEN_RADIUS,
        expandsToOpen: true,
        isOpen: true,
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
 * Shares the exact same track-skip grace and second-player fallback state machine as the Island.
 */
export function isWidgetMediaVisible(
  state: IslandControllerState,
  nowMs: number,
): boolean {
  return advanceIslandTimers(state, nowMs).displayMedia.status !== "idle";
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

/**
 * Returns true only when the Island's per-frame progress bar RAF loop should run:
 * the progress bar is visible (`open`), media is actively playing, and the document is visible.
 */
export function shouldRunIslandProgressLoop(
  viewKind: IslandViewKind,
  viewStatus: PlaybackState,
  mediaStatus: PlaybackState,
  documentVisible: boolean,
): boolean {
  return (
    documentVisible &&
    viewKind === "open" &&
    viewStatus !== "idle" &&
    mediaStatus === "playing"
  );
}

/**
 * Returns true only when the Island's CSS equaliser animation should run:
 * the document is visible, playback is active, and a view displaying the equaliser
 * (`compact` or `pill`) is active.
 */
export function shouldAnimateIslandEqualiser(
  viewKind: IslandViewKind,
  viewStatus: PlaybackState,
  documentVisible: boolean,
): boolean {
  return (
    documentVisible &&
    viewStatus === "playing" &&
    (viewKind === "compact" || viewKind === "pill")
  );
}
