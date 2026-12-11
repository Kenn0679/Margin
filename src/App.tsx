import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { BarEdge, ClockDigits, useMarginConfig } from "./theme";
import { splitStackedClock, useClock, useIslandDate, useWidgetClock } from "./modules/clock";
import { DotMatrixText, isDotMatrixCompatible } from "./modules/dotDigits";
import {
  CLOSE_DELAY_MS,
  DEFAULT_BAR_HEIGHT,
  ISLAND_SHOW_TITLE,
  computeHitRectForView,
  computeProgressPercent,
  formatMediaSubtitle,
  formatMediaTime,
  formatMediaTitle,
  interpolatePositionMs,
  nextProgressTickDelayMs,
  selectIslandView,
  shouldAnimateIslandEqualiser,
  shouldRunIslandProgressLoop,
} from "./modules/media";
import { useMediaSession } from "./modules/useMediaSession";
import {
  INITIAL_SYSTEM_STATS_PAYLOAD,
  SystemStatsPayload,
  clampPercent,
  formatCpuPercent,
  formatRamSummary,
} from "./modules/systemStats";
import {
  BATTERY_RING_CIRCUMFERENCE,
  BATTERY_RING_RADIUS,
  BATTERY_RING_SIZE,
  BatteriesPayload,
  BatteryDeviceKind,
  INITIAL_BATTERIES_PAYLOAD,
  clampBatteryPercent,
  computeRingDashOffset,
  formatBatteryCaption,
  getBatteryRingTone,
} from "./modules/batteries";
import {
  DEFAULT_POMODORO_PAYLOAD,
  PomodoroAction,
  PomodoroPayload,
  formatPomodoroPhase,
  formatPomodoroRound,
  formatPomodoroTime,
  isPomodoroVisibleInIsland,
} from "./modules/pomodoro";
import {
  INITIAL_NOTES_PAYLOAD,
  NotesPayload,
  formatNotesOpenCount,
  isNotesAtLimit,
  normalizeDraftForSubmit,
  shouldCancelNoteFocusKeyDown,
  shouldSubmitNoteKeyDown,
} from "./modules/notes";
import {
  INITIAL_WEATHER_PAYLOAD,
  WEATHER_ICON_SIZE,
  WeatherIcon,
  WeatherPayload,
  formatHighLow,
  formatOfflineTime,
  formatTemperature,
  formatWeatherAriaLabel,
} from "./modules/weather";

type AppView = "island" | "widgets" | "bar";
type WidgetKind = "clock" | "now_playing" | "system" | "batteries" | "pomodoro" | "notes" | "weather";

function parseWidgetKind(raw: string | null): WidgetKind {
  switch (raw) {
    case "now_playing":
      return "now_playing";
    case "system":
      return "system";
    case "batteries":
      return "batteries";
    case "pomodoro":
      return "pomodoro";
    case "notes":
      return "notes";
    case "weather":
      return "weather";
    case "clock":
    default:
      return "clock";
  }
}

function getViewParams(): {
  view: AppView;
  monitorName: string | null;
  windowLabel: string;
  widgetKind: WidgetKind;
} {
  const params = new URLSearchParams(window.location.search);
  const rawView = params.get("view");
  const view: AppView =
    rawView === "island" ? "island" : rawView === "widgets" ? "widgets" : "bar";
  const monitorName = params.get("monitor");
  const defaultLabel = view === "island" ? "island" : view === "widgets" ? "widgets" : "bar";
  const windowLabel = params.get("label") || defaultLabel;
  const widgetKind = parseWidgetKind(params.get("widget"));
  return { view, monitorName, windowLabel, widgetKind };
}

function usePomodoro(): {
  pomodoro: PomodoroPayload;
  sendAction: (action: PomodoroAction) => void;
} {
  const [pomodoro, setPomodoro] = useState<PomodoroPayload>(DEFAULT_POMODORO_PAYLOAD);

  useEffect(() => {
    let disposed = false;
    let receivedEvent = false;
    let unlisten: (() => void) | undefined;

    void listen<PomodoroPayload>("pomodoro-updated", (event) => {
      if (!disposed) {
        receivedEvent = true;
        setPomodoro(event.payload);
      }
    }).then((fn) => {
      if (disposed) {
        fn();
      } else {
        unlisten = fn;
      }
    });

    void invoke<PomodoroPayload>("get_pomodoro_state")
      .then((payload) => {
        if (!disposed && !receivedEvent) {
          setPomodoro(payload);
        }
      })
      .catch((err) => {
        console.error("get_pomodoro_state failed:", err);
      });

    return () => {
      disposed = true;
      if (unlisten) unlisten();
    };
  }, []);

  const sendAction = useCallback((action: PomodoroAction) => {
    void invoke("pomodoro_action", { action }).catch((err) => {
      console.error("pomodoro_action failed:", err);
    });
  }, []);

  return { pomodoro, sendAction };
}

function useDocumentVisible(): boolean {
  const [visible, setVisible] = useState(() => !document.hidden);

  useEffect(() => {
    const onVisibilityChange = () => {
      setVisible(!document.hidden);
    };
    document.addEventListener("visibilitychange", onVisibilityChange);
    return () => document.removeEventListener("visibilitychange", onVisibilityChange);
  }, []);

  return visible;
}

function IslandView() {
  const { config, effectiveEdge, revision } = useMarginConfig("island", null);
  const shortDate = useIslandDate();
  const documentVisible = useDocumentVisible();
  const { pomodoro } = usePomodoro();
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

  const barHeight = config?.bar.height ?? DEFAULT_BAR_HEIGHT;
  const primaryBarOnTop = config !== null && effectiveEdge === "top";
  const timerInIsland = isPomodoroVisibleInIsland(pomodoro);
  const view = selectIslandView(
    effectiveIsland,
    nowMs,
    ISLAND_SHOW_TITLE,
    timerInIsland,
    primaryBarOnTop,
  );

  // Keep Rust click-through hit region synced with the active pill state and bar height.
  const reportHitRect = useCallback(() => {
    const rect = computeHitRectForView(view.kind, window.innerWidth, barHeight);
    void invoke("set_island_pill_rect", {
      x: rect.x,
      y: rect.y,
      width: rect.width,
      height: rect.height,
      radius: rect.radius,
      expandsToOpen: rect.expandsToOpen,
      isOpen: rect.isOpen,
    }).catch((err) => {
      console.error("set_island_pill_rect failed:", err);
    });
  }, [view.kind, barHeight]);

  useEffect(() => {
    reportHitRect();
    window.addEventListener("resize", reportHitRect);
    return () => window.removeEventListener("resize", reportHitRect);
  }, [reportHitRect, revision]);

  const syncedAtMs = effectiveIsland.positionSyncedAtMs;
  const runProgressLoop = shouldRunIslandProgressLoop(
    view.kind,
    view.status,
    media.status,
    documentVisible,
  );
  const animateEqualiser = shouldAnimateIslandEqualiser(
    view.kind,
    view.status,
    documentVisible,
  );

  // Smooth progress interpolation only while Hover ("open") is visible and playing.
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

    if (!documentVisible) {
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

    if (!runProgressLoop) {
      return;
    }

    if (media.duration_ms > 0 && initial >= media.duration_ms) {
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
  }, [view.kind, view.status, media, syncedAtMs, documentVisible, runProgressLoop]);

  const preventFocusSteal = useCallback((e: React.MouseEvent) => {
    e.preventDefault();
  }, []);

  const isIdle = view.status === "idle";
  const displayTitle = isIdle ? "nothing playing" : formatMediaTitle(media);
  const subtitle = isIdle ? "" : formatMediaSubtitle(media.artist, media.app_name);
  const isPlaying = view.status === "playing";
  const timerPhaseLabel = formatPomodoroPhase(pomodoro.phase);
  const timerTimeText = formatPomodoroTime(pomodoro.remaining_ms);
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
        data-eq-animating={animateEqualiser ? "true" : "false"}
        role="region"
        aria-label={
          view.kind === "timer"
            ? `${timerPhaseLabel}, ${timerTimeText}`
            : view.kind === "date"
              ? shortDate
              : isIdle
                ? "nothing playing"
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

        <div className="island-date">
          <span className="island-dot" aria-hidden="true" />
          <span className="island-date-text">{shortDate}</span>
        </div>

        <div className="island-timer">
          <span className="island-dot" aria-hidden="true" />
          <span className="island-timer-phase">{timerPhaseLabel}</span>
          <span className="island-timer-time">{timerTimeText}</span>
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

function isEventInsideButton(e: React.MouseEvent<HTMLElement>): boolean {
  const target = e.target as Element | null;
  if (target?.closest("button")) {
    return true;
  }
  const buttons = e.currentTarget.querySelectorAll("button");
  for (const btn of buttons) {
    const r = btn.getBoundingClientRect();
    if (e.clientX >= r.left && e.clientX <= r.right && e.clientY >= r.top && e.clientY <= r.bottom) {
      return true;
    }
  }
  return false;
}

function useWidgetWindow({
  windowLabel,
  widgetId,
  cardRef,
  visible,
}: {
  windowLabel: string;
  widgetId: WidgetKind;
  cardRef: React.RefObject<HTMLElement | null>;
  visible: boolean;
}) {
  const { config, revision } = useMarginConfig(windowLabel, null);
  const locked = config?.widgets.locked ?? false;
  const lastLayoutKeyRef = useRef<string>("");

  const reportLayout = useCallback(() => {
    if (!visible) {
      const key = "hidden";
      if (lastLayoutKeyRef.current === key) {
        return;
      }
      lastLayoutKeyRef.current = key;
      void invoke("set_widget_layout", {
        widget: widgetId,
        width: 320,
        height: 180,
        radius: 20,
        visible: false,
      }).catch((err) => {
        console.error("set_widget_layout failed:", err);
      });
      return;
    }

    const cardEl = cardRef.current;
    if (!cardEl) {
      return;
    }
    const r = cardEl.getBoundingClientRect();
    if (r.width <= 0 || r.height <= 0) {
      return;
    }

    const width = Math.ceil(r.width);
    const height = Math.ceil(r.height);
    const key = `visible:${width}x${height}`;
    if (lastLayoutKeyRef.current === key) {
      return;
    }
    lastLayoutKeyRef.current = key;

    void invoke("set_widget_layout", {
      widget: widgetId,
      width,
      height,
      radius: 20,
      visible: true,
    }).catch((err) => {
      console.error("set_widget_layout failed:", err);
    });
  }, [cardRef, visible, widgetId]);

  useLayoutEffect(() => {
    reportLayout();
  }, [reportLayout, revision]);

  useEffect(() => {
    if (!visible) {
      return;
    }
    const cardEl = cardRef.current;
    if (!cardEl) {
      return;
    }

    const observer = new ResizeObserver(() => {
      reportLayout();
    });
    observer.observe(cardEl);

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
  }, [cardRef, reportLayout, visible]);

  const preventFocusSteal = useCallback((e: React.MouseEvent) => {
    e.preventDefault();
  }, []);

  const handleCardMouseDown = useCallback(
    (e: React.MouseEvent<HTMLElement>) => {
      e.preventDefault();
      if (locked || e.button !== 0 || isEventInsideButton(e)) {
        return;
      }
      const rect = e.currentTarget.getBoundingClientRect();
      void invoke("start_widget_drag", {
        widget: widgetId,
        offsetX: e.clientX - rect.left,
        offsetY: e.clientY - rect.top,
      }).catch((err) => {
        console.error("start_widget_drag failed:", err);
      });
    },
    [locked, widgetId],
  );

  return { locked, preventFocusSteal, handleCardMouseDown };
}

function ClockWidgetView({ windowLabel }: { windowLabel: string }) {
  const { time, date } = useWidgetClock();
  const cardRef = useRef<HTMLElement | null>(null);
  const { locked, preventFocusSteal, handleCardMouseDown } = useWidgetWindow({
    windowLabel,
    widgetId: "clock",
    cardRef,
    visible: true,
  });

  return (
    <main className="widgets-stage" onMouseDown={preventFocusSteal}>
      <section
        className="widget-card widget-clock"
        ref={cardRef}
        data-draggable={!locked ? "true" : undefined}
        aria-label={`${time}, ${date}`}
        onMouseDown={handleCardMouseDown}
      >
        <div className="widget-clock-time">{time}</div>
        <div className="widget-clock-date">
          <span className="widget-clock-dot" aria-hidden="true" />
          <span className="widget-clock-date-text">{date}</span>
        </div>
      </section>
    </main>
  );
}

function NowPlayingWidgetView({ windowLabel }: { windowLabel: string }) {
  const {
    effectiveState,
    media,
    safeCoverArt,
    sendControl,
    markArtBroken,
  } = useMediaSession();

  const [displayPositionMs, setDisplayPositionMs] = useState(0);
  const cardRef = useRef<HTMLElement | null>(null);
  const documentVisible = useDocumentVisible();

  const showMedia = media.status !== "idle";
  const syncedAtMs = effectiveState.positionSyncedAtMs;

  const { locked, preventFocusSteal, handleCardMouseDown } = useWidgetWindow({
    windowLabel,
    widgetId: "now_playing",
    cardRef,
    visible: showMedia,
  });

  // Update progress on whole-second boundaries only while visible and playing (no 60fps loop).
  useEffect(() => {
    if (!showMedia) {
      setDisplayPositionMs(0);
      return;
    }

    if (!documentVisible) {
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
  }, [showMedia, media, syncedAtMs, documentVisible]);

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
      {showMedia && (
        <section
          className="widget-card widget-media"
          ref={cardRef}
          data-draggable={!locked ? "true" : undefined}
          aria-label={`${displayTitle}${subtitle ? ` — ${subtitle}` : ""}`}
          onMouseDown={handleCardMouseDown}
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
    </main>
  );
}

function useSystemStats(): SystemStatsPayload {
  const [stats, setStats] = useState<SystemStatsPayload>(INITIAL_SYSTEM_STATS_PAYLOAD);

  useEffect(() => {
    let disposed = false;
    let receivedEvent = false;
    let unlisten: (() => void) | undefined;

    void listen<SystemStatsPayload>("system-stats-updated", (event) => {
      if (!disposed) {
        receivedEvent = true;
        setStats(event.payload);
      }
    }).then((fn) => {
      if (disposed) {
        fn();
      } else {
        unlisten = fn;
      }
    });

    void invoke<SystemStatsPayload>("get_system_stats")
      .then((payload) => {
        if (!disposed && !receivedEvent) {
          setStats(payload);
        }
      })
      .catch((err) => {
        console.error("get_system_stats failed:", err);
      });

    return () => {
      disposed = true;
      if (unlisten) unlisten();
    };
  }, []);

  return stats;
}

function SystemWidgetView({ windowLabel }: { windowLabel: string }) {
  const stats = useSystemStats();
  const cardRef = useRef<HTMLElement | null>(null);
  const { locked, preventFocusSteal, handleCardMouseDown } = useWidgetWindow({
    windowLabel,
    widgetId: "system",
    cardRef,
    visible: true,
  });

  const cpuPct = clampPercent(stats.cpu_percent);
  const cpuText = formatCpuPercent(stats.cpu_percent);
  const ramPct = stats.ram_total_bytes > 0 ? clampPercent(stats.ram_percent) : 0;
  const ramText = formatRamSummary(
    stats.ram_used_bytes,
    stats.ram_total_bytes,
    stats.ram_percent,
  );

  return (
    <main className="widgets-stage" onMouseDown={preventFocusSteal}>
      <section
        className="widget-card widget-system"
        ref={cardRef}
        data-draggable={!locked ? "true" : undefined}
        aria-label={`System: CPU ${cpuText}, RAM ${ramText}`}
        onMouseDown={handleCardMouseDown}
      >
        <div className="widget-label">System</div>

        <div className="widget-system-rows">
          <div className="widget-system-row">
            <div className="widget-system-head">
              <span className="widget-system-name">CPU</span>
              <span className="widget-system-val">{cpuText}</span>
            </div>
            <div className="widget-system-track" aria-hidden="true">
              <span style={{ width: `${cpuPct}%` }} />
            </div>
          </div>

          <div className="widget-system-row">
            <div className="widget-system-head">
              <span className="widget-system-name">RAM</span>
              <span className="widget-system-val">{ramText}</span>
            </div>
            <div className="widget-system-track" aria-hidden="true">
              <span style={{ width: `${ramPct}%` }} />
            </div>
          </div>
        </div>
      </section>
    </main>
  );
}

function useBatteries(): BatteriesPayload {
  const [data, setData] = useState<BatteriesPayload>(INITIAL_BATTERIES_PAYLOAD);

  useEffect(() => {
    let disposed = false;
    let receivedEvent = false;
    let unlisten: (() => void) | undefined;

    void listen<BatteriesPayload>("batteries-updated", (event) => {
      if (!disposed) {
        receivedEvent = true;
        setData(event.payload);
      }
    }).then((fn) => {
      if (disposed) {
        fn();
      } else {
        unlisten = fn;
      }
    });

    void invoke<BatteriesPayload>("get_batteries_state")
      .then((payload) => {
        if (!disposed && !receivedEvent) {
          setData(payload);
        }
      })
      .catch((err) => {
        console.error("get_batteries_state failed:", err);
      });

    return () => {
      disposed = true;
      if (unlisten) unlisten();
    };
  }, []);

  return data;
}

function BatteryDeviceIcon({ kind }: { kind: BatteryDeviceKind }) {
  switch (kind) {
    case "pc":
      return (
        <svg className="widget-battery-icon" width="18" height="18" viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
          <rect x="2.5" y="3.5" width="15" height="10.5" rx="1.75" />
          <path d="M7.5 16.5h5M10 14v2.5" />
        </svg>
      );
    case "headphones":
      return (
        <svg className="widget-battery-icon" width="18" height="18" viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
          <path d="M3.5 12v-1.5a6.5 6.5 0 0 1 13 0V12" />
          <rect x="2.5" y="11" width="3" height="5.5" rx="1.25" />
          <rect x="14.5" y="11" width="3" height="5.5" rx="1.25" />
        </svg>
      );
    case "speaker":
      return (
        <svg className="widget-battery-icon" width="18" height="18" viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
          <rect x="5" y="2.5" width="10" height="15" rx="2" />
          <circle cx="10" cy="6.5" r="1.1" />
          <circle cx="10" cy="12.5" r="2.5" />
        </svg>
      );
    case "mouse":
      return (
        <svg className="widget-battery-icon" width="18" height="18" viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
          <rect x="5.5" y="2.5" width="9" height="15" rx="4.5" />
          <path d="M10 6v2.5" />
        </svg>
      );
    case "keyboard":
      return (
        <svg className="widget-battery-icon" width="18" height="18" viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
          <rect x="2.5" y="5" width="15" height="10" rx="1.75" />
          <path d="M5.5 8.5h1M8.5 8.5h1M11.5 8.5h1M14.5 8.5h0M6.5 12h7" />
        </svg>
      );
    case "gamepad":
      return (
        <svg className="widget-battery-icon" width="18" height="18" viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
          <path d="M5.5 6.5h9a3 3 0 0 1 2.9 3.7l-.7 3.1a2.1 2.1 0 0 1-3.5 1l-1.5-1.4H8.3l-1.5 1.4a2.1 2.1 0 0 1-3.5-1l-.7-3.1a3 3 0 0 1 2.9-3.7Z" />
          <path d="M6.5 9.2v2.2M5.4 10.3h2.2" />
          <circle cx="13.8" cy="9.6" r="0.6" fill="currentColor" stroke="none" />
          <circle cx="12.4" cy="11" r="0.6" fill="currentColor" stroke="none" />
        </svg>
      );
    case "phone":
      return (
        <svg className="widget-battery-icon" width="18" height="18" viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
          <rect x="5.5" y="2.5" width="9" height="15" rx="1.75" />
          <path d="M9 14.75h2" />
        </svg>
      );
    case "bluetooth":
    default:
      return (
        <svg className="widget-battery-icon" width="18" height="18" viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
          <path d="M6.5 6.5 13.5 13l-3.5 3.5V3.5L13.5 7l-7 6.5" />
        </svg>
      );
  }
}

function BatteriesWidgetView({ windowLabel }: { windowLabel: string }) {
  const { devices } = useBatteries();
  const cardRef = useRef<HTMLElement | null>(null);
  const { locked, preventFocusSteal, handleCardMouseDown } = useWidgetWindow({
    windowLabel,
    widgetId: "batteries",
    cardRef,
    visible: true,
  });

  const list = devices.length > 0 ? devices : INITIAL_BATTERIES_PAYLOAD.devices;
  const ringCenter = BATTERY_RING_SIZE / 2;

  return (
    <main className="widgets-stage" onMouseDown={preventFocusSteal}>
      <section
        className="widget-card widget-batteries"
        ref={cardRef}
        data-draggable={!locked ? "true" : undefined}
        aria-label="Batteries"
        onMouseDown={handleCardMouseDown}
      >
        <div className="widget-label">Batteries</div>

        <div className="widget-batteries-grid">
          {list.map((device) => {
            const pct = clampBatteryPercent(device.percent);
            const tone = getBatteryRingTone(pct, device.charging);
            const dashOffset = computeRingDashOffset(pct);
            const caption = formatBatteryCaption(pct);

            return (
              <div
                key={device.id}
                className="widget-battery-item"
                aria-label={`${device.name}: ${caption.text}${device.charging ? ", charging" : ""}`}
              >
                <div className="widget-battery-ring">
                  <svg
                    className="widget-battery-svg"
                    width={BATTERY_RING_SIZE}
                    height={BATTERY_RING_SIZE}
                    viewBox={`0 0 ${BATTERY_RING_SIZE} ${BATTERY_RING_SIZE}`}
                    aria-hidden="true"
                  >
                    <circle
                      className="widget-battery-track"
                      cx={ringCenter}
                      cy={ringCenter}
                      r={BATTERY_RING_RADIUS}
                    />
                    {tone !== "none" && pct !== null && pct > 0 && (
                      <circle
                        className="widget-battery-arc"
                        data-tone={tone}
                        cx={ringCenter}
                        cy={ringCenter}
                        r={BATTERY_RING_RADIUS}
                        strokeDasharray={BATTERY_RING_CIRCUMFERENCE}
                        strokeDashoffset={dashOffset}
                        transform={`rotate(-90 ${ringCenter} ${ringCenter})`}
                      />
                    )}
                  </svg>
                  <BatteryDeviceIcon kind={device.kind} />
                </div>

                <span className="widget-battery-name" title={device.name}>
                  {device.name}
                </span>

                <span
                  className={
                    caption.isPluggedIn
                      ? "widget-battery-caption"
                      : "widget-battery-pct"
                  }
                >
                  {device.charging && !caption.isPluggedIn && (
                    <svg
                      className="widget-battery-bolt"
                      width="10"
                      height="10"
                      viewBox="0 0 12 12"
                      fill="currentColor"
                      aria-hidden="true"
                    >
                      <path d="M6.8 1 2.5 6.8h3.1L5.2 11l4.3-5.8H6.4L6.8 1Z" />
                    </svg>
                  )}
                  {caption.text}
                </span>
              </div>
            );
          })}
        </div>
      </section>
    </main>
  );
}

function PomodoroWidgetView({ windowLabel }: { windowLabel: string }) {
  const { pomodoro, sendAction } = usePomodoro();
  const cardRef = useRef<HTMLElement | null>(null);
  const { locked, preventFocusSteal, handleCardMouseDown } = useWidgetWindow({
    windowLabel,
    widgetId: "pomodoro",
    cardRef,
    visible: true,
  });

  const phaseLabel = formatPomodoroPhase(pomodoro.phase);
  const roundLabel = formatPomodoroRound(pomodoro.round, pomodoro.total_rounds);
  const timeText = formatPomodoroTime(pomodoro.remaining_ms);
  const isRunning = pomodoro.status === "running";

  return (
    <main className="widgets-stage" onMouseDown={preventFocusSteal}>
      <section
        className="widget-card widget-pomodoro"
        ref={cardRef}
        data-draggable={!locked ? "true" : undefined}
        aria-label={`${phaseLabel}, ${roundLabel}, ${timeText}`}
        onMouseDown={handleCardMouseDown}
      >
        <div className="widget-pomodoro-head">
          <span className="widget-label">{phaseLabel}</span>
          <span className="widget-pomodoro-round">{roundLabel}</span>
        </div>

        <div className="widget-pomodoro-time">{timeText}</div>

        <div className="widget-pomodoro-ctl">
          <button
            type="button"
            aria-label={isRunning ? "Pause" : "Start"}
            onMouseDown={preventFocusSteal}
            onClick={() => sendAction("toggle")}
          >
            {isRunning ? (
              <svg width="16" height="16" viewBox="0 0 16 16" fill="currentColor" aria-hidden="true">
                <path d="M4 3h3v10H4zM9 3h3v10H9z" />
              </svg>
            ) : (
              <svg
                className="widget-pomodoro-play"
                width="16"
                height="16"
                viewBox="0 0 16 16"
                fill="currentColor"
                aria-hidden="true"
              >
                <path d="M4 3v10l9-5z" />
              </svg>
            )}
          </button>

          <button
            type="button"
            aria-label="Reset"
            onMouseDown={preventFocusSteal}
            onClick={() => sendAction("reset")}
          >
            <svg
              width="16"
              height="16"
              viewBox="0 0 16 16"
              fill="none"
              stroke="currentColor"
              strokeWidth="1.6"
              strokeLinecap="round"
              strokeLinejoin="round"
              aria-hidden="true"
            >
              <path d="M3.5 8a4.5 4.5 0 1 0 1.2-3.05" />
              <path d="M3.5 3v2.5H6" />
            </svg>
          </button>

          <button
            type="button"
            aria-label="Skip"
            onMouseDown={preventFocusSteal}
            onClick={() => sendAction("skip")}
          >
            <svg width="16" height="16" viewBox="0 0 16 16" fill="currentColor" aria-hidden="true">
              <path d="M12 3h2v10h-2zM2 3v10l9-5z" />
            </svg>
          </button>
        </div>
      </section>
    </main>
  );
}

function useNotes(): {
  notes: NotesPayload;
  addItem: (text: string) => Promise<string | null>;
  toggleItem: (id: string) => Promise<void>;
  removeItem: (id: string) => Promise<void>;
} {
  const [notes, setNotes] = useState<NotesPayload>(INITIAL_NOTES_PAYLOAD);

  useEffect(() => {
    let disposed = false;
    let receivedEvent = false;
    let unlisten: (() => void) | undefined;

    void listen<NotesPayload>("notes-updated", (event) => {
      if (!disposed) {
        receivedEvent = true;
        setNotes(event.payload);
      }
    }).then((fn) => {
      if (disposed) {
        fn();
      } else {
        unlisten = fn;
      }
    });

    void invoke<NotesPayload>("get_notes_state")
      .then((payload) => {
        if (!disposed && !receivedEvent) {
          setNotes(payload);
        }
      })
      .catch((err) => {
        console.error("get_notes_state failed:", err);
      });

    return () => {
      disposed = true;
      if (unlisten) unlisten();
    };
  }, []);

  const addItem = useCallback(async (text: string): Promise<string | null> => {
    try {
      const payload = await invoke<NotesPayload>("notes_add", { text });
      setNotes(payload);
      return null;
    } catch (err) {
      return typeof err === "string" ? err : "write_failed";
    }
  }, []);

  const toggleItem = useCallback(async (id: string): Promise<void> => {
    try {
      const payload = await invoke<NotesPayload>("notes_toggle", { id });
      setNotes(payload);
    } catch (err) {
      console.error("notes_toggle failed:", err);
    }
  }, []);

  const removeItem = useCallback(async (id: string): Promise<void> => {
    try {
      const payload = await invoke<NotesPayload>("notes_remove", { id });
      setNotes(payload);
    } catch (err) {
      console.error("notes_remove failed:", err);
    }
  }, []);

  return { notes, addItem, toggleItem, removeItem };
}

function NotesWidgetView({ windowLabel }: { windowLabel: string }) {
  const { notes, addItem, toggleItem, removeItem } = useNotes();
  const [draft, setDraft] = useState("");
  const [submitHint, setSubmitHint] = useState<string | null>(null);
  const cardRef = useRef<HTMLElement | null>(null);
  const listRef = useRef<HTMLUListElement | null>(null);
  const inputRef = useRef<HTMLInputElement | null>(null);
  const isComposingRef = useRef(false);
  const submittingRef = useRef(false);

  const { locked, preventFocusSteal } = useWidgetWindow({
    windowLabel,
    widgetId: "notes",
    cardRef,
    visible: true,
  });

  useEffect(() => {
    if (!notes.available) {
      void invoke("notes_end_input", { restorePrevious: false }).catch((err) => {
        console.error("notes_end_input failed:", err);
      });
    }
  }, [notes.available]);

  const handleStageMouseDown = useCallback((e: React.MouseEvent<HTMLElement>) => {
    const target = e.target as Element | null;
    if (target?.closest("input, .widget-notes-list")) {
      return;
    }
    e.preventDefault();
  }, []);

  const handleNotesCardMouseDown = useCallback(
    (e: React.MouseEvent<HTMLElement>) => {
      const target = e.target as Element | null;
      if (target?.closest("input, button, .widget-notes-list")) {
        return;
      }
      e.preventDefault();
      if (locked || e.button !== 0) {
        return;
      }
      const rect = e.currentTarget.getBoundingClientRect();
      void invoke("start_widget_drag", {
        widget: "notes",
        offsetX: e.clientX - rect.left,
        offsetY: e.clientY - rect.top,
      }).catch((err) => {
        console.error("start_widget_drag failed:", err);
      });
    },
    [locked],
  );

  const handleInputMouseDown = useCallback(
    (e: React.MouseEvent<HTMLInputElement>) => {
      if (!notes.available || e.button !== 0) {
        return;
      }
      void invoke<boolean>("notes_begin_input")
        .then((focused) => {
          if (focused && inputRef.current && document.activeElement !== inputRef.current) {
            inputRef.current.focus({ preventScroll: true });
          }
        })
        .catch((err) => {
          console.error("notes_begin_input failed:", err);
        });
    },
    [notes.available],
  );

  const handleInputKeyDown = useCallback(
    (e: React.KeyboardEvent<HTMLInputElement>) => {
      const keyLike = {
        key: e.key,
        isComposing: e.nativeEvent.isComposing,
        keyCode: e.keyCode,
        altKey: e.altKey,
        ctrlKey: e.ctrlKey,
        metaKey: e.metaKey,
        shiftKey: e.shiftKey,
      };
      if (!shouldSubmitNoteKeyDown(keyLike, isComposingRef.current)) {
        return;
      }

      e.preventDefault();
      if (!notes.available || submittingRef.current) {
        return;
      }

      const normalized = normalizeDraftForSubmit(draft, notes.max_text_chars);
      if (!normalized) {
        return;
      }

      submittingRef.current = true;
      void addItem(normalized)
        .then((errCode) => {
          if (errCode === null) {
            setDraft("");
            setSubmitHint(null);
            window.requestAnimationFrame(() => {
              if (listRef.current) {
                listRef.current.scrollTop = listRef.current.scrollHeight;
              }
              if (inputRef.current && document.activeElement !== inputRef.current) {
                inputRef.current.focus({ preventScroll: true });
              }
            });
          } else if (errCode === "limit_reached") {
            setSubmitHint(`Limit reached (${notes.max_items})`);
          } else if (errCode === "write_failed") {
            setSubmitHint("Could not save notes");
          }
        })
        .finally(() => {
          submittingRef.current = false;
        });
    },
    [addItem, draft, notes.available, notes.max_items, notes.max_text_chars],
  );

  const handleCardKeyDown = useCallback((e: React.KeyboardEvent<HTMLElement>) => {
    const keyLike = {
      key: e.key,
      isComposing: e.nativeEvent.isComposing,
      keyCode: e.keyCode,
    };

    if (shouldCancelNoteFocusKeyDown(keyLike, isComposingRef.current)) {
      e.preventDefault();
      e.stopPropagation();
      if (document.activeElement instanceof HTMLElement) {
        document.activeElement.blur();
      }
      void invoke("notes_end_input", { restorePrevious: true }).catch((err) => {
        console.error("notes_end_input failed:", err);
      });
      return;
    }

    if (e.key === "Tab" && !isComposingRef.current && !e.nativeEvent.isComposing) {
      const card = cardRef.current;
      if (!card) {
        return;
      }
      const focusables = Array.from(
        card.querySelectorAll<HTMLElement>(
          'li[tabindex="0"], button:not(:disabled), input:not(:disabled)',
        ),
      );
      if (focusables.length === 0) {
        return;
      }
      const first = focusables[0];
      const last = focusables[focusables.length - 1];
      const active = document.activeElement as HTMLElement | null;

      if (!e.shiftKey && active === last) {
        e.preventDefault();
        first.focus();
      } else if (e.shiftKey && (active === first || !active || !card.contains(active))) {
        e.preventDefault();
        last.focus();
      }
    }
  }, []);

  const handleRemoveClick = useCallback(
    (id: string, e: React.MouseEvent<HTMLButtonElement>) => {
      const wasFocused = document.activeElement === e.currentTarget;
      void removeItem(id).then(() => {
        setSubmitHint(null);
        if (wasFocused && inputRef.current) {
          inputRef.current.focus({ preventScroll: true });
        }
      });
    },
    [removeItem],
  );

  const openCountText = formatNotesOpenCount(notes);
  const atLimit = isNotesAtLimit(notes);

  return (
    <main className="widgets-stage" onMouseDown={handleStageMouseDown}>
      <section
        className="widget-card widget-notes"
        ref={cardRef}
        data-draggable={!locked ? "true" : undefined}
        aria-label={notes.available ? `Notes, ${openCountText} open` : "Notes unavailable"}
        onMouseDown={handleNotesCardMouseDown}
        onKeyDown={handleCardKeyDown}
      >
        <div className="widget-notes-head">
          <span className="widget-label">Notes</span>
          <span
            className="widget-notes-count"
            aria-label={notes.available ? `${openCountText} open` : "Unavailable"}
          >
            {openCountText}
          </span>
        </div>

        {!notes.available ? (
          <div className="widget-notes-unavailable" role="status">
            <span className="widget-notes-unavailable-title">Notes unavailable</span>
            <span className="widget-notes-unavailable-detail">
              notes.json could not be read and was kept untouched
            </span>
          </div>
        ) : (
          notes.items.length > 0 && (
            <ul className="widget-notes-list" ref={listRef} aria-label="Tasks">
              {notes.items.map((item) => (
                <li
                  key={item.id}
                  className="widget-notes-row"
                  tabIndex={0}
                  onMouseDown={preventFocusSteal}
                  onKeyDown={(e) => {
                    if (e.target === e.currentTarget && (e.key === " " || e.key === "Enter")) {
                      e.preventDefault();
                      void toggleItem(item.id);
                    }
                  }}
                >
                  <button
                    type="button"
                    role="checkbox"
                    aria-checked={item.done}
                    aria-label={`${item.done ? "Mark open" : "Mark done"}: ${item.text}`}
                    className="widget-notes-check"
                    data-done={item.done ? "true" : undefined}
                    onMouseDown={preventFocusSteal}
                    onClick={() => void toggleItem(item.id)}
                  >
                    {item.done && (
                      <svg
                        width="10"
                        height="10"
                        viewBox="0 0 12 12"
                        fill="none"
                        stroke="currentColor"
                        strokeWidth="2"
                        strokeLinecap="round"
                        strokeLinejoin="round"
                        aria-hidden="true"
                      >
                        <path d="M2.25 6.25 4.75 8.75 9.75 3.25" />
                      </svg>
                    )}
                  </button>

                  <span
                    className="widget-notes-text"
                    data-done={item.done ? "true" : undefined}
                    title={item.text}
                    onMouseDown={preventFocusSteal}
                    onClick={() => void toggleItem(item.id)}
                  >
                    {item.text}
                  </span>

                  <button
                    type="button"
                    className="widget-notes-remove"
                    aria-label={`Remove: ${item.text}`}
                    onMouseDown={preventFocusSteal}
                    onClick={(e) => handleRemoveClick(item.id, e)}
                  >
                    <svg
                      width="12"
                      height="12"
                      viewBox="0 0 12 12"
                      fill="none"
                      stroke="currentColor"
                      strokeWidth="1.6"
                      strokeLinecap="round"
                      aria-hidden="true"
                    >
                      <path d="M3 3l6 6M9 3 3 9" />
                    </svg>
                  </button>
                </li>
              ))}
            </ul>
          )
        )}

        <div className="widget-notes-add">
          <input
            ref={inputRef}
            type="text"
            className="widget-notes-input"
            placeholder={
              !notes.available
                ? "Notes unavailable"
                : atLimit
                  ? `Limit reached (${notes.max_items})`
                  : "Add a task"
            }
            aria-label="Add a task"
            value={draft}
            maxLength={notes.max_text_chars}
            disabled={!notes.available}
            autoComplete="off"
            spellCheck={false}
            onMouseDown={handleInputMouseDown}
            onCompositionStart={() => {
              isComposingRef.current = true;
            }}
            onCompositionEnd={() => {
              isComposingRef.current = false;
            }}
            onChange={(e) => {
              setDraft(e.target.value);
              if (submitHint) {
                setSubmitHint(null);
              }
            }}
            onKeyDown={handleInputKeyDown}
          />
          {submitHint && (
            <div className="widget-notes-hint" role="status">
              {submitHint}
            </div>
          )}
        </div>
      </section>
    </main>
  );
}

function useWeather(): WeatherPayload {
  const [weather, setWeather] = useState<WeatherPayload>(INITIAL_WEATHER_PAYLOAD);

  useEffect(() => {
    let disposed = false;
    let receivedEvent = false;
    let unlisten: (() => void) | undefined;

    void listen<WeatherPayload>("weather-updated", (event) => {
      if (!disposed) {
        receivedEvent = true;
        setWeather(event.payload);
      }
    }).then((fn) => {
      if (disposed) {
        fn();
      } else {
        unlisten = fn;
      }
    });

    void invoke<WeatherPayload>("get_weather_state")
      .then((payload) => {
        if (!disposed && !receivedEvent) {
          setWeather(payload);
        }
      })
      .catch((err) => {
        console.error("get_weather_state failed:", err);
      });

    return () => {
      disposed = true;
      if (unlisten) unlisten();
    };
  }, []);

  return weather;
}

function WeatherConditionIcon({ icon }: { icon: WeatherIcon }) {
  const common = {
    className: "widget-weather-icon",
    width: WEATHER_ICON_SIZE,
    height: WEATHER_ICON_SIZE,
    viewBox: "0 0 40 40",
    fill: "none",
    stroke: "currentColor",
    strokeWidth: 2,
    strokeLinecap: "round" as const,
    strokeLinejoin: "round" as const,
    "aria-hidden": true,
  };

  switch (icon) {
    case "clear_day":
      return (
        <svg {...common}>
          <circle cx="20" cy="20" r="7" />
          <path d="M20 5.5v3.5M20 31v3.5M5.5 20H9M31 20h3.5M9.75 9.75l2.5 2.5M27.75 27.75l2.5 2.5M30.25 9.75l-2.5 2.5M12.25 27.75l-2.5 2.5" />
        </svg>
      );
    case "clear_night":
      return (
        <svg {...common}>
          <path d="M27.5 24.5A10.5 10.5 0 0 1 15.5 12.5a10.5 10.5 0 1 0 12 12Z" />
        </svg>
      );
    case "partly_cloudy_day":
      return (
        <svg {...common}>
          <path d="M15.5 18a5 5 0 1 1 7.6-4.2" />
          <path d="M17 7.5v2M10.5 10.5l1.4 1.4M8 17h2M23.5 10.5l-1.4 1.4" />
          <path d="M13 30h16.5a5.5 5.5 0 0 0 .8-10.94A7.5 7.5 0 0 0 15.7 18a5.5 5.5 0 0 0-2.7 12Z" />
        </svg>
      );
    case "partly_cloudy_night":
      return (
        <svg {...common}>
          <path d="M19.5 15.5a6.5 6.5 0 0 1-5-8.7 6.5 6.5 0 1 0 8.2 8.2" />
          <path d="M13 30h16.5a5.5 5.5 0 0 0 .8-10.94A7.5 7.5 0 0 0 15.7 18a5.5 5.5 0 0 0-2.7 12Z" />
        </svg>
      );
    case "fog":
      return (
        <svg {...common}>
          <path d="M11 23h18a5 5 0 0 0 .7-9.95A7 7 0 0 0 16 12a5 5 0 0 0-5 11Z" />
          <path d="M9 27.5h22M12 32h16" />
        </svg>
      );
    case "drizzle":
      return (
        <svg {...common}>
          <path d="M11 24h18a5 5 0 0 0 .7-9.95A7 7 0 0 0 16 13a5 5 0 0 0-5 11Z" />
          <path d="M14.5 29l-1 2.5M20.5 29l-1 2.5M26.5 29l-1 2.5" />
        </svg>
      );
    case "rain":
      return (
        <svg {...common}>
          <path d="M11 23h18a5 5 0 0 0 .7-9.95A7 7 0 0 0 16 12a5 5 0 0 0-5 11Z" />
          <path d="M14.5 27.5 12.5 33M20.5 27.5 18.5 33M26.5 27.5 24.5 33" />
        </svg>
      );
    case "snow":
      return (
        <svg {...common}>
          <path d="M11 23h18a5 5 0 0 0 .7-9.95A7 7 0 0 0 16 12a5 5 0 0 0-5 11Z" />
          <path d="M14 28.5v4M12.3 29.5l3.4 2M15.7 29.5l-3.4 2" />
          <path d="M26 28.5v4M24.3 29.5l3.4 2M27.7 29.5l-3.4 2" />
          <circle cx="20" cy="30.5" r="0.75" fill="currentColor" stroke="none" />
        </svg>
      );
    case "thunderstorm":
      return (
        <svg {...common}>
          <path d="M11 22.5h18a5 5 0 0 0 .7-9.95A7 7 0 0 0 16 11.5a5 5 0 0 0-5 11Z" />
          <path d="M21 23l-3.5 6h4l-2 5.5" />
        </svg>
      );
    case "cloudy":
    default:
      return (
        <svg {...common}>
          <path d="M10.5 28h19a6 6 0 0 0 .85-11.94A8.5 8.5 0 0 0 13.7 15a6 6 0 0 0-3.2 13Z" />
        </svg>
      );
  }
}

function WeatherWidgetView({ windowLabel }: { windowLabel: string }) {
  const weather = useWeather();
  const cardRef = useRef<HTMLElement | null>(null);
  const { locked, preventFocusSteal, handleCardMouseDown } = useWidgetWindow({
    windowLabel,
    widgetId: "weather",
    cardRef,
    visible: true,
  });

  const reading = weather.reading;
  const hiloText = reading ? formatHighLow(reading.high, reading.low) : null;
  const offlineText = weather.offline && reading ? formatOfflineTime(reading.updated_at) : null;
  const ariaLabel = formatWeatherAriaLabel(weather);

  return (
    <main className="widgets-stage" onMouseDown={preventFocusSteal}>
      <section
        className="widget-card widget-weather"
        ref={cardRef}
        data-draggable={!locked ? "true" : undefined}
        aria-label={ariaLabel}
        onMouseDown={handleCardMouseDown}
      >
        {weather.status === "no_city" ? (
          <div className="widget-weather-message">Set a city in config.toml</div>
        ) : reading ? (
          <>
            <div className="widget-weather-city" title={reading.city}>
              {reading.city}
            </div>
            <div className="widget-weather-main">
              <span className="widget-weather-temp">{formatTemperature(reading.temperature)}</span>
              <WeatherConditionIcon icon={reading.icon} />
            </div>
            <div className="widget-weather-condition" title={reading.condition}>
              {reading.condition}
            </div>
            {(hiloText || offlineText) && (
              <div className="widget-weather-footer">
                {hiloText && <span className="widget-weather-hilo">{hiloText}</span>}
                {offlineText && <span className="widget-weather-offline">{offlineText}</span>}
              </div>
            )}
          </>
        ) : weather.status === "unavailable" ? (
          <>
            {weather.configured_city && (
              <div className="widget-weather-city" title={weather.configured_city}>
                {weather.configured_city}
              </div>
            )}
            <div className="widget-weather-message">Weather unavailable</div>
          </>
        ) : (
          <>
            {weather.configured_city && (
              <div className="widget-weather-city" title={weather.configured_city}>
                {weather.configured_city}
              </div>
            )}
            <div className="widget-weather-main">
              <span className="widget-weather-temp">--°</span>
            </div>
          </>
        )}
      </section>
    </main>
  );
}

function WidgetsView({
  windowLabel,
  widgetKind,
}: {
  windowLabel: string;
  widgetKind: WidgetKind;
}) {
  switch (widgetKind) {
    case "now_playing":
      return <NowPlayingWidgetView windowLabel={windowLabel} />;
    case "system":
      return <SystemWidgetView windowLabel={windowLabel} />;
    case "batteries":
      return <BatteriesWidgetView windowLabel={windowLabel} />;
    case "pomodoro":
      return <PomodoroWidgetView windowLabel={windowLabel} />;
    case "notes":
      return <NotesWidgetView windowLabel={windowLabel} />;
    case "weather":
      return <WeatherWidgetView windowLabel={windowLabel} />;
    case "clock":
    default:
      return <ClockWidgetView windowLabel={windowLabel} />;
  }
}

export default function App() {
  const { view, monitorName, windowLabel, widgetKind } = getViewParams();
  if (view === "island") {
    return <IslandView />;
  }
  if (view === "widgets") {
    return <WidgetsView windowLabel={windowLabel} widgetKind={widgetKind} />;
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
    let receivedEvent = false;
    let unlisten: (() => void) | undefined;

    void listen<ActiveWindowPayload>("active-window", (event) => {
      if (!disposed) {
        receivedEvent = true;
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
        if (!disposed && !receivedEvent) {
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
