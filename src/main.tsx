import React from "react";
import ReactDOM from "react-dom/client";
import "./fonts.css";
import "./styles.css";
import App from "./App";

const root = document.documentElement;
root.dataset.material = "glass";
root.dataset.mode = "dark";
root.dataset.edge = "top";
root.dataset.digits = "inter";

const view = new URLSearchParams(window.location.search).get("view");
if (view === "island") {
  root.classList.add("view-island");
  document.title = "Margin Island";
} else if (view === "widgets") {
  root.classList.add("view-widgets");
  document.title = "Margin Widgets";
} else {
  document.title = "Margin Bar";
}

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>
);
