import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { useMarginConfig } from "./theme";

function formatClock(date: Date): string {
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
}

function isIslandView(): boolean {
  return new URLSearchParams(window.location.search).get("view") === "island";
}

function IslandView() {
  useMarginConfig("island");

  const pillRef = useRef<HTMLDivElement | null>(null);
  const rafRef = useRef<number | null>(null);
  const lastReportRef = useRef<number>(0);

  const [expanded, setExpanded] = useState(false);
  const [pillClicks, setPillClicks] = useState(0);
  const [playing, setPlaying] = useState(true);

  const reportPillRect = useCallback(() => {
    const el = pillRef.current;
    if (!el) return;
    const rect = el.getBoundingClientRect();
    void invoke("set_island_pill_rect", {
      x: rect.left,
      y: rect.top,
      width: rect.width,
      height: rect.height,
    }).catch((err) => {
      console.error("set_island_pill_rect failed:", err);
    });
  }, []);

  const stopRaf = useCallback(() => {
    if (rafRef.current !== null) {
      window.cancelAnimationFrame(rafRef.current);
      rafRef.current = null;
    }
  }, []);

  const startRaf = useCallback(() => {
    if (rafRef.current !== null) return;
    const tick = (now: number) => {
      if (now - lastReportRef.current >= 50) {
        lastReportRef.current = now;
        reportPillRect();
      }
      rafRef.current = window.requestAnimationFrame(tick);
    };
    lastReportRef.current = performance.now();
    reportPillRect();
    rafRef.current = window.requestAnimationFrame(tick);
  }, [reportPillRect]);

  useEffect(() => {
    reportPillRect();

    const el = pillRef.current;
    const onTransitionRun = (e: TransitionEvent) => {
      if (e.target !== el) return;
      if (e.propertyName === "width" || e.propertyName === "height") {
        startRaf();
      }
    };
    const onTransitionDone = (e: TransitionEvent) => {
      if (e.target !== el) return;
      if (e.propertyName === "width" || e.propertyName === "height") {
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
        onClick={() => setPillClicks((c) => c + 1)}
      >
        <div className="pill-compact">
          <div className="pill-art-mini" />
          <span className="pill-compact-title">Midnight City</span>
          <span className="pill-compact-meta">
            {pillClicks > 0 ? `#${pillClicks}` : "1:42"}
          </span>
        </div>

        <div className="pill-expanded">
          <div className="now-playing-top">
            <div className="album-art" aria-hidden="true">
              M83
            </div>
            <div className="track-info">
              <div className="track-title">Midnight City</div>
              <div className="track-artist">M83 — Hurry Up, We&apos;re Dreaming</div>
            </div>
            <span className="pill-click-count">Clicks: {pillClicks}</span>
          </div>

          <div className="progress-row">
            <span className="time-label">1:42</span>
            <div className="progress-track">
              <div className="progress-fill" />
            </div>
            <span className="time-label">4:03</span>
          </div>

          <div className="media-controls">
            <button type="button" className="media-btn">
              Prev
            </button>
            <button
              type="button"
              className="media-btn media-btn-primary"
              onClick={(e) => {
                e.stopPropagation();
                setPlaying((p) => !p);
              }}
            >
              {playing ? "Pause" : "Play"}
            </button>
            <button type="button" className="media-btn">
              Next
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

function TopBarView() {
  const { configError } = useMarginConfig("bar");
  const [count, setCount] = useState(0);
  const [clock, setClock] = useState(() => formatClock(new Date()));

  useEffect(() => {
    const id = window.setInterval(() => {
      setClock(formatClock(new Date()));
    }, 1000);
    return () => window.clearInterval(id);
  }, []);

  return (
    <div className="bar">
      <div className="bar-left">
        <span className="brand">Margin</span>
      </div>
      <div className="bar-controls">
        <button
          type="button"
          className="bar-btn"
          onClick={() => setCount((c) => c + 1)}
        >
          Click me ({count})
        </button>
      </div>
      <div className="bar-right">
        {configError !== null && (
          <span
            className="config-error-dot"
            title={configError}
            role="status"
            aria-label={`Config error: ${configError}`}
          />
        )}
        <span className="clock">{clock}</span>
      </div>
    </div>
  );
}
