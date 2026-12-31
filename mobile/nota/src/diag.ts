//! Журнал диагностики: последние события в localStorage.
//!
//! «То играет, то формат не читается» по памяти не восстанавливаешь, а на
//! iPhone отладчик не подключишь. Журнал пишет запуски, импорт, ошибки
//! воспроизведения и переходы в фон — последние записи лежат в localStorage
//! и открываются кнопкой «Журнал» в шторке ленты, копируются одним нажатием.

import { BUILD_ID } from "./build";

export type DiagLevel = "info" | "warn" | "error";

export interface DiagEntry {
  t: number;
  level: DiagLevel;
  msg: string;
  data?: Record<string, unknown>;
}

export const DIAG_KEY = "nota203.diag";

/** Хвост журнала: длиннее — только шумит и тратит место. */
const MAX_ENTRIES = 80;

let cache: DiagEntry[] | null = null;

function storage(): Storage | null {
  try {
    return globalThis.localStorage ?? null;
  } catch {
    // Приватный режим: доступ к localStorage бросает исключение.
    return null;
  }
}

function isEntry(value: unknown): value is DiagEntry {
  if (typeof value !== "object" || value === null) {
    return false;
  }
  const entry = value as Record<string, unknown>;
  return (
    typeof entry.t === "number" &&
    typeof entry.msg === "string" &&
    (entry.level === "info" || entry.level === "warn" || entry.level === "error")
  );
}

function entries(): DiagEntry[] {
  if (cache) {
    return cache;
  }
  cache = [];
  try {
    const raw = storage()?.getItem(DIAG_KEY);
    if (raw) {
      const parsed: unknown = JSON.parse(raw);
      if (Array.isArray(parsed)) {
        cache = parsed.filter(isEntry).slice(-MAX_ENTRIES);
      }
    }
  } catch {
    // Повреждённый журнал не должен мешать приложению — начинаем с нуля.
    cache = [];
  }
  return cache;
}

function save(): void {
  try {
    storage()?.setItem(DIAG_KEY, JSON.stringify(cache ?? []));
  } catch {
    // Журнал не критичен: не удалось записать — пишем в консоль и ладно.
  }
}

/** Пишет событие. `warn`/`error` дублируются в консоль — для Safari Web
 * Inspector, когда он подключён к Mac. */
export function diagLog(
  level: DiagLevel,
  msg: string,
  data?: Record<string, unknown>,
): void {
  const list = entries();
  const entry: DiagEntry = data
    ? { t: Date.now(), level, msg, data }
    : { t: Date.now(), level, msg };
  list.push(entry);
  while (list.length > MAX_ENTRIES) {
    list.shift();
  }
  save();
  if (level === "error") {
    console.error(formatEntry(entry));
  } else if (level === "warn") {
    console.warn(formatEntry(entry));
  }
}

export function diagEntries(): DiagEntry[] {
  return [...entries()];
}

export function diagClear(): void {
  cache = [];
  save();
}

/** Журнал одним текстом — для вставки в «Сообщения» или тикет. */
export function diagFormat(): string {
  return entries()
    .map(formatEntry)
    .join("\n");
}

function formatEntry(entry: DiagEntry): string {
  const time = new Date(entry.t).toISOString().replace("T", " ").slice(0, 19);
  const data = entry.data ? ` ${JSON.stringify(entry.data)}` : "";
  return `${time} [${entry.level}] ${entry.msg}${data}`;
}

/** Короткое описание любой ошибки для журнала: MediaError, DOMException
 * или обычное исключение. */
export function describeError(error: unknown): Record<string, unknown> {
  if (typeof DOMException !== "undefined" && error instanceof DOMException) {
    return { name: error.name, message: error.message };
  }
  if (typeof MediaError !== "undefined" && error instanceof MediaError) {
    return { mediaError: error.code };
  }
  if (error instanceof Error) {
    return { message: error.message };
  }
  return { value: String(error) };
}

/** Записывает запуск приложения: первая строка каждой «сессии». По ней
 * видно, что iOS убила приложение в фоне и оно открылось заново. */
export function diagBoot(): void {
  const nav = globalThis.navigator;
  let standalone = false;
  try {
    standalone =
      (nav as (Navigator & { standalone?: boolean }) | undefined)
        ?.standalone === true ||
      (typeof matchMedia === "function" &&
        matchMedia("(display-mode: standalone)").matches);
  } catch {
    // matchMedia вне браузера недоступен — не страшно.
  }
  diagLog("info", "запуск", {
    build: BUILD_ID,
    online: nav?.onLine,
    standalone,
    // COOP/COEP-заголовки (тестовая сборка Cloudflare Pages): только в
    // изолированном контексте доступны SharedArrayBuffer и потоки WASM.
    isolated:
      (globalThis as { crossOriginIsolated?: boolean }).crossOriginIsolated ===
      true,
    ua: nav?.userAgent?.slice(0, 140),
  });
}