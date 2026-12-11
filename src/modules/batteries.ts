export type BatteryDeviceKind =
  | "pc"
  | "headphones"
  | "speaker"
  | "mouse"
  | "keyboard"
  | "gamepad"
  | "phone"
  | "bluetooth";

export interface BatteryEntry {
  id: string;
  name: string;
  kind: BatteryDeviceKind;
  percent: number | null;
  charging: boolean;
}

export interface BatteriesPayload {
  devices: BatteryEntry[];
}

export const INITIAL_BATTERIES_PAYLOAD: BatteriesPayload = {
  devices: [
    {
      id: "this-pc",
      name: "This PC",
      kind: "pc",
      percent: null,
      charging: false,
    },
  ],
};

export const BATTERY_RING_SIZE = 56;
export const BATTERY_RING_STROKE = 5;
export const BATTERY_RING_RADIUS = (BATTERY_RING_SIZE - BATTERY_RING_STROKE) / 2;
export const BATTERY_RING_CIRCUMFERENCE = 2 * Math.PI * BATTERY_RING_RADIUS;
export const BATTERY_WARN_THRESHOLD = 20;

export type BatteryRingTone = "none" | "accent" | "warn";

export function clampBatteryPercent(percent: number | null): number | null {
  if (typeof percent !== "number" || !Number.isFinite(percent)) {
    return null;
  }
  return Math.max(0, Math.min(100, Math.round(percent)));
}

/**
 * Per DESIGN_FROZEN.md:
 * - Track only when there is no battery (`percent === null`).
 * - Arc accent when normal or charging.
 * - Warn at 20% or less (when not charging).
 */
export function getBatteryRingTone(
  percent: number | null,
  charging: boolean,
): BatteryRingTone {
  const clean = clampBatteryPercent(percent);
  if (clean === null) {
    return "none";
  }
  if (charging) {
    return "accent";
  }
  return clean <= BATTERY_WARN_THRESHOLD ? "warn" : "accent";
}

export function computeRingDashOffset(percent: number | null): number {
  const clean = clampBatteryPercent(percent);
  if (clean === null) {
    return BATTERY_RING_CIRCUMFERENCE;
  }
  return BATTERY_RING_CIRCUMFERENCE * (1 - clean / 100);
}

export function formatBatteryCaption(percent: number | null): {
  text: string;
  isPluggedIn: boolean;
} {
  const clean = clampBatteryPercent(percent);
  if (clean === null) {
    return { text: "Plugged in", isPluggedIn: true };
  }
  return { text: `${clean}%`, isPluggedIn: false };
}
