export type PomodoroPhase = "focus" | "break" | "long_break";
export type PomodoroStatus = "idle" | "running" | "paused" | "finished";
export type PomodoroAction = "toggle" | "start" | "pause" | "reset" | "skip";

export interface PomodoroPayload {
  phase: PomodoroPhase;
  round: number;
  total_rounds: number;
  status: PomodoroStatus;
  remaining_ms: number;
  phase_duration_ms: number;
  show_in_island: boolean;
  island_visible: boolean;
}

export const DEFAULT_POMODORO_PAYLOAD: PomodoroPayload = {
  phase: "focus",
  round: 1,
  total_rounds: 4,
  status: "idle",
  remaining_ms: 25 * 60 * 1000,
  phase_duration_ms: 25 * 60 * 1000,
  show_in_island: true,
  island_visible: false,
};

export function formatPomodoroPhase(phase: PomodoroPhase): string {
  switch (phase) {
    case "break":
      return "Break";
    case "long_break":
      return "Long break";
    case "focus":
    default:
      return "Focus";
  }
}

export function formatPomodoroRound(round: number, totalRounds: number): string {
  const safeTotal = Number.isFinite(totalRounds) && totalRounds >= 1 ? Math.floor(totalRounds) : 4;
  const safeRound = Number.isFinite(round)
    ? Math.max(1, Math.min(safeTotal, Math.floor(round)))
    : 1;
  return `${safeRound} of ${safeTotal}`;
}

/**
 * Formats remaining milliseconds as `MM:SS` (rounding up fractional seconds so `1..1000ms`
 * displays as `00:01` and never shows negative values). Supports configured durations up to 180 min.
 */
export function formatPomodoroTime(remainingMs: number): string {
  const clamped = Number.isFinite(remainingMs) && remainingMs > 0 ? remainingMs : 0;
  const totalSeconds = Math.ceil(clamped / 1000);
  const minutes = Math.floor(totalSeconds / 60);
  const seconds = totalSeconds % 60;
  return `${String(minutes).padStart(2, "0")}:${String(seconds).padStart(2, "0")}`;
}

export function isPomodoroVisibleInIsland(payload: PomodoroPayload): boolean {
  return Boolean(
    payload.island_visible &&
      payload.show_in_island &&
      (payload.status === "running" || payload.status === "finished"),
  );
}
