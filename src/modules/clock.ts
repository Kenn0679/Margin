import { useEffect, useState } from "react";

const SHORT_DAYS = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"] as const;
const FULL_DAYS = [
  "Sunday",
  "Monday",
  "Tuesday",
  "Wednesday",
  "Thursday",
  "Friday",
  "Saturday",
] as const;

const SHORT_MONTHS = [
  "Jan",
  "Feb",
  "Mar",
  "Apr",
  "May",
  "Jun",
  "Jul",
  "Aug",
  "Sep",
  "Oct",
  "Nov",
  "Dec",
] as const;

const FULL_MONTHS = [
  "January",
  "February",
  "March",
  "April",
  "May",
  "June",
  "July",
  "August",
  "September",
  "October",
  "November",
  "December",
] as const;

function pad2(n: number): string {
  return String(n).padStart(2, "0");
}

export function formatClock(date: Date, format: string): string {
  let out = "";
  for (let i = 0; i < format.length; i++) {
    const ch = format[i];
    if (ch !== "%" || i + 1 >= format.length) {
      out += ch;
      continue;
    }
    const next = format[++i];
    switch (next) {
      case "H":
        out += pad2(date.getHours());
        break;
      case "M":
        out += pad2(date.getMinutes());
        break;
      case "S":
        out += pad2(date.getSeconds());
        break;
      case "d":
        out += pad2(date.getDate());
        break;
      case "m":
        out += pad2(date.getMonth() + 1);
        break;
      case "Y":
        out += String(date.getFullYear());
        break;
      case "a":
        out += SHORT_DAYS[date.getDay()];
        break;
      case "b":
        out += SHORT_MONTHS[date.getMonth()];
        break;
      case "%":
        out += "%";
        break;
      default:
        out += `%${next}`;
        break;
    }
  }
  return out;
}

export function formatIncludesSeconds(format: string): boolean {
  for (let i = 0; i < format.length; i++) {
    if (format[i] === "%" && i + 1 < format.length) {
      const next = format[++i];
      if (next === "S") {
        return true;
      }
    }
  }
  return false;
}

export function formatIslandShortDate(date: Date): string {
  return `${SHORT_DAYS[date.getDay()]} ${date.getDate()} ${SHORT_MONTHS[date.getMonth()]}`;
}

export function formatIslandFullDate(date: Date): string {
  return `${FULL_DAYS[date.getDay()]}, ${date.getDate()} ${FULL_MONTHS[date.getMonth()]} ${date.getFullYear()}`;
}

export function splitStackedClock(formatted: string): string[] {
  const parts = formatted.split(/[:\s]+/).filter((part) => part.length > 0);
  return parts.length > 0 ? parts : [formatted];
}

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
      const now = new Date();
      const msUntilNextMinute =
        (60 - now.getSeconds()) * 1000 - now.getMilliseconds() + 50;
      timeoutId = window.setTimeout(() => {
        setText(formatClock(new Date(), format));
        scheduleNextMinute();
      }, Math.max(50, msUntilNextMinute));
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

export function useIslandDateTime(): IslandDateTime {
  const [snapshot, setSnapshot] = useState<IslandDateTime>(() =>
    snapshotIslandDateTime(new Date())
  );

  useEffect(() => {
    setSnapshot(snapshotIslandDateTime(new Date()));

    let timeoutId: number | undefined;
    const scheduleNextMinute = () => {
      const now = new Date();
      const msUntilNextMinute =
        (60 - now.getSeconds()) * 1000 - now.getMilliseconds() + 50;
      timeoutId = window.setTimeout(() => {
        setSnapshot(snapshotIslandDateTime(new Date()));
        scheduleNextMinute();
      }, Math.max(50, msUntilNextMinute));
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
