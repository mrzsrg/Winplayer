import { createHash } from "node:crypto";
import { readdir, readFile, writeFile } from "node:fs/promises";
import { join, relative, resolve } from "node:path";

import { defineConfig } from "vitest/config";
import type { Plugin } from "vite";

/**
 * Вписывает в service worker список всех файлов сборки.
 *
 * Раньше `sw.js` кэшировал только несколько заранее известных файлов, а
 * хэшированные `assets/*` подхватывались уже по факту первого запроса.
 * Если установить приложение и сразу уйти в офлайн, часть картинок могла
 * не успеть закэшироваться. Здесь после сборки в `sw.js` подставляется
 * полный список, а версия кэша считается по содержимому файлов: изменился
 * любой спрайт — старый кэш заменяется.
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
          if (path === "sw.js") {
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
  plugins: [offlinePrecache()],
  build: {
    target: "es2022",
    assetsInlineLimit: 0,
  },
  test: {
    environment: "node",
    include: ["tests/**/*.test.ts"],
  },
});
