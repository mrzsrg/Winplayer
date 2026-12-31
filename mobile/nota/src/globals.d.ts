/**
 * True только в тестовой сборке для Cloudflare Pages (`npm run build:cf`,
 * `NOTA_CF_TEST=1`): многопоточный WASM-инференс и COOP/COEP-заголовки из
 * файла `_headers`. Выставляется через `define` в `vite.config.ts`; в
 * обычных сборках и тестах — false (мёртвые ветки срезаются минификатором).
 */
declare const __NOTA_CF_TEST__: boolean;