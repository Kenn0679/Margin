import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { BarEdge, ClockDigits, useMarginConfig } from "./theme";
import { splitStackedClock, useClock, useIslandDateTime } from "./modules/clock";
import { DotMatrixText, isDotMatrixCompatible } from "./modules/dotDigits";
import {
  CLOSE_DELAY_MS,
  IslandControllerState,
  MediaAction,
  MediaPayload,
  advanceIslandTimers,
  computeHitRectForView,
  computeProgressPercent,
  createInitialIslandState,
  formatMediaSubtitle,
  formatMediaTime,
  interpolatePositionMs,
  nextIslandDeadlineMs,
  reduceHoverChange,
  reduceHoverControl,
  reduceMediaPayload,
  selectIslandView,
} from "./modules/media";

function getViewParams(): { isIsland: boolean; monitorName: string | null; windowLabel: string } {
  const params = new URLSearchParams(window.location.search);
  const isIsland = params.get("view") === "island";
  const monitorName = params.get("monitor");
  const windowLabel = params.get("label") || (isIsland ? "island" : "bar");
  return { isIsland, monitorName, windowLabel };
}

function IslandView() {
  const { revision } = useMarginConfig("island", null);
  const { shortDate } = useIslandDateTime();

  const [island, setIsland] = useState<IslandControllerState>(() =>
    createInitialIslandState(performance.now()),
  );
  const [brokenArtUri, setBrokenArtUri] = useState<string | null>(null);
  const [timerTick, setTimerTick] = useState(0);
  const [displayPositionMs, setDisplayPositionMs] = useState(0);

  const closeTimerRef = useRef<number | null>(null);
  const trackFillRef = useRef<HTMLSpanElement | null>(null);

  useEffect(() => {
    let disposed = false;
    let unlistenHover: (() => void) | undefined;
    let unlistenMedia: (() => void) | undefined;

    void listen<boolean>("island-hover", (event) => {
      if (disposed) return;
      const isOver = Boolean(event.payload);
      if (isOver) {
        if (closeTimerRef.current !== null) {
          window.clearTimeout(closeTimerRef.current);
          closeTimerRef.current = null;
        }
        setIsland((prev) => reduceHoverChange(prev, true, performance.now()));
      } else if (closeTimerRef.current === null) {
        closeTimerRef.current = window.setTimeout(() => {
          closeTimerRef.current = null;
          if (!disposed) {
            setIsland((prev) => reduceHoverChange(prev, false, performance.now()));
          }
        }, CLOSE_DELAY_MS);
      }
    }).then((fn) => {
      if (disposed) {
        fn();
      } else {
        unlistenHover = fn;
      }
    });

    void listen<MediaPayload>("media-updated", (event) => {
      if (!disposed) {
        setIsland((prev) => reduceMediaPayload(prev, event.payload, performance.now(), true));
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
          setIsland((prev) => reduceMediaPayload(prev, payload, performance.now(), false));
        }
      })
      .catch((err) => {
        console.error("get_media_state failed:", err);
      });

    return () => {
      disposed = true;
      if (closeTimerRef.current !== null) {
        window.clearTimeout(closeTimerRef.current);
        closeTimerRef.current = null;
      }
      if (unlistenHover) unlistenHover();
      if (unlistenMedia) unlistenMedia();
    };
  }, []);

  // Resync cover art if an omitted update reported a newer art_revision.
  useEffect(() => {
    if (island.pendingResyncRevision === null) {
      return;
    }
    let cancelled = false;
    void invoke<MediaPayload>("get_media_state")
      .then((full) => {
        if (!cancelled) {
          setIsland((prev) => reduceMediaPayload(prev, full, performance.now(), false));
        }
      })
      .catch((err) => {
        console.error("get_media_state resync failed:", err);
      });
    return () => {
      cancelled = true;
    };
  }, [island.pendingResyncRevision]);

  const nowMs = performance.now();
  const effectiveIsland = advanceIslandTimers(island, nowMs);
  const view = selectIslandView(effectiveIsland, nowMs);
  const nextDeadline = nextIslandDeadlineMs(island, nowMs);

  // Drive idle-grace expiry and 3s compact -> pill transitions cleanly.
  useEffect(() => {
    if (nextDeadline === null) {
      return;
    }
    const delay = Math.max(0, Math.ceil(nextDeadline - performance.now()) + 16);
    const id = window.setTimeout(() => {
      setIsland((prev) => advanceIslandTimers(prev, performance.now()));
      setTimerTick((n) => n + 1);
    }, delay);
    return () => window.clearTimeout(id);
  }, [nextDeadline, timerTick]);

  // Keep Rust click-through hit region synced with the active notch state / hot zone.
  const reportHitRect = useCallback(() => {
    const rect = computeHitRectForView(view.kind, window.innerWidth);
    void invoke("set_island_pill_rect", {
      x: rect.x,
      y: rect.y,
      width: rect.width,
      height: rect.height,
      radius: rect.radius,
      includeHotZone: rect.includeHotZone,
      expandsToOpen: rect.expandsToOpen,
    }).catch((err) => {
      console.error("set_island_pill_rect failed:", err);
    });
  }, [view.kind]);

  useEffect(() => {
    reportHitRect();
    window.addEventListener("resize", reportHitRect);
    return () => window.removeEventListener("resize", reportHitRect);
  }, [reportHitRect, revision]);

  const media = effectiveIsland.displayMedia;
  const coverArt = effectiveIsland.displayCoverArt;
  const syncedAtMs = effectiveIsland.positionSyncedAtMs;

  // Smooth progress interpolation only while Hover is open and playing.
  useEffect(() => {
    if (view.kind !== "open") {
      return;
    }

    if (view.status === "idle") {
      setDisplayPositionMs(0);
      if (trackFillRef.current) {
        trackFillRef.current.style.width = "0%";
      }
      return;
    }

    const computeNow = () =>
      interpolatePositionMs(
        media.position_ms,
        media.duration_ms,
        performance.now() - syncedAtMs,
        media.status,
        media.playback_rate,
      );

    const initial = computeNow();
    setDisplayPositionMs(initial);
    if (trackFillRef.current) {
      trackFillRef.current.style.width = `${computeProgressPercent(initial, media.duration_ms)}%`;
    }

    if (media.status !== "playing") {
      return;
    }

    let rafId = 0;
    let lastWholeSec = Math.floor(initial / 1000);

    const tick = () => {
      const nextPos = computeNow();
      if (trackFillRef.current) {
        trackFillRef.current.style.width = `${computeProgressPercent(nextPos, media.duration_ms)}%`;
      }
      const nextSec = Math.floor(nextPos / 1000);
      if (nextSec !== lastWholeSec) {
        lastWholeSec = nextSec;
        setDisplayPositionMs(nextPos);
      }
      if (media.duration_ms > 0 && nextPos >= media.duration_ms) {
        return;
      }
      rafId = window.requestAnimationFrame(tick);
    };

    rafId = window.requestAnimationFrame(tick);
    return () => {
      if (rafId) window.cancelAnimationFrame(rafId);
    };
  }, [view.kind, view.status, media, syncedAtMs]);

  const canControl =
    effectiveIsland.displayMedia.status !== "idle" &&
    effectiveIsland.idleSinceMs === null;
  const controlAppId = effectiveIsland.displayMedia.source_app_id;

  const sendControl = useCallback(
    (action: MediaAction) => {
      if (!canControl) {
        return;
      }
      const clickAt = performance.now();
      setIsland((prev) => reduceHoverControl(prev, clickAt));
      void invoke("media_control", {
        action,
        expectedSourceAppId: controlAppId || null,
      }).catch((err) => {
        console.error("media_control failed:", err);
      });
    },
    [canControl, controlAppId],
  );

  const preventFocusSteal = useCallback((e: React.MouseEvent) => {
    e.preventDefault();
  }, []);

  const isIdle = view.status === "idle";
  const displayTitle = isIdle
    ? "nothing playing"
    : media.title || media.app_name || "Now playing";
  const subtitle = isIdle ? "" : formatMediaSubtitle(media.artist, media.app_name);
  const isPlaying = view.status === "playing";
  const progressPct = isIdle
    ? 0
    : computeProgressPercent(displayPositionMs, media.duration_ms);
  const elapsedText = isIdle ? "--:--" : formatMediaTime(displayPositionMs);
  const totalText =
    !isIdle && media.duration_ms > 0 ? formatMediaTime(media.duration_ms) : "--:--";
  const hasArt = !isIdle && coverArt !== null && brokenArtUri !== coverArt;

  return (
    <main className="island-stage">
      <div
        className="island-notch"
        data-view={view.kind}
        data-status={view.status}
        role="region"
        aria-label={
          isIdle
            ? `${shortDate} · nothing playing`
            : `${displayTitle}${subtitle ? ` — ${subtitle}` : ""}`
        }
        aria-hidden={view.kind === "hidden" ? "true" : undefined}
        onMouseDown={preventFocusSteal}
      >
        <div className="island-compact">
          <span className="island-art" aria-hidden="true">
            {hasArt && (
              <img
                className="island-art-img"
                src={coverArt}
                alt=""
                draggable={false}
                onError={() => setBrokenArtUri(coverArt)}
              />
            )}
          </span>
          <span className="island-name">{displayTitle}</span>
          <span className="island-eq" aria-hidden="true">
            <i />
            <i />
            <i />
          </span>
        </div>

        <div className="island-pill" aria-hidden="true">
          <span className="island-pill-eq">
            <i />
            <i />
            <i />
            <i />
          </span>
        </div>

        <div className="island-empty">
          <span className="island-dot" aria-hidden="true" />
          <span className="island-empty-text">{`${shortDate} · nothing playing`}</span>
        </div>

        <div className="island-full">
          <div className="island-head">
            <span className="island-art island-art-lg" aria-hidden="true">
              {hasArt && (
                <img
                  className="island-art-img"
                  src={coverArt}
                  alt=""
                  draggable={false}
                  onError={() => setBrokenArtUri(coverArt)}
                />
              )}
            </span>
            <div className="island-meta">
              <strong className="island-title" title={displayTitle}>
                {displayTitle}
              </strong>
              {subtitle && (
                <small className="island-sub" title={subtitle}>
                  {subtitle}
                </small>
              )}
            </div>
          </div>

          <div className="island-bar">
            <span>{elapsedText}</span>
            <div className="island-track" aria-hidden="true">
              <span ref={trackFillRef} style={{ width: `${progressPct}%` }} />
            </div>
            <span>{totalText}</span>
          </div>

          <div className="island-ctl">
            <button
              type="button"
              aria-label="Previous"
              disabled={isIdle || !media.controls.can_previous}
              onMouseDown={preventFocusSteal}
              onClick={() => sendControl("previous")}
            >
              <svg width="14" height="14" viewBox="0 0 16 16" fill="currentColor" aria-hidden="true">
                <path d="M2 3h2v10H2zM14 3v10L5 8z" />
              </svg>
            </button>

            <button
              type="button"
              aria-label={isPlaying ? "Pause" : "Play"}
              disabled={isIdle || !media.controls.can_play_pause}
              onMouseDown={preventFocusSteal}
              onClick={() => sendControl("play_pause")}
            >
              {isPlaying ? (
                <svg width="14" height="14" viewBox="0 0 16 16" fill="currentColor" aria-hidden="true">
                  <path d="M4 3h3v10H4zM9 3h3v10H9z" />
                </svg>
              ) : (
                <svg width="14" height="14" viewBox="0 0 16 16" fill="currentColor" aria-hidden="true">
                  <path d="M4 3v10l9-5z" />
                </svg>
              )}
            </button>

            <button
              type="button"
              aria-label="Next"
              disabled={isIdle || !media.controls.can_next}
              onMouseDown={preventFocusSteal}
              onClick={() => sendControl("next")}
            >
              <svg width="14" height="14" viewBox="0 0 16 16" fill="currentColor" aria-hidden="true">
                <path d="M12 3h2v10h-2zM2 3v10l9-5z" />
              </svg>
            </button>
          </div>
        </div>
      </div>
    </main>
  );
}

export default function App() {
  const { isIsland, monitorName, windowLabel } = getViewParams();
  if (isIsland) {
    return <IslandView />;
  }

  return <BarView windowLabel={windowLabel} monitorName={monitorName} />;
}

interface ActiveWindowPayload {
  title: string;
  process: string;
}

const DEFAULT_MODULES_LEFT = ["active_window"];
const DEFAULT_MODULES_CENTER: string[] = [];
const DEFAULT_MODULES_RIGHT = ["clock"];

function useActiveWindow(): ActiveWindowPayload {
  const [active, setActive] = useState<ActiveWindowPayload>({ title: "", process: "" });

  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | undefined;

    void listen<ActiveWindowPayload>("active-window", (event) => {
      if (!disposed) {
        setActive(event.payload);
      }
    }).then((fn) => {
      if (disposed) {
        fn();
      } else {
        unlisten = fn;
      }
    });

    void invoke<ActiveWindowPayload>("get_active_window")
      .then((payload) => {
        if (!disposed) {
          setActive(payload);
        }
      })
      .catch((err) => {
        console.error("get_active_window failed:", err);
      });

    return () => {
      disposed = true;
      if (unlisten) unlisten();
    };
  }, []);

  return active;
}

function ActiveWindowModule({ active }: { active: ActiveWindowPayload }) {
  const { process, title } = active;
  if (!process && !title) {
    return null;
  }
  const text = process && title ? `${process} — ${title}` : process || title;
  return (
    <div className="mod surf mod-title" title={text}>
      {text}
    </div>
  );
}

function ClockModule({
  format,
  digits,
  isSide,
}: {
  format: string;
  digits: ClockDigits;
  isSide: boolean;
}) {
  const clockText = useClock(format);
  const useDot = digits === "dot" && isDotMatrixCompatible(clockText);
  const stackedParts = isSide ? splitStackedClock(clockText) : null;

  return (
    <div className="mod surf mod-clock" role="group" aria-label={clockText}>
      {stackedParts ? (
        <span className="clock-stacked" aria-hidden="true">
          {stackedParts.map((part, idx) =>
            useDot ? (
              <DotMatrixText key={idx} text={part} />
            ) : (
              <span key={idx} className="clock-plain">
                {part}
              </span>
            )
          )}
        </span>
      ) : (
        <span className="clock-inline" aria-hidden="true">
          {useDot ? (
            <DotMatrixText text={clockText} />
          ) : (
            <span className="clock-plain">{clockText}</span>
          )}
        </span>
      )}
    </div>
  );
}

function BarView({
  windowLabel,
  monitorName,
}: {
  windowLabel: string;
  monitorName: string | null;
}) {
  const { config, effectiveEdge, configError } = useMarginConfig(windowLabel, monitorName);
  const activeWindow = useActiveWindow();

  const edge: BarEdge = effectiveEdge;
  const isSide = edge === "left" || edge === "right";
  const modulesLeft = config?.bar.modules_left ?? DEFAULT_MODULES_LEFT;
  const modulesCenter = config?.bar.modules_center ?? DEFAULT_MODULES_CENTER;
  const modulesRight = config?.bar.modules_right ?? DEFAULT_MODULES_RIGHT;
  const clockFormat = config?.modules.clock.format ?? "%H:%M";
  const clockDigits: ClockDigits = config?.modules.clock.digits ?? "inter";
  const hasCenter = modulesCenter.length > 0;

  const renderModule = (name: string) => {
    switch (name) {
      case "active_window":
        return <ActiveWindowModule key={name} active={activeWindow} />;
      case "clock":
        return (
          <ClockModule
            key={name}
            format={clockFormat}
            digits={clockDigits}
            isSide={isSide}
          />
        );
      default:
        return null;
    }
  };

  return (
    <main
      className={isSide ? "bar bar-side" : "bar"}
      data-edge={edge}
      data-has-center={hasCenter ? "true" : "false"}
      aria-label="Margin bar"
    >
      <div className="bar-zone bar-start">{modulesLeft.map(renderModule)}</div>
      {hasCenter && (
        <div className="bar-zone bar-center">{modulesCenter.map(renderModule)}</div>
      )}
      <div className="bar-zone bar-end">
        {configError !== null && (
          <div
            className="mod surf mod-error"
            title={configError}
            role="status"
            aria-label={`Config error: ${configError}`}
          >
            <span className="config-error-dot" aria-hidden="true" />
          </div>
        )}
        {modulesRight.map(renderModule)}
      </div>
    </main>
  );
}
