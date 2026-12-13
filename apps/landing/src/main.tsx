import { StrictMode } from "react";
import { createRoot, hydrateRoot } from "react-dom/client";
import "./tokens.css";
import "./layout.css";
import { App } from "./App";

const rootElement = document.getElementById("root");
if (rootElement) {
  const tree = (
    <StrictMode>
      <App />
    </StrictMode>
  );
  if (rootElement.hasChildNodes() && rootElement.innerHTML.trim() !== "<!--app-html-->") {
    hydrateRoot(rootElement, tree);
  } else {
    createRoot(rootElement).render(tree);
  }
}
