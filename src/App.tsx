import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { BarEdge, ClockDigits, useMarginConfig } from "./theme";
import { splitStackedClock, useClock, useIslandDateTime } from "./modules/clock";
import { DotMatrixText, isDotMatrixCompatible } from "./modules/dotDigits";

function getViewParams(): { isIsland: boolean; monitorName: string | null; windowLabel: string } {
  const params = new URLSearchParams(window.location.search);
  const isIsland = params.get("view") === "island";
  const monitorName = params.get("monitor");
  const windowLabel = params.get("label") || (isIsland ? "island" : "bar");
  return { isIsland, monitorName, windowLabel };
}

function IslandView() {
  const { effectiveEdge, revision } = useMarginConfig("island", null);
  const pillRef = useRef<HTMLDivElement | null>(null);
  const rafRef = useRef<number | null>(null);

  const [expanded, setExpanded] = useState(false);
  const { shortDate, fullDate, time } = useIslandDateTime();
  const barEdge: BarEdge = effectiveEdge;

  const reportPillRect = useCallback(() => {
    const el = pillRef.current;
    if (!el) return;
    const rect = el.getBoundingClientRect();
    const rawRadius = parseFloat(window.getComputedStyle(el).borderTopLeftRadius) || 15;
    const radius = Math.min(rawRadius, rect.height / 2, rect.width / 2);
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
    const frame = window.requestAnimationFrame(() => reportPillRect());
    return () => window.cancelAnimationFrame(frame);
  }, [revision, expanded, barEdge, shortDate, fullDate, time, reportPillRect]);

  useEffect(() => {
    reportPillRect();

    let fontsDisposed = false;
    if (document.fonts) {
      void document.fonts.ready.then(() => {
        if (!fontsDisposed) {
          reportPillRect();
        }
      });
    }

    const el = pillRef.current;
    let resizeObserver: ResizeObserver | undefined;
    if (el && typeof ResizeObserver !== "undefined") {
      resizeObserver = new ResizeObserver(() => reportPillRect());
      resizeObserver.observe(el);
    }

    const onTransitionRun = (e: TransitionEvent) => {
      if (e.target !== el) return;
      if (
        e.propertyName === "width" ||
        e.propertyName === "height" ||
        e.propertyName === "border-radius" ||
        e.propertyName === "padding"
      ) {
        startRaf();
      }
    };
    const onTransitionDone = (e: TransitionEvent) => {
      if (e.target !== el) return;
      if (
        e.propertyName === "width" ||
        e.propertyName === "height" ||
        e.propertyName === "border-radius" ||
        e.propertyName === "padding"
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
    window.addEventListener("resize", reportPillRect);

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
      fontsDisposed = true;
      stopRaf();
      resizeObserver?.disconnect();
      if (el) {
        el.removeEventListener("transitionrun", onTransitionRun);
        el.removeEventListener("transitionend", onTransitionDone);
        el.removeEventListener("transitioncancel", onTransitionDone);
      }
      window.removeEventListener("resize", reportPillRect);
      if (unlisten) unlisten();
    };
  }, [reportPillRect, startRaf, stopRaf]);

  return (
    <main className="island-stage" data-edge={barEdge}>
      <div
        ref={pillRef}
        className="island-pill surf"
        data-expanded={expanded ? "true" : "false"}
        role="group"
        aria-label={expanded ? `${fullDate}, ${time}` : shortDate}
      >
        <span className="live" aria-hidden="true" />
        <span className="island-date">{shortDate}</span>
        {expanded && (
          <span className="island-more">
            <span className="island-full-date">{fullDate}</span>
            <span className="island-time">{time}</span>
          </span>
        )}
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
