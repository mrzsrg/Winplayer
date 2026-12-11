// Service worker «Ноты-203»: приложение открывается без сети, а спрайты и
// звуки не перезагружаются на каждом старте. Навигация — network-first:
// после деплоя свежий index.html подхватывается сразу, старый остаётся
// запасным вариантом для offline. Остальные GET — cache-first: имена файлов
// у Vite содержат хэш, поэтому устаревших копий не бывает.

const CACHE = "nota203-v5";
const SHELL = [
  "./",
  "./manifest.webmanifest",
  "./icons/icon-180.png?v=2",
  "./icons/icon-192.png?v=2",
  "./icons/icon-512.png?v=2",
  // Щелчки и перемотка нужны и без сети: медиаэлемент запрашивает их
  // Range-запросами, которые service worker намеренно не кэширует,
  // поэтому кладём файлы в оболочку целиком.
  "./sfx/pressed.mp3",
  "./sfx/stop.mp3",
  "./sfx/on_powered_btn.mp3",
  "./sfx/off_powered_btn.mp3",
  "./sfx/rewind.mp3",
];

self.addEventListener("install", (event) => {
  event.waitUntil(
    caches
      .open(CACHE)
      .then((cache) => cache.addAll(SHELL))
      .catch(() => undefined)
      .then(() => self.skipWaiting()),
  );
});

self.addEventListener("activate", (event) => {
  event.waitUntil(
    caches
      .keys()
      .then((keys) =>
        Promise.all(
          keys.filter((key) => key !== CACHE).map((key) => caches.delete(key)),
        ),
      )
      .then(() => self.clients.claim()),
  );
});

self.addEventListener("fetch", (event) => {
  const request = event.request;
  if (request.method !== "GET") {
    return;
  }
  const url = new URL(request.url);
  if (url.origin !== self.location.origin) {
    return;
  }
  // Медиа тянется кусками. Частичные ответы кэшировать нельзя, но если файл
  // уже лежит в оболочке целиком (щелчки и rewind.mp3), отдаём его на
  // Range-запрос: браузер примет полный ответ 200 и звук останется offline.
  if (request.headers.has("range")) {
    event.respondWith(
      caches.match(request).then((cached) => cached || fetch(request)),
    );
    return;
  }

  if (request.mode === "navigate") {
    event.respondWith(
      fetch(request)
        .then((response) => {
          // 5xx от хостинга — это тоже «сети нет»: отдаём сохранённую
          // оболочку, иначе offline-запуск упрётся в страницу ошибки.
          if (!response.ok) {
            throw new Error(`navigate ${response.status}`);
          }
          const copy = response.clone();
          void caches.open(CACHE).then((cache) => cache.put(request, copy));
          return response;
        })
        .catch(() =>
          caches
            .match(request)
            .then((cached) => cached || caches.match("./")),
        ),
    );
    return;
  }

  event.respondWith(
    caches.match(request).then((cached) => {
      if (cached) {
        return cached;
      }
      return fetch(request).then((response) => {
        if (response.ok && response.type === "basic") {
          const copy = response.clone();
          void caches.open(CACHE).then((cache) => cache.put(request, copy));
        }
        return response;
      });
    }),
  );
});
