import { useCallback, useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import {
  IslandControllerState,
  MediaAction,
  MediaPayload,
  advanceIslandTimers,
  canSendMediaControl,
  createInitialIslandState,
  isSafeCoverArtUri,
  nextIslandDeadlineMs,
  reduceHoverChange,
  reduceHoverControl,
  reduceMediaPayload,
} from "./media";

export interface MediaSessionController {
  state: IslandControllerState;
  effectiveState: IslandControllerState;
  nowMs: number;
  media: MediaPayload;
  safeCoverArt: string | null;
  canControl: boolean;
  sendControl: (action: MediaAction) => void;
  setHovered: (hovered: boolean) => void;
  markArtBroken: (uri: string) => void;
}

/**
 * Shared media session hook used by both the Island and the desktop Now playing widget.
 * Owns event subscription, late-load initial fetch, cover-art resync, grace-timer expiry,
 * safe cover-art validation, and expected_source_app_id-guarded control dispatch.
 */
export function useMediaSession(): MediaSessionController {
  const [state, setState] = useState<IslandControllerState>(() =>
    createInitialIslandState(performance.now()),
  );
  const [brokenArtUri, setBrokenArtUri] = useState<string | null>(null);
  const [timerTick, setTimerTick] = useState(0);

  useEffect(() => {
    let disposed = false;
    let unlistenMedia: (() => void) | undefined;

    void listen<MediaPayload>("media-updated", (event) => {
      if (!disposed) {
        setState((prev) => reduceMediaPayload(prev, event.payload, performance.now(), true));
      }
    }).then((fn) => {
      if (disposed) {
        fn();
      } else {
        unlistenMedia = fn;
      }
    });

    void invoke<MediaPayload>("get_media_state")
      .then((payload) => {
        if (!disposed) {
          setState((prev) => reduceMediaPayload(prev, payload, performance.now(), false));
        }
      })
      .catch((err) => {
        console.error("get_media_state failed:", err);
      });

    return () => {
      disposed = true;
      if (unlistenMedia) unlistenMedia();
    };
  }, []);

  // Resync cover art if an omitted update reported a newer art_revision.
  useEffect(() => {
    if (state.pendingResyncRevision === null) {
      return;
    }
    let cancelled = false;
    void invoke<MediaPayload>("get_media_state")
      .then((full) => {
        if (!cancelled) {
          setState((prev) => reduceMediaPayload(prev, full, performance.now(), false));
        }
      })
      .catch((err) => {
        console.error("get_media_state resync failed:", err);
      });
    return () => {
      cancelled = true;
    };
  }, [state.pendingResyncRevision]);

  const nowMs = performance.now();
  const effectiveState = advanceIslandTimers(state, nowMs);
  const nextDeadline = nextIslandDeadlineMs(state, nowMs);

  // Drive idle-grace / fallback-grace expiry cleanly.
  useEffect(() => {
    if (nextDeadline === null) {
      return;
    }
    const delay = Math.max(0, Math.ceil(nextDeadline - performance.now()) + 16);
    const id = window.setTimeout(() => {
      setState((prev) => advanceIslandTimers(prev, performance.now()));
      setTimerTick((n) => n + 1);
    }, delay);
    return () => window.clearTimeout(id);
  }, [nextDeadline, timerTick]);

  const canControl = canSendMediaControl(effectiveState, nowMs);
  const controlAppId = effectiveState.displayMedia.source_app_id;

  const sendControl = useCallback(
    (action: MediaAction) => {
      if (!canControl) {
        return;
      }
      const clickAt = performance.now();
      setState((prev) => reduceHoverControl(prev, clickAt));
      void invoke("media_control", {
        action,
        expectedSourceAppId: controlAppId || null,
      }).catch((err) => {
        console.error("media_control failed:", err);
      });
    },
    [canControl, controlAppId],
  );

  const setHovered = useCallback((hovered: boolean) => {
    setState((prev) => reduceHoverChange(prev, hovered, performance.now()));
  }, []);

  const markArtBroken = useCallback((uri: string) => {
    setBrokenArtUri(uri);
  }, []);

  const media = effectiveState.displayMedia;
  const rawCoverArt = effectiveState.displayCoverArt;
  const safeCoverArt =
    media.status !== "idle" &&
    isSafeCoverArtUri(rawCoverArt) &&
    brokenArtUri !== rawCoverArt
      ? rawCoverArt
      : null;

  return {
    state,
    effectiveState,
    nowMs,
    media,
    safeCoverArt,
    canControl,
    sendControl,
    setHovered,
    markArtBroken,
  };
}
