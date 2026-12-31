import { createHash } from "node:crypto";
import {
  createReadStream,
  existsSync,
  readFileSync,
} from "node:fs";
import {
  copyFile,
  mkdir,
  readdir,
  readFile,
  stat,
  writeFile,
} from "node:fs/promises";
import { join, relative, resolve } from "node:path";

import { defineConfig } from "vitest/config";
import type { Plugin } from "vite";

import { patchStemModel } from "./src/model-shape";
import { STEM_FRAMES, STEM_MODEL_PART_BYTES } from "./src/stem-core";

/**
 * Тестовая сборка Cloudflare Pages (`NOTA_CF_TEST=1`, `npm run build:cf`):
 * в `dist-cf` кладётся файл `_headers` (COOP/COEP → crossOriginIsolated →
 * SharedArrayBuffer), а в приложении включаются потоки WASM (под флагом
 * `__NOTA_CF_TEST__`). Обычные сборки (`npm run build`) не затрагиваются.
 */
const cfTest = process.env.NOTA_CF_TEST === "1";

/** Модель UVR MDX-Net лежит в assets/models (не хранится в Git). */
const MODEL_FILE = "UVR-MDX-NET-Voc_FT.onnx";
/** Исходный файл с Hugging Face: проверяется до преобразования. */
const SOURCE_MODEL_BYTES = 66_762_490;
const SOURCE_MODEL_SHA256 =
  "534b2070fcc7df514b13ef660dc8cbb328679c2374d04354a5c42bb14ecce111";
/**
 * Файл, который уходит в `dist/models`: у размерности батча входа/выхода
 * убрано имя `batch_size`, а последняя размерность формы равна `STEM_FRAMES`
 * (64 кадра; см. `src/model-shape.ts`) — иначе ONNX Runtime держит все
 * промежуточные буферы WebGPU живыми до конца `run`, а полные 256 кадров
 * дают пик ~0,65 ГБ. Размер и SHA-256 должны совпадать с
 * `STEM_MODEL_BYTES`/`STEM_MODEL_SHA256` в `src/stem-core.ts`.
 */
const MODEL_BYTES = 66_762_464;
const MODEL_SHA256 =
  "34a4111bcddc5605eb50897aeb3c3b8c2ae476c8a6b9c9a009caae858297e5dc";

function preparePatchedModel(source: Uint8Array): Buffer {
  if (source.byteLength !== SOURCE_MODEL_BYTES) {
    throw new Error(
      `[nota] модель ${MODEL_FILE}: ${source.byteLength} байт вместо ${SOURCE_MODEL_BYTES}`,
    );
  }
  const sourceDigest = createHash("sha256").update(source).digest("hex");
  if (sourceDigest !== SOURCE_MODEL_SHA256) {
    throw new Error(
      `[nota] модель ${MODEL_FILE} повреждена: SHA-256 ${sourceDigest}`,
    );
  }
  const patched = patchStemModel(source, STEM_FRAMES);
  if (patched.byteLength !== MODEL_BYTES) {
    throw new Error(
      `[nota] преобразованная модель ${MODEL_FILE}: ${patched.byteLength} байт вместо ${MODEL_BYTES}`,
    );
  }
  const digest = createHash("sha256").update(patched).digest("hex");
  if (digest !== MODEL_SHA256) {
    throw new Error(
      `[nota] преобразованная модель ${MODEL_FILE} не совпала по SHA-256: ${digest}`,
    );
  }
  return Buffer.from(patched);
}

/**
 * Файлы ONNX Runtime Web для двух сборок Worker'а:
 * - `onnxruntime-web/jspi` (нативный WebGPU EP без Asyncify — Safari 27+/
 *   iOS 27+, Chrome/Edge 137+, Firefox 153+);
 * - `onnxruntime-web/wasm` (обычный WASM без Asyncify — запасной путь).
 * JSEP-сборка (`/all`) не используется: на WebKit/iOS её OMG JIT раздувает
 * память и убивает вкладку. JS-обвязка попадает в бандл Worker'а из
 * node_modules, а WASM и его загрузчик копируются в `dist/ort-<версия>/`
 * и раздаются тем же origin, чтобы приложение работало офлайн без CDN.
 */
const ORT_FILES: Record<string, string> = {
  "ort-wasm-simd-threaded.jspi.wasm": "application/wasm",
  "ort-wasm-simd-threaded.jspi.mjs": "text/javascript; charset=utf-8",
  "ort-wasm-simd-threaded.wasm": "application/wasm",
  "ort-wasm-simd-threaded.mjs": "text/javascript; charset=utf-8",
};

/**
 * Раздаёт модель и WASM ONNX Runtime в `vite dev` и копирует их в `dist`
 * при сборке. В precache service worker они не попадают (см. ниже):
 * модель скачивается по требованию при первом нажатии «1-4»/«3-2» и
 * проверяется по SHA-256, а WASM кэшируется после первого запуска.
 */
function neuralAssets(): Plugin {
  let root = process.cwd();
  let outDir = "dist";
  let ortVersion = "";
  let modelSource = "";
  let ortSource = "";

  return {
    name: "nota-neural-assets",
    configResolved(config) {
      root = config.root;
      outDir = config.build.outDir;
      const pkg = JSON.parse(
        readFileSync(
          resolve(root, "node_modules/onnxruntime-web/package.json"),
          "utf8",
        ),
      ) as { version: string };
      ortVersion = pkg.version;
      modelSource = resolve(root, "../../assets/models", MODEL_FILE);
      ortSource = resolve(root, "node_modules/onnxruntime-web/dist");
    },
    configureServer(server) {
      let patchedModel: Buffer | null = null;
      const loadPatchedModel = async (): Promise<Buffer> => {
        if (!patchedModel) {
          if (!existsSync(modelSource)) {
            throw new Error(
              `[nota] нет модели ${modelSource}; положите ${MODEL_FILE} в assets/models`,
            );
          }
          patchedModel = preparePatchedModel(await readFile(modelSource));
        }
        return patchedModel;
      };
      server.middlewares.use((req, res, next) => {
        if (!req.url) {
          next();
          return;
        }
        const pathname = decodeURIComponent(
          req.url.split("?")[0] ?? "",
        );
        if (pathname === `/models/${MODEL_FILE}`) {
          void loadPatchedModel()
            .then((body) => {
              res.statusCode = 200;
              res.setHeader("Content-Type", "application/octet-stream");
              res.setHeader("Content-Length", String(body.byteLength));
              res.setHeader("Cache-Control", "no-cache");
              res.end(body);
            })
            .catch((error) => {
              res.statusCode = 500;
              res.end(error instanceof Error ? error.message : String(error));
            });
          return;
        }
        let file: string | null = null;
        let contentType = "application/octet-stream";
        if (pathname.startsWith(`/ort-${ortVersion}/`)) {
          const name = pathname.slice(`/ort-${ortVersion}/`.length);
          if (Object.prototype.hasOwnProperty.call(ORT_FILES, name)) {
            file = join(ortSource, name);
            contentType = ORT_FILES[name];
          }
        }
        if (!file) {
          next();
          return;
        }
        if (!existsSync(file)) {
          res.statusCode = 404;
          res.end("not found");
          return;
        }
        const target = file;
        void stat(target)
          .then((info) => {
            res.statusCode = 200;
            res.setHeader("Content-Type", contentType);
            res.setHeader("Content-Length", String(info.size));
            res.setHeader("Cache-Control", "no-cache");
            createReadStream(target).pipe(res);
          })
          .catch(next);
      });
    },
    async writeBundle() {
      if (!existsSync(modelSource)) {
        throw new Error(
          `[nota] нет модели ${modelSource}; положите ${MODEL_FILE} в assets/models`,
        );
      }
      const model = preparePatchedModel(await readFile(modelSource));
      const dist = resolve(root, outDir);
      await mkdir(join(dist, "models"), { recursive: true });
      if (cfTest) {
        // Cloudflare Pages держит не файл тяжелее 25 МиБ — в тестовой
        // сборке модель разложена на части, приложение склеивает их обратно.
        const partCount = Math.ceil(MODEL_BYTES / STEM_MODEL_PART_BYTES);
        for (let part = 0; part < partCount; part += 1) {
          const bytes = model.subarray(
            part * STEM_MODEL_PART_BYTES,
            Math.min(model.byteLength, (part + 1) * STEM_MODEL_PART_BYTES),
          );
          if (bytes.byteLength > 25 * 1024 * 1024) {
            throw new Error(
              `[nota] тестовая сборка: часть модели ${part} тяжелее 25 МиБ`,
            );
          }
          await writeFile(join(dist, "models", `${MODEL_FILE}.part${part}`), bytes);
        }
        console.log(
          `[nota] тестовая сборка: модель разложена на ${partCount} частей ≤ 25 МиБ (Cloudflare Pages)`,
        );
      } else {
        await writeFile(join(dist, "models", MODEL_FILE), model);
      }
      const ortDir = join(dist, `ort-${ortVersion}`);
      await mkdir(ortDir, { recursive: true });
      for (const name of Object.keys(ORT_FILES)) {
        const source = join(ortSource, name);
        if (!existsSync(source)) {
          throw new Error(`[nota] нет файла ONNX Runtime: ${source}`);
        }
        await copyFile(source, join(ortDir, name));
      }
      if (cfTest) {
        const headersSource = resolve(root, "_headers");
        if (!existsSync(headersSource)) {
          throw new Error(`[nota] тестовая сборка: нет файла _headers (${headersSource})`);
        }
        await copyFile(headersSource, join(dist, "_headers"));
        console.log("[nota] тестовая сборка Cloudflare: _headers (COOP/COEP)");
      }
      console.log(
        `[nota] нейросеть: ${MODEL_FILE} (${(MODEL_BYTES / 1048576).toFixed(1)} МиБ, ${STEM_FRAMES} кадров) и ONNX Runtime ${ortVersion}`,
      );
    },
  };
}

/**
 * Вписывает в service worker список всех файлов сборки.
 *
 * Раньше `sw.js` кэшировал только несколько заранее известных файлов, а
 * хэшированные `assets/*` подхватывались уже по факту первого запроса.
 * Если установить приложение и сразу уйти в офлайн, часть картинок могла
 * не успеть закэшироваться. Здесь после сборки в `sw.js` подставляется
 * полный список, а версия кэша считается по содержимому файлов: изменился
 * любой спрайт — старый кэш заменяется.
 *
 * Модель и рантайм ONNX Runtime в этот список не входят: это ~92 МиБ,
 * которые нельзя тянуть при установке PWA. Они кэшируются отдельно и
 * только при первом запуске разделения на стемы.
 */
function offlinePrecache(): Plugin {
  let outDir = "dist";

  return {
    name: "nota-offline-precache",
    apply: "build",
    configResolved(config) {
      outDir = config.build.outDir;
    },
    async closeBundle() {
      const root = process.cwd();
      const dist = resolve(root, outDir);
      const files: string[] = [];
      const hash = createHash("sha256");

      const walk = async (dir: string): Promise<void> => {
        for (const entry of await readdir(dir, { withFileTypes: true })) {
          const full = join(dir, entry.name);
          if (entry.isDirectory()) {
            await walk(full);
            continue;
          }
          const path = relative(dist, full).split("\\").join("/");
          // Сам service worker не кэшируем: браузер должен видеть его
          // обновления, иначе приложение застрянет на старой версии.
          // Нейросеть и рантайм — по требованию, см. neuralAssets().
          if (
            path === "sw.js" ||
            path.startsWith("models/") ||
            path.startsWith("ort-")
          ) {
            continue;
          }
          files.push(path);
        }
      };

      await walk(dist);
      files.sort();
      // Хэшируем уже отсортированный список: порядок обхода каталога не
      // должен менять версию кэша от сборки к сборке.
      for (const path of files) {
        hash.update(path);
        hash.update(await readFile(join(dist, path)));
      }

      const urls = ["./", ...files.map((path) => `./${path}`)];
      const version = hash.digest("hex").slice(0, 12);
      const swPath = join(dist, "sw.js");
      const sw = await readFile(swPath, "utf8");
      const injected = sw
        .replace('"nota203-__CACHE_VERSION__"', JSON.stringify(`nota203-${version}`))
        .replace('/*__PRECACHE__*/["./"]', JSON.stringify(urls));

      if (injected === sw) {
        throw new Error("в sw.js не найдены метки __CACHE_VERSION__/__PRECACHE__");
      }
      await writeFile(swPath, injected);
      console.log(
        `[nota] офлайн-кэш: ${urls.length} файлов, версия ${version}`,
      );
    },
  };
}

// Сборка кладётся рядом с index.html: приложение ставится и с GitHub Pages,
// где сайт живёт в подпапке, поэтому все ссылки относительные.
export default defineConfig({
  base: "./",
  define: {
    // Флаг тестовой сборки (см. `cfTest` выше). В продакшен-сборках и
    // тестах — false: минификатор вырезает мёртвые ветки.
    __NOTA_CF_TEST__: JSON.stringify(cfTest),
    // Лёгкая сборка GitHub: кнопки стемов работают на быстрой маске из
    // `dsp-stems`, нейросеть (CF) выключена. В CF-сборке — false.
    __NOTA_LITE__: JSON.stringify(!cfTest),
  },
  plugins: [neuralAssets(), offlinePrecache()],
  resolve: {
    alias: {
      // Внешние сборки ONNX Runtime Web (без вшитого загрузчика WASM):
      // иначе Vite видит статический `new URL("ort-wasm-*.wasm")` внутри
      // bundle-варианта и кладёт лишние копии WASM в assets/.
      "onnxruntime-web/jspi": resolve(
        process.cwd(),
        "node_modules/onnxruntime-web/dist/ort.jspi.min.mjs",
      ),
      "onnxruntime-web/wasm": resolve(
        process.cwd(),
        "node_modules/onnxruntime-web/dist/ort.wasm.min.mjs",
      ),
    },
  },
  build: {
    target: "es2022",
    assetsInlineLimit: 0,
  },
  worker: {
    // Worker с ONNX Runtime выбирает сборку (JSPI или WASM) динамическим
    // импортом, поэтому ему нужен формат ES-модуля, а не IIFE.
    format: "es",
  },
  test: {
    environment: "node",
    include: ["tests/**/*.test.ts"],
  },
});
