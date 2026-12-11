import React from "react";
import ReactDOM from "react-dom/client";
import "./fonts.css";
import "./styles.css";
import App from "./App";

const root = document.documentElement;
root.dataset.material = "glass";
root.dataset.mode = "dark";
root.dataset.edge = "top";

const view = new URLSearchParams(window.location.search).get("view");
if (view === "widgets") {
  root.classList.add("view-widgets");
  document.title = "Margin Widgets";
} else {
  root.classList.add("view-island");
  document.title = "Margin Island";
}

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>
);
