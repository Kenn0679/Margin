import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { useMarginConfig } from "./theme";
import { useClock } from "./modules/clock";

function isIslandView(): boolean {
  return new URLSearchParams(window.location.search).get("view") === "island";
}

function PrevIcon() {
  return (
    <svg width="14" height="14" viewBox="0 0 16 16" fill="currentColor" aria-hidden="true">
      <rect x="2.5" y="3" width="1.8" height="10" rx="0.9" />
      <path d="M13.2 3.4a.8.8 0 0 0-1.22-.68L5.4 7.32a.8.8 0 0 0 0 1.36l6.58 4.6a.8.8 0 0 0 1.22-.68V3.4z" />
    </svg>
  );
}

function NextIcon() {
  return (
    <svg width="14" height="14" viewBox="0 0 16 16" fill="currentColor" aria-hidden="true">
      <rect x="11.7" y="3" width="1.8" height="10" rx="0.9" />
      <path d="M2.8 3.4a.8.8 0 0 1 1.22-.68l6.58 4.6a.8.8 0 0 1 0 1.36l-6.58 4.6A.8.8 0 0 1 2.8 12.6V3.4z" />
    </svg>
  );
}

function PlayIcon() {
  return (
    <svg width="14" height="14" viewBox="0 0 16 16" fill="currentColor" aria-hidden="true">
      <path d="M4.2 2.9a.9.9 0 0 1 1.38-.76l8.1 5.1a.9.9 0 0 1 0 1.52l-8.1 5.1A.9.9 0 0 1 4.2 13.1V2.9z" />
    </svg>
  );
}

function PauseIcon() {
  return (
    <svg width="14" height="14" viewBox="0 0 16 16" fill="currentColor" aria-hidden="true">
      <rect x="3.5" y="2.8" width="3.2" height="10.4" rx="1.1" />
      <rect x="9.3" y="2.8" width="3.2" height="10.4" rx="1.1" />
    </svg>
  );
}

function MusicNoteIcon() {
  return (
    <svg width="20" height="20" viewBox="0 0 16 16" fill="currentColor" aria-hidden="true">
      <path d="M12.5 2.2a.75.75 0 0 0-.89-.73l-5.5 1.1A.75.75 0 0 0 5.5 3.3v6.54a2.25 2.25 0 1 0 1.25 2.01V6.1l4.5-.9v3.64a2.25 2.25 0 1 0 1.25 2.01V2.2z" />
    </svg>
  );
}

function IslandView() {
  const { revision } = useMarginConfig("island");

  const pillRef = useRef<HTMLDivElement | null>(null);
  const rafRef = useRef<number | null>(null);

  const [expanded, setExpanded] = useState(false);
  const [playing, setPlaying] = useState(false);
  const shortClock = useClock("%H:%M");

  const reportPillRect = useCallback(() => {
    const el = pillRef.current;
    if (!el) return;
    const rect = el.getBoundingClientRect();
    const radius = parseFloat(window.getComputedStyle(el).borderTopLeftRadius) || 17;
    void invoke("set_island_pill_rect", {
      x: rect.left,
      y: rect.top,
      width: rect.width,
      height: rect.height,
      radius,
    }).catch((err) => {
      console.error("set_island_pill_rect failed:", err);
    });
  }, []);

  useEffect(() => {
    const frame = window.requestAnimationFrame(() => reportPillRect());
    return () => window.cancelAnimationFrame(frame);
  }, [revision, reportPillRect]);

  const stopRaf = useCallback(() => {
    if (rafRef.current !== null) {
      window.cancelAnimationFrame(rafRef.current);
      rafRef.current = null;
    }
  }, []);

  const startRaf = useCallback(() => {
    if (rafRef.current !== null) return;
    const tick = () => {
      reportPillRect();
      rafRef.current = window.requestAnimationFrame(tick);
    };
    reportPillRect();
    rafRef.current = window.requestAnimationFrame(tick);
  }, [reportPillRect]);

  useEffect(() => {
    reportPillRect();

    const el = pillRef.current;
    const onTransitionRun = (e: TransitionEvent) => {
      if (e.target !== el) return;
      if (
        e.propertyName === "width" ||
        e.propertyName === "height" ||
        e.propertyName === "border-radius"
      ) {
        startRaf();
      }
    };
    const onTransitionDone = (e: TransitionEvent) => {
      if (e.target !== el) return;
      if (
        e.propertyName === "width" ||
        e.propertyName === "height" ||
        e.propertyName === "border-radius"
      ) {
        stopRaf();
        reportPillRect();
      }
    };

    if (el) {
      el.addEventListener("transitionrun", onTransitionRun);
      el.addEventListener("transitionend", onTransitionDone);
      el.addEventListener("transitioncancel", onTransitionDone);
    }

    let unlisten: (() => void) | undefined;
    let disposed = false;

    void listen<boolean>("island-hover", (event) => {
      if (!disposed) {
        setExpanded(Boolean(event.payload));
      }
    }).then((fn) => {
      if (disposed) {
        fn();
      } else {
        unlisten = fn;
      }
    });

    return () => {
      disposed = true;
      stopRaf();
      if (el) {
        el.removeEventListener("transitionrun", onTransitionRun);
        el.removeEventListener("transitionend", onTransitionDone);
        el.removeEventListener("transitioncancel", onTransitionDone);
      }
      if (unlisten) unlisten();
    };
  }, [reportPillRect, startRaf, stopRaf]);

  return (
    <div className="island-stage">
      <div
        ref={pillRef}
        className={expanded ? "island-pill expanded" : "island-pill"}
      >
        <div className="pill-compact">
          <div className="pill-art-mini" aria-hidden="true" />
          <div className="pill-compact-center">
            <span className="pill-compact-time">{shortClock}</span>
            {playing && <span className="pill-playing-dot" aria-hidden="true" />}
          </div>
          <span className={playing ? "pill-eq playing" : "pill-eq"} aria-hidden="true">
            <i />
            <i />
            <i />
          </span>
        </div>

        <div className="pill-expanded">
          <div className="now-playing-top">
            <div className="album-art" aria-hidden="true">
              <span className="album-art-label">M83</span>
              <span className="album-art-glyph">
                <MusicNoteIcon />
              </span>
            </div>
            <div className="track-info">
              <div className="track-title">Midnight City</div>
              <div className="track-artist">M83 — Hurry Up, We&apos;re Dreaming</div>
            </div>
          </div>

          <div className="progress-row">
            <span className="time-label">1:42</span>
            <div className="progress-track">
              <div className="progress-fill" />
            </div>
            <span className="time-label">4:03</span>
          </div>

          <div className="media-controls">
            <button type="button" className="media-btn" aria-label="Previous track">
              <PrevIcon />
            </button>
            <button
              type="button"
              className="media-btn media-btn-primary"
              aria-label={playing ? "Pause" : "Play"}
              onClick={() => setPlaying((p) => !p)}
            >
              {playing ? <PauseIcon /> : <PlayIcon />}
            </button>
            <button type="button" className="media-btn" aria-label="Next track">
              <NextIcon />
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}

export default function App() {
  if (isIslandView()) {
    return <IslandView />;
  }

  return <TopBarView />;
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
  return <span className="module-active-window">{text}</span>;
}

function ClockModule({ format }: { format: string }) {
  const clock = useClock(format);
  return <span className="clock">{clock}</span>;
}

function TopBarView() {
  const { config, configError } = useMarginConfig("bar");
  const activeWindow = useActiveWindow();

  const modulesLeft = config?.bar.modules_left ?? DEFAULT_MODULES_LEFT;
  const modulesCenter = config?.bar.modules_center ?? DEFAULT_MODULES_CENTER;
  const modulesRight = config?.bar.modules_right ?? DEFAULT_MODULES_RIGHT;
  const clockFormat = config?.modules.clock.format ?? "%H:%M";

  const renderModule = (name: string) => {
    switch (name) {
      case "active_window":
        return <ActiveWindowModule key={name} active={activeWindow} />;
      case "clock":
        return <ClockModule key={name} format={clockFormat} />;
      default:
        return null;
    }
  };

  return (
    <div className="bar">
      <div className="bar-left">{modulesLeft.map(renderModule)}</div>
      <div className="bar-center">{modulesCenter.map(renderModule)}</div>
      <div className="bar-right">
        {configError !== null && (
          <span
            className="config-error-dot"
            title={configError}
            role="status"
            aria-label={`Config error: ${configError}`}
          />
        )}
        {modulesRight.map(renderModule)}
      </div>
    </div>
  );
}
