export type WeatherUnits = "celsius" | "fahrenheit";

export type WeatherStatus = "no_city" | "loading" | "ready" | "unavailable";

export type WeatherIcon =
  | "clear_day"
  | "clear_night"
  | "partly_cloudy_day"
  | "partly_cloudy_night"
  | "cloudy"
  | "fog"
  | "drizzle"
  | "rain"
  | "snow"
  | "thunderstorm";

export interface WeatherReading {
  city: string;
  temperature: number;
  high: number | null;
  low: number | null;
  units: WeatherUnits;
  weather_code: number;
  condition: string;
  icon: WeatherIcon;
  updated_at: string;
}

export interface WeatherPayload {
  status: WeatherStatus;
  configured_city: string | null;
  units: WeatherUnits;
  offline: boolean;
  reading: WeatherReading | null;
}

export const WEATHER_ICON_SIZE = 40;

export const INITIAL_WEATHER_PAYLOAD: WeatherPayload = {
  status: "no_city",
  configured_city: null,
  units: "celsius",
  offline: false,
  reading: null,
};

export function formatTemperature(value: number | null | undefined): string {
  if (typeof value !== "number" || !Number.isFinite(value)) {
    return "--°";
  }
  const rounded = Math.round(value);
  return `${Object.is(rounded, -0) ? 0 : rounded}°`;
}

export function formatHighLow(
  high: number | null | undefined,
  low: number | null | undefined,
): string | null {
  const hasHigh = typeof high === "number" && Number.isFinite(high);
  const hasLow = typeof low === "number" && Number.isFinite(low);
  if (hasHigh && hasLow) {
    return `H ${formatTemperature(high)} · L ${formatTemperature(low)}`;
  }
  if (hasHigh) {
    return `H ${formatTemperature(high)}`;
  }
  if (hasLow) {
    return `L ${formatTemperature(low)}`;
  }
  return null;
}

export function formatOfflineTime(updatedAt: string | null | undefined): string | null {
  if (typeof updatedAt !== "string") {
    return null;
  }
  const trimmed = updatedAt.trim();
  if (!trimmed) {
    return "Offline";
  }
  return `Offline · ${trimmed}`;
}

export function formatWeatherAriaLabel(payload: WeatherPayload): string {
  if (payload.status === "no_city") {
    return "Weather: Set a city in config.toml";
  }
  if (payload.status === "ready" && payload.reading) {
    const r = payload.reading;
    const unitSymbol = r.units === "fahrenheit" ? "°F" : "°C";
    const tempRounded = Math.round(r.temperature);
    const tempVal = Object.is(tempRounded, -0) ? 0 : tempRounded;
    const parts = [`${r.city}: ${tempVal}${unitSymbol}`, r.condition];
    const hilo = formatHighLow(r.high, r.low);
    if (hilo) {
      parts.push(hilo);
    }
    if (payload.offline) {
      const offlineText = formatOfflineTime(r.updated_at);
      if (offlineText) {
        parts.push(offlineText);
      }
    }
    return parts.join(", ");
  }
  if (payload.status === "unavailable") {
    return payload.configured_city
      ? `${payload.configured_city}: Weather unavailable`
      : "Weather unavailable";
  }
  return payload.configured_city ? `${payload.configured_city}: Loading weather` : "Loading weather";
}
