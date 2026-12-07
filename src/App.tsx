import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";

function formatClock(date: Date): string {
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
}

function isTestPopup(): boolean {
  return new URLSearchParams(window.location.search).get("view") === "testpop";
}

function TestPopupView() {
  return (
    <div className="testpop">
      <div className="testpop-title">Margin M0 — Test Window</div>
      <p className="testpop-body">
        Second WebView2 window (360x240 logical px) sharing the default WebView2
        environment. Click inside this window while typing in Notepad to verify
        it does not steal keyboard focus.
      </p>
    </div>
  );
}

export default function App() {
  if (isTestPopup()) {
    return <TestPopupView />;
  }

  return <TopBarView />;
}

function TopBarView() {
  const [count, setCount] = useState(0);
  const [clock, setClock] = useState(() => formatClock(new Date()));

  useEffect(() => {
    const id = window.setInterval(() => {
      setClock(formatClock(new Date()));
    }, 1000);
    return () => window.clearInterval(id);
  }, []);

  const handleToggleTestWindow = () => {
    void invoke("toggle_test_window").catch((err) => {
      console.error("toggle_test_window failed:", err);
    });
  };

  return (
    <div className="bar">
      <div className="bar-left">
        <span className="brand">Margin M0</span>
      </div>
      <div className="bar-controls">
        <button
          type="button"
          className="bar-btn"
          onClick={() => setCount((c) => c + 1)}
        >
          Click me ({count})
        </button>
        <button
          type="button"
          className="bar-btn"
          onClick={handleToggleTestWindow}
        >
          Toggle test window
        </button>
      </div>
      <div className="bar-right">
        <span className="clock">{clock}</span>
      </div>
    </div>
  );
}
