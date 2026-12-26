import { Indicator } from "./components/Indicator";
import { createRoot } from "react-dom/client";
import { App } from "./App";
import "./style.css";
import "./styles/palette-transcript.css";

createRoot(document.getElementById("root")!).render(
  new URLSearchParams(location.search).get("window") === "indicator" ? (
    <Indicator />
  ) : (
    <App />
  ),
);
