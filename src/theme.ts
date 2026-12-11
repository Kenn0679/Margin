import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

export type Material = "glass" | "solid";
export type ColorMode = "dark" | "light";
export type BarEdge = "top" | "bottom" | "left" | "right";
export type ClockDigits = "inter" | "dot";

export interface MarginConfig {
  general: {
    autostart: boolean;
  };
  appearance: {
    material: Material;
    mode: ColorMode;
  };
  bar: {
    edge: BarEdge;
    height: number;
    modules_left: string[];
    modules_center: string[];
    modules_right: string[];
  };
  modules: {
    clock: {
      format: string;
      digits: ClockDigits;
    };
  };
}

export interface ConfigPayload {
  revision: number;
  config: MarginConfig;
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

// Runtime variables live in @layer theme so unlayered user.css always wins cleanly.
function runtimeThemeCss(config: MarginConfig): string {
  return `@layer theme { :root { --bar-h: ${config.bar.height}px; } }`;
}

export function applyConfigPayload(payload: ConfigPayload) {
  const root = document.documentElement;
  const { config } = payload;

  root.dataset.material = config.appearance.material;
  root.dataset.mode = config.appearance.mode;
  root.dataset.edge = config.bar.edge;
  root.dataset.digits = config.modules.clock.digits;

  setStyle(THEME_CSS_ELEMENT_ID, runtimeThemeCss(config));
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
