/**
 * True только в тестовой сборке для Cloudflare Pages (`npm run build:cf`,
 * `NOTA_CF_TEST=1`): многопоточный WASM-инференс и COOP/COEP-заголовки из
 * файла `_headers`. Выставляется через `define` в `vite.config.ts`; в
 * обычных сборках и тестах — false (мёртвые ветки срезаются минификатором).
 */
declare const __NOTA_CF_TEST__: boolean;

/**
 * True в обычной (продакшен/GitHub Pages) сборке: кнопки «1-4»/«3-2»
 * используют быстрое не-нейросетевое разделение из `src/dsp-stems.ts` —
 * без загрузки модели и без ONNX Runtime. В тестовой CF-сборке — false
 * (там остаётся нейросеть). Выставляется через `define` в `vite.config.ts`.
 */
declare const __NOTA_LITE__: boolean;