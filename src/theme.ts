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
  tint: string; // "auto" | "#RRGGBB"
  border: string; // "auto" | "none" | "#RRGGBBAA"
}

export interface MarginConfig {
  general: {
    theme: ThemeKind;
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

// Variables go in a stylesheet, not inline on <html>, so that user.css (which comes later with
// equal specificity) can override any of them.
function themeCss({ general, theme }: MarginConfig, backdrop: ResolvedBackdrop): string {
  const baseSurface = general.theme === "cozy" ? theme.cozy.surface : theme.glass.surface;
  const effectiveSurface = backdrop.tint === "auto" ? baseSurface : backdrop.tint;

  const vars: Record<string, string> =
    general.theme === "cozy"
      ? {
          surface: effectiveSurface,
          ink: theme.cozy.ink,
          accent: theme.cozy.accent,
          "border-w": `${theme.cozy.border_width}px`,
          shadow: `${theme.cozy.shadow_offset}px`,
          font: `"${theme.cozy.font_family}", "Playpen Sans", "Baloo 2", "Segoe UI", system-ui, sans-serif`,
        }
      : {
          surface: effectiveSurface,
          ink: theme.glass.ink,
          accent: theme.glass.accent,
          "border-w": "1px",
          shadow: "0px",
          font: `"Segoe UI", system-ui, sans-serif`,
        };
  vars["surface-alpha"] = String(backdrop.opacity);
  // "auto" leaves --border-color unset, so each theme's own fallback applies.
  if (backdrop.border !== "auto") {
    vars["border-color"] = backdrop.border === "none" ? "transparent" : backdrop.border;
  }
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
  root.dataset.lowOpacity = backdrop.opacity < 0.5 ? "true" : "false";

  setStyle(THEME_CSS_ELEMENT_ID, themeCss(config, backdrop));
  setStyle(USER_CSS_ELEMENT_ID, payload.user_css);
}

export function useMarginConfig(windowLabel: "bar" | "island") {
  const [configError, setConfigError] = useState<string | null>(null);

  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | undefined;

    const handlePayload = (payload: ConfigPayload, ack: boolean) => {
      if (disposed) return;
      applyConfigPayload(payload);
      setConfigError(payload.error);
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

  return { configError };
}
