import { useEffect, useState } from "react";
import {
  formatClock,
  formatWidgetDate,
  msUntilNextMinute,
} from "./clockFormat";

export { formatClock, formatWidgetDate, msUntilNextMinute };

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
