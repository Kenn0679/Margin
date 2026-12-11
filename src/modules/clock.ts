import { useEffect, useState } from "react";
import {
  formatClock,
  formatIncludesSeconds,
  formatIslandFullDate,
  formatIslandShortDate,
  formatWidgetDate,
  msUntilNextMinute,
  splitStackedClock,
} from "./clockFormat";

export {
  formatClock,
  formatIncludesSeconds,
  formatIslandFullDate,
  formatIslandShortDate,
  formatWidgetDate,
  msUntilNextMinute,
  splitStackedClock,
};

export function useClock(format: string): string {
  const [text, setText] = useState(() => formatClock(new Date(), format));

  useEffect(() => {
    setText(formatClock(new Date(), format));

    if (formatIncludesSeconds(format)) {
      const id = window.setInterval(() => {
        setText(formatClock(new Date(), format));
      }, 1000);
      return () => window.clearInterval(id);
    }

    let timeoutId: number | undefined;
    const scheduleNextMinute = () => {
      timeoutId = window.setTimeout(() => {
        setText(formatClock(new Date(), format));
        scheduleNextMinute();
      }, msUntilNextMinute(new Date()));
    };

    scheduleNextMinute();
    return () => {
      if (timeoutId !== undefined) {
        window.clearTimeout(timeoutId);
      }
    };
  }, [format]);

  return text;
}

export interface IslandDateTime {
  shortDate: string;
  fullDate: string;
  time: string;
}

function snapshotIslandDateTime(now: Date): IslandDateTime {
  return {
    shortDate: formatIslandShortDate(now),
    fullDate: formatIslandFullDate(now),
    time: formatClock(now, "%H:%M"),
  };
}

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

export function useIslandDateTime(): IslandDateTime {
  const [snapshot, setSnapshot] = useState<IslandDateTime>(() =>
    snapshotIslandDateTime(new Date()),
  );

  useEffect(() => {
    setSnapshot(snapshotIslandDateTime(new Date()));

    let timeoutId: number | undefined;
    const scheduleNextMinute = () => {
      timeoutId = window.setTimeout(() => {
        setSnapshot(snapshotIslandDateTime(new Date()));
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
