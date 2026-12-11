import React from "react";
import ReactDOM from "react-dom/client";
import "./fonts.css";
import "./styles.css";
import App from "./App";

const root = document.documentElement;
root.dataset.material = "glass";
root.dataset.mode = "dark";
root.classList.add("view-widgets");
document.title = "Margin Widgets";

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>
);
