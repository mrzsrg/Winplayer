import { defineConfig } from "vitest/config";

// Сборка кладётся рядом с index.html: приложение ставится и с GitHub Pages,
// где сайт живёт в подпапке, поэтому все ссылки относительные.
export default defineConfig({
  base: "./",
  build: {
    target: "es2022",
    assetsInlineLimit: 0,
  },
  test: {
    environment: "node",
    include: ["tests/**/*.test.ts"],
  },
});
