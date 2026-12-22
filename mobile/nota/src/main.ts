//! Точка входа PWA «Нота-203».

import "./style.css";
import { NotaApp } from "./app";
import { requestPersistentStorage } from "./library";
import { diagBoot, diagLog } from "./diag";

let updateBannerShown = false;

/**
 * Показывает полоску «есть новая версия». Без неё новый service worker
 * ждал бы закрытия всех вкладок, а приложение могло месяцами работать на
 * старом кэше.
 */
function showUpdateBanner(worker: ServiceWorker): void {
  if (updateBannerShown) {
    return;
  }
  updateBannerShown = true;

  const banner = document.createElement("div");
  banner.className = "update-banner";
  const text = document.createElement("span");
  text.textContent = "Есть новая версия";
  const button = document.createElement("button");
  button.type = "button";
  button.textContent = "Обновить";
  button.addEventListener("click", () => {
    button.disabled = true;
    button.textContent = "Обновляю…";
    navigator.serviceWorker.addEventListener(
      "controllerchange",
      () => window.location.reload(),
      { once: true },
    );
    worker.postMessage({ type: "SKIP_WAITING" });
  });

  banner.append(text, button);
  document.body.append(banner);
}

/** Приложение запущено в нативной обёртке Capacitor (APK), а не как PWA. */
function isNativeShell(): boolean {
  const capacitor = (
    window as unknown as {
      Capacitor?: { isNativePlatform?: () => boolean };
    }
  ).Capacitor;
  return (
    typeof capacitor?.isNativePlatform === "function" &&
    capacitor.isNativePlatform()
  );
}

async function setupServiceWorker(): Promise<void> {
  if (!("serviceWorker" in navigator)) {
    return;
  }
  try {
    const registration = await navigator.serviceWorker.register("./sw.js", {
      updateViaCache: "none",
    });

    const offerUpdate = (worker: ServiceWorker | null): void => {
      // На первой установке контроллера ещё нет — обновлять нечего.
      if (worker && navigator.serviceWorker.controller) {
        showUpdateBanner(worker);
      }
    };

    if (registration.waiting) {
      offerUpdate(registration.waiting);
    }
    registration.addEventListener("updatefound", () => {
      const worker = registration.installing;
      if (!worker) {
        return;
      }
      worker.addEventListener("statechange", () => {
        if (worker.state === "installed") {
          offerUpdate(worker);
        }
      });
    });

    // Браузер сам проверяет sw.js при навигации; после возврата в
    // приложение делаем это ещё раз, чтобы обновление не ждало суток.
    document.addEventListener("visibilitychange", () => {
      if (!document.hidden) {
        void registration.update();
      }
    });
  } catch (error) {
    console.warn("sw", error);
  }
}

async function boot(): Promise<void> {
  // Первая строка журнала каждой сессии: по ней видно, что iOS убила
  // приложение в фоне и оно открылось заново.
  diagBoot();

  // Регистрируем service worker сразу, не дожидаясь деки: иначе на первом
  // запуске пользователь может закрыть приложение раньше, чем весь кэш
  // скачается, и офлайн-версия останется неполной.
  // В APK Capacitor ассеты уже лежат внутри приложения: service worker не
  // нужен и только рисковал бы отдавать старый кэш после обновления APK.
  if (import.meta.env.PROD && !isNativeShell()) {
    if (document.readyState === "complete") {
      void setupServiceWorker();
    } else {
      window.addEventListener("load", () => void setupServiceWorker(), {
        once: true,
      });
    }
  }

  // Просим у iOS «постоянное» хранилище: так система реже вытесняет
  // загруженную музыку при нехватке места.
  void requestPersistentStorage();

  const app = new NotaApp();
  await app.start();
}

void boot().catch((error: unknown) => {
  diagLog("error", "сбой запуска", {
    message: error instanceof Error ? error.message : String(error),
  });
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
