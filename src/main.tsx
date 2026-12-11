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

if (new URLSearchParams(window.location.search).get("view") === "island") {
  root.classList.add("view-island");
  document.title = "Margin Island";
} else {
  document.title = "Margin Bar";
}

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>
);
