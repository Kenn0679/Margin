import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

export type ThemeKind = "cozy" | "glass";
export type BackdropPreset = "paper" | "frosted" | "mist" | "smoke" | "clear";
export type BackdropEffect = "none" | "blur" | "acrylic";

export interface ResolvedBackdrop {
  preset: BackdropPreset;
  effect: BackdropEffect;
  opacity: number;
  pill_opacity: number;
  tint: string; // "auto" | "#RRGGBB"
  pill_tint: string; // "auto" | "#RRGGBB"
  bar_ink: string; // "auto" | "#RRGGBB"
  bar_ink_muted: string; // "auto" | "#RRGGBBAA"
  bar_halo: string; // "none" | CSS text-shadow
  pill_ink: string; // "auto" | "#RRGGBB"
  pill_ink_muted: string; // "auto" | "#RRGGBBAA"
  border: string; // "auto" | "none" | "#RRGGBBAA"
  border_top: string; // "none" | "#RRGGBBAA"
  shadow_color: string; // "auto" | "none" | "#RRGGBBAA"
}

export interface MarginConfig {
  general: {
    theme: ThemeKind;
    autostart: boolean;
  };
  theme: {
    cozy: {
      surface: string;
      ink: string;
      accent: string;
      border_width: number;
      shadow_offset: number;
      font_family: string;
    };
    glass: {
      surface: string;
      ink: string;
      accent: string;
    };
  };
  bar: {
    height: number;
    modules_left: string[];
    modules_center: string[];
    modules_right: string[];
  };
  modules: {
    clock: {
      format: string;
    };
  };
}

export interface ConfigPayload {
  revision: number;
  config: MarginConfig;
  backdrop: ResolvedBackdrop;
  user_css: string;
  error: string | null;
}

const THEME_CSS_ELEMENT_ID = "margin-theme-css";
const USER_CSS_ELEMENT_ID = "margin-user-css";

// Appending an existing node moves it, so call order is the order in <head>.
function setStyle(id: string, css: string) {
  const el = document.getElementById(id) ?? document.createElement("style");
  el.id = id;
  el.textContent = css;
  document.head.appendChild(el);
}

function withAlphaHex(hex: string, alphaHex: string): string {
  if (hex.startsWith("#") && hex.length === 7) {
    return `${hex}${alphaHex}`;
  }
  return hex;
}

function isLightHex(hex: string): boolean {
  if (!hex.startsWith("#") || hex.length < 7) return false;
  const r = parseInt(hex.slice(1, 3), 16) / 255;
  const g = parseInt(hex.slice(3, 5), 16) / 255;
  const b = parseInt(hex.slice(5, 7), 16) / 255;
  if (Number.isNaN(r) || Number.isNaN(g) || Number.isNaN(b)) return false;
  const lin = (c: number) => (c <= 0.04045 ? c / 12.92 : Math.pow((c + 0.055) / 1.055, 2.4));
  return 0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b) >= 0.5;
}

// Variables go in a stylesheet, not inline on <html>, so that user.css (which comes later with
// equal specificity) can override any of them.
function themeCss({ general, theme, bar }: MarginConfig, backdrop: ResolvedBackdrop): string {
  const isCozy = general.theme === "cozy";
  const themeSurface = isCozy ? theme.cozy.surface : theme.glass.surface;
  const themeInk = isCozy ? theme.cozy.ink : theme.glass.ink;

  const surface = backdrop.tint === "auto" ? themeSurface : backdrop.tint;
  const pillSurface = backdrop.pill_tint === "auto" ? surface : backdrop.pill_tint;
  const inkMutedDefault = withAlphaHex(themeInk, "B3");
  const barInk = backdrop.bar_ink === "auto" ? themeInk : backdrop.bar_ink;
  const barInkMuted =
    backdrop.bar_ink_muted === "auto" ? withAlphaHex(barInk, "B3") : backdrop.bar_ink_muted;
  const pillInk = backdrop.pill_ink === "auto" ? themeInk : backdrop.pill_ink;
  const pillInkMuted =
    backdrop.pill_ink_muted === "auto" ? withAlphaHex(pillInk, "B3") : backdrop.pill_ink_muted;
  const pillAlpha = isCozy ? Math.max(backdrop.pill_opacity, 0.85) : backdrop.pill_opacity;
  const borderColor =
    backdrop.border === "auto"
      ? isCozy
        ? pillInk
        : "rgba(255, 255, 255, 0.16)"
      : backdrop.border === "none"
        ? "transparent"
        : backdrop.border;
  const borderTopColor =
    backdrop.border_top === "none" ? "transparent" : backdrop.border_top;
  const shadowColor =
    backdrop.shadow_color === "auto"
      ? isCozy
        ? pillInk
        : "rgba(0, 0, 0, 0.48)"
      : backdrop.shadow_color === "none"
        ? "transparent"
        : backdrop.shadow_color;

  const barChipBase = isLightHex(barInk) ? "#000000" : "#FFFFFF";
  const barChip = `color-mix(in srgb, ${barChipBase} 35%, transparent)`;

  const vars: Record<string, string> = {
    "bar-h": `${bar.height}px`,
    surface,
    "surface-alpha": String(backdrop.opacity),
    "pill-surface": pillSurface,
    "pill-alpha": String(pillAlpha),
    ink: themeInk,
    "ink-muted": inkMutedDefault,
    "bar-ink": barInk,
    "bar-ink-muted": barInkMuted,
    "bar-halo": backdrop.bar_halo,
    "bar-chip": barChip,
    "pill-ink": pillInk,
    "pill-ink-muted": pillInkMuted,
    accent: isCozy ? theme.cozy.accent : theme.glass.accent,
    "border-w": isCozy ? `${theme.cozy.border_width}px` : "1px",
    "border-color": borderColor,
    "border-top-color": borderTopColor,
    shadow: isCozy ? `${theme.cozy.shadow_offset}px` : "0px",
    "shadow-color": shadowColor,
    font: isCozy
      ? `"${theme.cozy.font_family}", "Playpen Sans", "Baloo 2", "Segoe UI", system-ui, sans-serif`
      : `"Segoe UI Variable Text", "Segoe UI", system-ui, sans-serif`,
  };

  const body = Object.entries(vars)
    .map(([name, value]) => `--${name}: ${value};`)
    .join(" ");
  return `:root { ${body} }`;
}

export function applyConfigPayload(payload: ConfigPayload) {
  const root = document.documentElement;
  const { config, backdrop } = payload;

  root.dataset.theme = config.general.theme;
  root.dataset.backdrop = backdrop.effect;
  root.dataset.backdropPreset = backdrop.preset;
  root.dataset.pillTone = backdrop.pill_ink.toUpperCase() === "#FFFFFF" ? "dark" : "light";

  setStyle(THEME_CSS_ELEMENT_ID, themeCss(config, backdrop));
  setStyle(USER_CSS_ELEMENT_ID, payload.user_css);
}

export function useMarginConfig(windowLabel: "bar" | "island") {
  const [config, setConfig] = useState<MarginConfig | null>(null);
  const [configError, setConfigError] = useState<string | null>(null);
  const [revision, setRevision] = useState<number>(0);

  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | undefined;

    const handlePayload = (payload: ConfigPayload, ack: boolean) => {
      if (disposed) return;
      applyConfigPayload(payload);
      setConfig(payload.config);
      setConfigError(payload.error);
      setRevision(payload.revision);
      if (ack) {
        void invoke("ack_config_applied", {
          window: windowLabel,
          revision: payload.revision,
        }).catch((err) => {
          console.error("ack_config_applied failed:", err);
        });
      }
    };

    void listen<ConfigPayload>("config-updated", (event) => {
      handlePayload(event.payload, true);
    }).then((fn) => {
      if (disposed) {
        fn();
      } else {
        unlisten = fn;
      }
    });

    void invoke<ConfigPayload>("get_config_state")
      .then((payload) => {
        handlePayload(payload, false);
      })
      .catch((err) => {
        console.error("get_config_state failed:", err);
      });

    return () => {
      disposed = true;
      if (unlisten) unlisten();
    };
  }, [windowLabel]);

  return { config, configError, revision };
}
