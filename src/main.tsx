// Entry of the main window: the setup on the first start, afterwards Home and the settings.
import React from "react";
import ReactDOM from "react-dom/client";
import App from "./app/App";
import "./styles/mark.css";
import "./styles/tokens.css";
import "./styles/controls.css";
import "./styles/pages.css";

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>,
);
