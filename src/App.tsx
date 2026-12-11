import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { BarEdge, ClockDigits, useMarginConfig } from "./theme";
import { splitStackedClock, useClock, useIslandDateTime, useWidgetClock } from "./modules/clock";
import { DotMatrixText, isDotMatrixCompatible } from "./modules/dotDigits";
import {
  CLOSE_DELAY_MS,
  computeHitRectForView,
  computeProgressPercent,
  formatMediaSubtitle,
  formatMediaTime,
  formatMediaTitle,
  interpolatePositionMs,
  nextProgressTickDelayMs,
  selectIslandView,
} from "./modules/media";
import { useMediaSession } from "./modules/useMediaSession";

type AppView = "island" | "widgets" | "bar";

function getViewParams(): { view: AppView; monitorName: string | null; windowLabel: string } {
  const params = new URLSearchParams(window.location.search);
  const rawView = params.get("view");
  const view: AppView =
    rawView === "island" ? "island" : rawView === "widgets" ? "widgets" : "bar";
  const monitorName = params.get("monitor");
  const defaultLabel = view === "island" ? "island" : view === "widgets" ? "widgets" : "bar";
  const windowLabel = params.get("label") || defaultLabel;
  return { view, monitorName, windowLabel };
}

function IslandView() {
  const { revision } = useMarginConfig("island", null);
  const { shortDate } = useIslandDateTime();
  const {
    effectiveState: effectiveIsland,
    nowMs,
    media,
    safeCoverArt,
    sendControl,
    setHovered,
    markArtBroken,
  } = useMediaSession();

  const [displayPositionMs, setDisplayPositionMs] = useState(0);

  const closeTimerRef = useRef<number | null>(null);
  const trackFillRef = useRef<HTMLSpanElement | null>(null);

  useEffect(() => {
    let disposed = false;
    let unlistenHover: (() => void) | undefined;

    void listen<boolean>("island-hover", (event) => {
      if (disposed) return;
      const isOver = Boolean(event.payload);
      if (isOver) {
        if (closeTimerRef.current !== null) {
          window.clearTimeout(closeTimerRef.current);
          closeTimerRef.current = null;
        }
        setHovered(true);
      } else if (closeTimerRef.current === null) {
        closeTimerRef.current = window.setTimeout(() => {
          closeTimerRef.current = null;
          if (!disposed) {
            setHovered(false);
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

    return () => {
      disposed = true;
      if (closeTimerRef.current !== null) {
        window.clearTimeout(closeTimerRef.current);
        closeTimerRef.current = null;
      }
      if (unlistenHover) unlistenHover();
    };
  }, [setHovered]);

  const view = selectIslandView(effectiveIsland, nowMs);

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

  const preventFocusSteal = useCallback((e: React.MouseEvent) => {
    e.preventDefault();
  }, []);

  const isIdle = view.status === "idle";
  const displayTitle = isIdle ? "nothing playing" : formatMediaTitle(media);
  const subtitle = isIdle ? "" : formatMediaSubtitle(media.artist, media.app_name);
  const isPlaying = view.status === "playing";
  const progressPct = isIdle
    ? 0
    : computeProgressPercent(displayPositionMs, media.duration_ms);
  const elapsedText = isIdle ? "--:--" : formatMediaTime(displayPositionMs);
  const totalText =
    !isIdle && media.duration_ms > 0 ? formatMediaTime(media.duration_ms) : "--:--";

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
            {safeCoverArt && (
              <img
                className="island-art-img"
                src={safeCoverArt}
                alt=""
                draggable={false}
                onError={() => markArtBroken(safeCoverArt)}
              />
            )}
          </span>
          <span className="island-name">{displayTitle}</span>
          <span className="island-eq" aria-hidden="true">
            <i />
            <i />
            <i />
            <i />
          </span>
        </div>

        <div className="island-pill" aria-hidden="true">
          <span className="island-eq">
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
              {safeCoverArt && (
                <img
                  className="island-art-img"
                  src={safeCoverArt}
                  alt=""
                  draggable={false}
                  onError={() => markArtBroken(safeCoverArt)}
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

function WidgetsView({ windowLabel }: { windowLabel: string }) {
  const { revision } = useMarginConfig(windowLabel, null);
  const { time, date } = useWidgetClock();
  const {
    effectiveState,
    media,
    safeCoverArt,
    sendControl,
    markArtBroken,
  } = useMediaSession();

  const [displayPositionMs, setDisplayPositionMs] = useState(0);

  const stackRef = useRef<HTMLDivElement | null>(null);
  const clockCardRef = useRef<HTMLElement | null>(null);
  const mediaCardRef = useRef<HTMLElement | null>(null);
  const lastLayoutKeyRef = useRef<string>("");

  const showMedia = media.status !== "idle";
  const syncedAtMs = effectiveState.positionSyncedAtMs;

  // Update progress on whole-second boundaries only while playing (no 60fps animation loop).
  useEffect(() => {
    if (!showMedia) {
      setDisplayPositionMs(0);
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

    if (media.status !== "playing") {
      return;
    }

    let timeoutId: number | undefined;
    const scheduleNext = (currentPos: number) => {
      const delay = nextProgressTickDelayMs(
        currentPos,
        media.duration_ms,
        media.playback_rate,
      );
      if (delay === null) {
        return;
      }
      timeoutId = window.setTimeout(() => {
        const nextPos = computeNow();
        setDisplayPositionMs(nextPos);
        scheduleNext(nextPos);
      }, delay);
    };

    scheduleNext(initial);
    return () => {
      if (timeoutId !== undefined) {
        window.clearTimeout(timeoutId);
      }
    };
  }, [showMedia, media, syncedAtMs]);

  const reportLayout = useCallback(() => {
    const stackEl = stackRef.current;
    const clockEl = clockCardRef.current;
    if (!stackEl || !clockEl) {
      return;
    }

    const stackRect = stackEl.getBoundingClientRect();
    if (stackRect.width <= 0 || stackRect.height <= 0) {
      return;
    }

    const cards: { x: number; y: number; width: number; height: number; radius: number }[] = [];
    for (const el of [clockEl, mediaCardRef.current]) {
      if (!el) continue;
      const r = el.getBoundingClientRect();
      if (r.width > 0 && r.height > 0) {
        cards.push({
          x: Math.round((r.left - stackRect.left) * 10) / 10,
          y: Math.round((r.top - stackRect.top) * 10) / 10,
          width: Math.round(r.width * 10) / 10,
          height: Math.round(r.height * 10) / 10,
          radius: 20,
        });
      }
    }
    if (cards.length === 0) {
      return;
    }

    const width = Math.ceil(stackRect.width);
    const height = Math.ceil(stackRect.height);
    const key = `${width}x${height}:${cards
      .map((c) => `${c.x},${c.y},${c.width},${c.height}`)
      .join("|")}`;
    if (lastLayoutKeyRef.current === key) {
      return;
    }
    lastLayoutKeyRef.current = key;

    void invoke("set_widgets_layout", { width, height, cards }).catch((err) => {
      console.error("set_widgets_layout failed:", err);
    });
  }, []);

  useLayoutEffect(() => {
    reportLayout();
  }, [reportLayout, showMedia, revision]);

  useEffect(() => {
    const stackEl = stackRef.current;
    if (!stackEl) {
      return;
    }

    const observer = new ResizeObserver(() => {
      reportLayout();
    });
    observer.observe(stackEl);

    let disposed = false;
    if (document.fonts?.ready) {
      void document.fonts.ready.then(() => {
        if (!disposed) {
          reportLayout();
        }
      });
    }

    return () => {
      disposed = true;
      observer.disconnect();
    };
  }, [reportLayout]);

  const preventFocusSteal = useCallback((e: React.MouseEvent) => {
    e.preventDefault();
  }, []);

  const displayTitle = formatMediaTitle(media);
  const subtitle = showMedia ? formatMediaSubtitle(media.artist, media.app_name) : "";
  const isPlaying = media.status === "playing";
  const progressPct = showMedia
    ? computeProgressPercent(displayPositionMs, media.duration_ms)
    : 0;
  const elapsedText = showMedia ? formatMediaTime(displayPositionMs) : "--:--";
  const totalText =
    showMedia && media.duration_ms > 0 ? formatMediaTime(media.duration_ms) : "--:--";

  return (
    <main className="widgets-stage" onMouseDown={preventFocusSteal}>
      <div className="widgets-stack" ref={stackRef}>
        <section
          className="widget-card widget-clock"
          ref={clockCardRef}
          aria-label={`${time}, ${date}`}
        >
          <div className="widget-clock-time">{time}</div>
          <div className="widget-clock-date">
            <span className="widget-clock-dot" aria-hidden="true" />
            <span className="widget-clock-date-text">{date}</span>
          </div>
        </section>

        {showMedia && (
          <section
            className="widget-card widget-media"
            ref={mediaCardRef}
            aria-label={`${displayTitle}${subtitle ? ` — ${subtitle}` : ""}`}
          >
            <div className="widget-media-head">
              <span className="widget-media-art" aria-hidden="true">
                {safeCoverArt && (
                  <img
                    className="widget-media-art-img"
                    src={safeCoverArt}
                    alt=""
                    draggable={false}
                    onError={() => markArtBroken(safeCoverArt)}
                  />
                )}
              </span>
              <div className="widget-media-meta">
                <strong className="widget-media-title" title={displayTitle}>
                  {displayTitle}
                </strong>
                {subtitle && (
                  <small className="widget-media-sub" title={subtitle}>
                    {subtitle}
                  </small>
                )}
              </div>
            </div>

            <div className="widget-media-bar">
              <span>{elapsedText}</span>
              <div className="widget-media-track" aria-hidden="true">
                <span style={{ width: `${progressPct}%` }} />
              </div>
              <span>{totalText}</span>
            </div>

            <div className="widget-media-ctl">
              <button
                type="button"
                aria-label="Previous"
                disabled={!media.controls.can_previous}
                onMouseDown={preventFocusSteal}
                onClick={() => sendControl("previous")}
              >
                <svg width="16" height="16" viewBox="0 0 16 16" fill="currentColor" aria-hidden="true">
                  <path d="M2 3h2v10H2zM14 3v10L5 8z" />
                </svg>
              </button>

              <button
                type="button"
                aria-label={isPlaying ? "Pause" : "Play"}
                disabled={!media.controls.can_play_pause}
                onMouseDown={preventFocusSteal}
                onClick={() => sendControl("play_pause")}
              >
                {isPlaying ? (
                  <svg width="16" height="16" viewBox="0 0 16 16" fill="currentColor" aria-hidden="true">
                    <path d="M4 3h3v10H4zM9 3h3v10H9z" />
                  </svg>
                ) : (
                  <svg width="16" height="16" viewBox="0 0 16 16" fill="currentColor" aria-hidden="true">
                    <path d="M4 3v10l9-5z" />
                  </svg>
                )}
              </button>

              <button
                type="button"
                aria-label="Next"
                disabled={!media.controls.can_next}
                onMouseDown={preventFocusSteal}
                onClick={() => sendControl("next")}
              >
                <svg width="16" height="16" viewBox="0 0 16 16" fill="currentColor" aria-hidden="true">
                  <path d="M12 3h2v10h-2zM2 3v10l9-5z" />
                </svg>
              </button>
            </div>
          </section>
        )}
      </div>
    </main>
  );
}

export default function App() {
  const { view, monitorName, windowLabel } = getViewParams();
  if (view === "island") {
    return <IslandView />;
  }
  if (view === "widgets") {
    return <WidgetsView windowLabel={windowLabel} />;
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
