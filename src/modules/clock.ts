import { useEffect, useState } from "react";
import {
  formatClock,
  formatIslandFullDate,
  formatIslandShortDate,
  formatWidgetDate,
  msUntilNextMinute,
} from "./clockFormat";

export {
  formatClock,
  formatIslandFullDate,
  formatIslandShortDate,
  formatWidgetDate,
  msUntilNextMinute,
};

export function useIslandDate(): string {
  const [shortDate, setShortDate] = useState<string>(() =>
    formatIslandShortDate(new Date()),
  );

  useEffect(() => {
    const refresh = () => {
      const next = formatIslandShortDate(new Date());
      setShortDate((prev) => (prev === next ? prev : next));
    };
    refresh();

    let timeoutId: number | undefined;
    const scheduleNextMinute = () => {
      timeoutId = window.setTimeout(() => {
        refresh();
        scheduleNextMinute();
      }, msUntilNextMinute(new Date()));
    };

    scheduleNextMinute();
    document.addEventListener("visibilitychange", refresh);
    return () => {
      if (timeoutId !== undefined) {
        window.clearTimeout(timeoutId);
      }
      document.removeEventListener("visibilitychange", refresh);
    };
  }, []);

  return shortDate;
}

export interface WidgetClockSnapshot {
  time: string;
  date: string;
}

function snapshotWidgetClock(now: Date): WidgetClockSnapshot {
  return {
    time: formatClock(now, "%H:%M"),
    date: formatWidgetDate(now),
  };
}

export function useWidgetClock(): WidgetClockSnapshot {
  const [snapshot, setSnapshot] = useState<WidgetClockSnapshot>(() =>
    snapshotWidgetClock(new Date()),
  );

  useEffect(() => {
    setSnapshot(snapshotWidgetClock(new Date()));

    let timeoutId: number | undefined;
    const scheduleNextMinute = () => {
      timeoutId = window.setTimeout(() => {
        setSnapshot(snapshotWidgetClock(new Date()));
        scheduleNextMinute();
      }, msUntilNextMinute(new Date()));
    };

    scheduleNextMinute();
    return () => {
      if (timeoutId !== undefined) {
        window.clearTimeout(timeoutId);
      }
    };
  }, []);

  return snapshot;
}
