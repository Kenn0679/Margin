export interface SystemStatsPayload {
  cpu_percent: number | null;
  ram_used_bytes: number;
  ram_total_bytes: number;
  ram_percent: number;
}

export const INITIAL_SYSTEM_STATS_PAYLOAD: SystemStatsPayload = {
  cpu_percent: null,
  ram_used_bytes: 0,
  ram_total_bytes: 0,
  ram_percent: 0,
};

const BYTES_PER_GIB = 1024 * 1024 * 1024;

export function clampPercent(value: number | null | undefined): number {
  if (typeof value !== "number" || !Number.isFinite(value)) {
    return 0;
  }
  return Math.max(0, Math.min(100, Math.round(value)));
}

export function formatCpuPercent(cpuPercent: number | null): string {
  if (typeof cpuPercent !== "number" || !Number.isFinite(cpuPercent)) {
    return "--%";
  }
  return `${clampPercent(cpuPercent)}%`;
}

export function bytesToGiB(bytes: number): number {
  if (!Number.isFinite(bytes) || bytes <= 0) {
    return 0;
  }
  return bytes / BYTES_PER_GIB;
}

export function formatGigabytes(gib: number, stripWholeZero: boolean): string {
  const safe = Number.isFinite(gib) && gib > 0 ? gib : 0;
  const fixed = safe.toFixed(1);
  if (stripWholeZero && fixed.endsWith(".0")) {
    return fixed.slice(0, -2);
  }
  return fixed;
}

export function formatRamSummary(
  usedBytes: number,
  totalBytes: number,
  ramPercent: number,
): string {
  if (!Number.isFinite(totalBytes) || totalBytes <= 0) {
    return "-- / -- GB";
  }
  const usedGiB = bytesToGiB(Math.min(Math.max(0, usedBytes), totalBytes));
  const totalGiB = bytesToGiB(totalBytes);
  return `${formatGigabytes(usedGiB, false)} / ${formatGigabytes(totalGiB, true)} GB · ${clampPercent(ramPercent)}%`;
}
