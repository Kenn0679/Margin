import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

export type ThemeKind = "cozy" | "glass";
export type GlassBackdrop = "acrylic" | "mica" | "none";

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
      backdrop: GlassBackdrop;
      tint: string;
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
  user_css: string;
  error: string | null;
}

const USER_CSS_ELEMENT_ID = "margin-user-css";

function injectUserCss(css: string) {
  let el = document.getElementById(USER_CSS_ELEMENT_ID) as HTMLStyleElement | null;
  if (!el) {
    el = document.createElement("style");
    el.id = USER_CSS_ELEMENT_ID;
    document.head.appendChild(el);
  } else if (document.head.lastElementChild !== el) {
    // Keep user.css last in <head> so it can override theme rules.
    document.head.appendChild(el);
  }
  el.textContent = css;
}

export function applyConfigPayload(payload: ConfigPayload) {
  const root = document.documentElement;
  const { config } = payload;
  const activeTheme = config.general.theme;

  root.dataset.theme = activeTheme;

  if (activeTheme === "cozy") {
    const cozy = config.theme.cozy;
    root.style.setProperty("--surface", cozy.surface);
    root.style.setProperty("--ink", cozy.ink);
    root.style.setProperty("--accent", cozy.accent);
    root.style.setProperty("--border-w", `${cozy.border_width}px`);
    root.style.setProperty("--shadow", `${cozy.shadow_offset}px`);
    root.style.setProperty(
      "--font",
      `"${cozy.font_family}", "Playpen Sans", "Baloo 2", "Segoe UI", system-ui, sans-serif`
    );
  } else {
    const glass = config.theme.glass;
    root.style.setProperty("--surface", glass.tint);
    root.style.setProperty("--ink", glass.ink);
    root.style.setProperty("--accent", glass.accent);
    root.style.setProperty("--border-w", "1px");
    root.style.setProperty("--shadow", "0px");
    root.style.setProperty("--font", `"Segoe UI", system-ui, sans-serif`);
  }

  injectUserCss(payload.user_css);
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
