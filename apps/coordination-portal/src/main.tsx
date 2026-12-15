import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import "./tokens.css";
import "./layout.css";
import { App } from "./App";

const rootElement = document.getElementById("root");
if (rootElement) {
  createRoot(rootElement).render(
    <StrictMode>
      <App />
    </StrictMode>,
  );
}
