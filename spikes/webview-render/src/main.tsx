import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import App from "./App";
import { installClientLogForwarding } from "./lib/clientLog";
import "./styles.css";

installClientLogForwarding();

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
