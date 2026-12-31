// Service worker «Ноты-203»: после первого онлайн-запуска приложение
// работает полностью офлайн. Список файлов и версию кэша подставляет
// Vite-плагин при сборке (см. vite.config.ts), поэтому сюда попадают и
// хэшированные assets/*, и спрайты, и звуки, и иконки.
//
// Навигация — cache-first с обновлением в фоне: приложение стартует
// мгновенно даже на плохой сети, а свежий index.html подхватывается к
// следующему запуску. Остальные GET — cache-first; Range-запросы медиа
// получают полный файл из кэша, иначе iOS не проиграет звук офлайн.

const CACHE = "nota203-__CACHE_VERSION__";
// Модель и рантайм ONNX Runtime переживают обновление приложения: это ~92 МиБ,
// которые не хочется качать заново после каждого деплоя. Версия v4 — модель
// без имени у размерности батча и с 64 кадрами (см. src/model-shape.ts); старые
// кэши v2/v3 удалятся при активации нового service worker'а.
const NEURAL_CACHE = "nota203-neural-v4";
const PRECACHE = /*__PRECACHE__*/["./"];

self.addEventListener("install", (event) => {
  event.waitUntil(
    (async () => {
      const cache = await caches.open(CACHE);
      // addAll падает целиком из-за одного файла; грузим по одному, чтобы
      // частичный сбой не оставил приложение совсем без офлайна.
      await Promise.all(
        PRECACHE.map(async (url) => {
          try {
            await cache.add(url);
          } catch (error) {
            console.warn("precache", url, error);
          }
        }),
      );
    })(),
  );
});

self.addEventListener("activate", (event) => {
  event.waitUntil(
    caches
      .keys()
      .then((keys) =>
        Promise.all(
          keys
            .filter(
              (key) =>
                key.startsWith("nota203-") &&
                key !== CACHE &&
                key !== NEURAL_CACHE,
            )
            .map((key) => caches.delete(key)),
        ),
      )
      .then(() => self.clients.claim()),
  );
});

self.addEventListener("message", (event) => {
  if (event.data?.type === "SKIP_WAITING") {
    void self.skipWaiting();
  }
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

  // Модель разделения стемов приложение качает само: со стримом прогресса,
  // проверкой SHA-256 и записью в NEURAL_CACHE. Здесь только пропускаем
  // запрос в сеть, чтобы не хранить 64 МиБ дважды.
  if (url.pathname.includes("/models/")) {
    return;
  }
  const neuralRuntime = /\/ort-[^/]+\//.test(url.pathname);

  // Медиа тянется кусками. Частичные ответы кэшировать нельзя, но если файл
  // уже лежит в кэше целиком, отдаём его на Range-запрос: браузер примет
  // полный ответ 200, и звук останется офлайн.
  if (request.headers.has("range")) {
    event.respondWith(
      caches
        .match(request, { ignoreSearch: true, ignoreVary: true })
        .then((cached) => cached || fetch(request)),
    );
    return;
  }

  if (request.mode === "navigate") {
    // HTML — network-first: оболочка всегда свежая, кэш только как офлайн-
    // фолбэк. Cache-first для index.html застревал на старой версии, пока
    // service worker сам не обновится (на iOS это происходит ненадёжно).
    event.respondWith(
      (async () => {
        try {
          const response = await fetch(request);
          if (
            response.ok &&
            response.headers.get("content-type")?.includes("text/html")
          ) {
            const cache = await caches.open(CACHE);
            await cache.put("./", response.clone());
          }
          return response;
        } catch {
          const cached =
            (await caches.match(request, {
              ignoreSearch: true,
              ignoreVary: true,
            })) || (await caches.match("./", { ignoreVary: true }));
          return cached || Response.error();
        }
      })(),
    );
    return;
  }

  event.respondWith(
    (async () => {
      // ignoreVary: статические файлы сборки одинаковы для любых
      // заголовков, а часть хостингов помечает их `Vary: Origin` —
      // без этого модульные скрипты с `crossorigin` не находились офлайн.
      const cached = await caches.match(request, {
        ignoreSearch: true,
        ignoreVary: true,
      });
      if (cached) {
        return cached;
      }
      const response = await fetch(request);
      if (response.ok && response.type === "basic") {
        const cache = await caches.open(neuralRuntime ? NEURAL_CACHE : CACHE);
        // Не ждём запись: ответ важен пользователю сейчас, кэш — потом.
        void cache.put(request, response.clone());
      }
      return response;
    })(),
  );
});
