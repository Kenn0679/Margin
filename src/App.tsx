import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";

function formatClock(date: Date): string {
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
}

export default function App() {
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
