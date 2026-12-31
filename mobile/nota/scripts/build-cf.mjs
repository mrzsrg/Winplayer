//! Тестовая сборка для Cloudflare Pages (`npm run build:cf`).
//!
//! Отличия от обычного `npm run build`:
//! - `NOTA_CF_TEST=1` → в приложении `__NOTA_CF_TEST__` становится true:
//!   инференс WASM до 2 потоков (воркер срезает по crossOriginIsolated) и
//!   CPU с первого запуска (WebGPU на iOS убивался по памяти);
//! - файл `_headers` (COOP/COEP) копируется в `dist-cf` — Cloudflare Pages
//!   раздаёт его как заголовки ответов, страница получает
//!   crossOriginIsolated → SharedArrayBuffer.
//!
//! Каталог вывода — `dist-cf`, обычный `dist` не перезаписывается.
process.env.NOTA_CF_TEST = "1";

const { build } = await import("vite");

await build({ build: { outDir: "dist-cf" } });