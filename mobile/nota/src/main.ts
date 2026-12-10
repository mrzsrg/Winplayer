//! Точка входа PWA «Нота-203».

import "./style.css";
import { NotaApp } from "./app";

async function boot(): Promise<void> {
  const app = new NotaApp();
  await app.start();

  // Service worker только в собранной версии: в dev он мешал бы hot reload.
  if (import.meta.env.PROD && "serviceWorker" in navigator) {
    window.addEventListener("load", () => {
      void navigator.serviceWorker
        .register("./sw.js", { updateViaCache: "none" })
        .catch((error: unknown) => console.warn("sw", error));
    });
  }
}

void boot().catch((error: unknown) => {
  console.error("nota", error);
  const overlay = document.getElementById("boot");
  if (overlay) {
    overlay.classList.remove("done");
    overlay.replaceChildren();
    const title = document.createElement("div");
    title.className = "boot-mark";
    title.textContent = "НОТА-203";
    const text = document.createElement("div");
    text.className = "boot-sub boot-error";
    text.textContent =
      error instanceof Error ? error.message : "Не удалось запустить деку";
    overlay.append(title, text);
  }
});
