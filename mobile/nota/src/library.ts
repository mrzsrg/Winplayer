//! Лента: импорт музыки в IndexedDB.
//!
//! iOS не отдаёт приложениям файлы из «Музыки» (там DRM), поэтому треки
//! попадают в приложение через системный выбор файлов: «Файлы», iCloud Drive,
//! AirDrop с компьютера или «Общий доступ» из другого приложения.

import { unzip, zip, type Unzipped } from "fflate";

import { diagLog } from "./diag";
import { durationFromBytes } from "./duration";

export interface TrackRecord {
  id: string;
  name: string;
  blob: Blob;
  duration: number;
  addedAt: number;
  /** Запись с микрофона: для неё в ленте есть кнопка «Сохранить в Файлы». */
  recorded?: boolean;
}

const DB_NAME = "nota203";
const STORE = "tracks";
const VERSION = 1;

let database: Promise<IDBDatabase> | null = null;

function openDatabase(): Promise<IDBDatabase> {
  if (database) {
    return database;
  }
  database = new Promise((resolve, reject) => {
    const request = indexedDB.open(DB_NAME, VERSION);
    request.onupgradeneeded = () => {
      const db = request.result;
      if (!db.objectStoreNames.contains(STORE)) {
        db.createObjectStore(STORE, { keyPath: "id" });
      }
    };
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
    request.onblocked = () => reject(new Error("IndexedDB заблокирована"));
  });
  return database;
}

function requestToPromise<T>(request: IDBRequest<T>): Promise<T> {
  return new Promise((resolve, reject) => {
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
  });
}

function transactionDone(transaction: IDBTransaction): Promise<void> {
  return new Promise((resolve, reject) => {
    transaction.oncomplete = () => resolve();
    transaction.onerror = () => reject(transaction.error);
    transaction.onabort = () => reject(transaction.error);
  });
}

export async function listTracks(): Promise<TrackRecord[]> {
  const db = await openDatabase();
  const transaction = db.transaction(STORE, "readonly");
  const request = transaction.objectStore(STORE).getAll();
  const tracks = await requestToPromise(request as IDBRequest<TrackRecord[]>);
  return tracks.sort((a, b) => a.addedAt - b.addedAt);
}

/**
 * Свежее чтение одной записи из базы. Нужно для восстановления: в живом
 * процессе WebKit иногда «забывает» содержимое blob'ов, а при повторном
 * чтении из IndexedDB байты возвращаются рабочие — трек при этом не нужно
 * ни удалять, ни переустанавливать приложение.
 */
export async function rereadTrack(
  id: string,
): Promise<TrackRecord | undefined> {
  const db = await openDatabase();
  const transaction = db.transaction(STORE, "readonly");
  const request = transaction.objectStore(STORE).get(id);
  const track = await requestToPromise(
    request as IDBRequest<TrackRecord | undefined>,
  );
  return track;
}

/**
 * Читает всё содержимое трека в память. На iOS blob из IndexedDB живёт как
 * ссылка на файл, и WebKit со временем перестаёт отдавать его медиаэлементу
 * и `fetch`: заголовок читается, а звук не открывается. ArrayBuffer от этого
 * не зависит — из него собирается свежий Blob в памяти для каждой загрузки.
 * Если первое чтение не удалось или вернуло мусор, перечитываем запись из
 * IndexedDB. `null` — данные недоступны.
 */
export async function readTrackBytes(
  track: TrackRecord,
): Promise<ArrayBuffer | null> {
  const fromBlob = await readBlobBytes(track.blob, track.blob.size);
  if (fromBlob) {
    return fromBlob;
  }
  try {
    const fresh = await rereadTrack(track.id);
    if (!fresh) {
      return null;
    }
    return await readBlobBytes(fresh.blob, track.blob.size);
  } catch {
    return null;
  }
}

async function readBlobBytes(
  blob: Blob,
  expectedSize: number,
): Promise<ArrayBuffer | null> {
  if (blob.size <= 0 || expectedSize <= 0) {
    return null;
  }
  try {
    const data = await blob.arrayBuffer();
    if (data.byteLength !== expectedSize) {
      return null;
    }
    if (!hasAudioBytes(data)) {
      return null;
    }
    return data;
  } catch {
    return null;
  }
}

/**
 * В байтах есть непустые данные, а не только нули. Смотрим начало (там
 * сигнатура файла) и прореженно весь файл: молчание в середине трека — не
 * повод считать его затёртым, а вот целиком нулевой буфер — повод.
 */
function hasAudioBytes(data: ArrayBuffer): boolean {
  const bytes = new Uint8Array(data);
  if (bytes.length === 0) {
    return false;
  }
  let headNonZero = false;
  for (let index = 0; index < Math.min(16, bytes.length); index += 1) {
    if (bytes[index] !== 0) {
      headNonZero = true;
      break;
    }
  }
  if (!headNonZero) {
    return false;
  }
  let sampled = 0;
  for (let index = 0; index < bytes.length; index += 4096) {
    if (bytes[index] !== 0) {
      sampled += 1;
    }
  }
  const needed = Math.min(8, Math.max(1, Math.ceil(bytes.length / 4096)));
  return sampled >= needed;
}

export interface ImportFailure {
  name: string;
  reason: string;
}

export interface ImportProgress {
  /** Сколько файлов уже обработано (успешно или с отказом). */
  done: number;
  total: number;
  /** Имя файла, который только что закончили. */
  name: string;
}

/**
 * Сколько файлов читаем и проверяем одновременно.
 *
 * Два — компромисс: чтение из iCloud и проба длительности идут параллельно
 * (это и есть основное ускорение), но память iOS не переполняется двумя
 * большими FLAC сразу. Строго последовательный цикл заставлял ждать каждый
 * файл отдельно, включая таймаут пробы.
 */
const IMPORT_CONCURRENCY = 2;

export async function addFiles(
  files: File[],
  onProgress?: (progress: ImportProgress) => void,
): Promise<{ added: TrackRecord[]; rejected: ImportFailure[] }> {
  // addedAt считается от одного момента, чтобы лента сохранила порядок
  // выбора файлов, даже если параллельные рабочие закончили вразнобой.
  const base = Date.now();
  let done = 0;

  const results = await mapLimit(
    files,
    IMPORT_CONCURRENCY,
    async (file, index) => {
      const result = await importOne(file, base + index);
      done += 1;
      try {
        onProgress?.({ done, total: files.length, name: file.name });
      } catch {
        // Ошибка отрисовки прогресса не должна ломать сам импорт.
      }
      return result;
    },
  );

  const added: TrackRecord[] = [];
  const rejected: ImportFailure[] = [];
  for (const result of results) {
    if ("blob" in result) {
      added.push(result);
    } else {
      rejected.push(result);
    }
  }
  return { added, rejected };
}

async function importOne(
  file: File,
  addedAt: number,
): Promise<TrackRecord | ImportFailure> {
  if (!isMediaFile(file)) {
    return { name: file.name, reason: "не аудиофайл" };
  }
  try {
    // На iOS файл из «Файлов» — часто отложенная ссылка (iCloud-плейсхолдер):
    // blob-ссылка на сам `File` может не открываться ни в <audio>, ни в
    // Web Audio. Читаем содержимое в память и кладём копию — и в ленту,
    // и на проверку длительности. Заодно это чинит известный баг iOS:
    // `File`, переживший перезапуск IndexedDB, может стать пустым.
    const { blob, bytes } = await copyToFileBlob(file);
    diagLog("info", "импорт: файл прочитан", {
      name: file.name,
      size: blob.size,
      type: blob.type,
    });
    if (blob.size === 0) {
      // Плейсхолдер iCloud: содержимого ещё нет, проба обречена. Повтор
      // через секунду ничего не изменит — пусть пользователь откроет файл
      // в «Файлах» и импортирует снова.
      const reason =
        "пустой файл — не скачан? Откройте его в «Файлах» и импортируйте снова";
      diagLog("warn", "импорт: файл пуст", { name: file.name });
      return { name: file.name, reason };
    }
    // Длительность из заголовка не ждёт медиаэлемент: на iOS часть MP3
    // (ID3v2.4) не отдаёт метаданные до воспроизведения, и каждый такой
    // файл висел до 4-секундного таймаута.
    const fastDuration = bytes ? durationFromBytes(bytes) : null;
    const probe: ProbeResult =
      fastDuration !== null
        ? { ok: true, duration: fastDuration, deferred: false, reason: "" }
        : await probeDuration(blob);
    if (!probe.ok) {
      diagLog("warn", "импорт: формат не открылся", {
        name: file.name,
        size: blob.size,
        type: blob.type,
        reason: probe.reason,
      });
      return { name: file.name, reason: probe.reason };
    }
    const track: TrackRecord = {
      id: crypto.randomUUID(),
      name: file.name.replace(/\.[^.]+$/, ""),
      blob,
      duration: probe.duration,
      addedAt,
    };
    // Пишем каждый трек сразу: прогресс виден, а убийство приложения
    // посреди большой пачки больше не обнуляет весь импорт.
    await putTrack(track);
    diagLog("info", "импорт: трек добавлен", {
      name: file.name,
      size: blob.size,
      type: blob.type,
      duration: probe.duration,
      deferred: probe.deferred,
      durationFromHeader: fastDuration !== null,
    });
    return track;
  } catch (error) {
    const reason =
      error instanceof Error ? error.message : "не удалось прочитать файл";
    diagLog("error", "импорт: сбой файла", {
      name: file.name,
      reason,
    });
    return { name: file.name, reason };
  }
}

export async function putTrack(track: TrackRecord): Promise<void> {
  const db = await openDatabase();
  const transaction = db.transaction(STORE, "readwrite");
  transaction.objectStore(STORE).put(track);
  await transactionDone(transaction);
}

/** Выполняет задачи с ограничением параллельности, сохраняя порядок
 * результатов — иначе лента перемешается местами. */
async function mapLimit<T, R>(
  items: T[],
  limit: number,
  task: (item: T, index: number) => Promise<R>,
): Promise<R[]> {
  const results = new Array<R>(items.length);
  let next = 0;
  const workers = Array.from(
    { length: Math.max(1, Math.min(limit, items.length)) },
    async () => {
      while (true) {
        const index = next;
        next += 1;
        if (index >= items.length) {
          return;
        }
        results[index] = await task(items[index], index);
      }
    },
  );
  await Promise.all(workers);
  return results;
}

export async function removeTrack(id: string): Promise<void> {
  const db = await openDatabase();
  const transaction = db.transaction(STORE, "readwrite");
  const store = transaction.objectStore(STORE);
  // Имя читаем и пишем в журнал до удаления: журнал держит только последние
  // 80 событий, и без этой записи нельзя восстановить, что именно стирали,
  // когда лента уже изменилась.
  const get = store.get(id);
  get.onsuccess = () => {
    const track = get.result as TrackRecord | undefined;
    diagLog("info", "лента: трек удалён", {
      id,
      name: track?.name ?? "(запись не найдена)",
    });
    store.delete(id);
  };
  await transactionDone(transaction);
}

export async function clearTracks(): Promise<void> {
  const db = await openDatabase();
  const transaction = db.transaction(STORE, "readwrite");
  const store = transaction.objectStore(STORE);
  const count = store.count();
  count.onsuccess = () => {
    diagLog("info", "лента: очищена", { tracks: count.result });
    store.clear();
  };
  await transactionDone(transaction);
}

export async function updateDuration(id: string, duration: number): Promise<void> {
  const db = await openDatabase();
  await new Promise<void>((resolve, reject) => {
    const transaction = db.transaction(STORE, "readwrite");
    const store = transaction.objectStore(STORE);
    const get = store.get(id);
    get.onsuccess = () => {
      const track = get.result as TrackRecord | undefined;
      if (track) {
        store.put({ ...track, duration });
      }
    };
    transaction.oncomplete = () => resolve();
    transaction.onerror = () => reject(transaction.error);
    transaction.onabort = () => reject(transaction.error);
  });
}

export async function storageUsage(): Promise<{
  used: number;
  quota: number;
  persisted: boolean;
}> {
  if (!navigator.storage?.estimate) {
    return { used: 0, quota: 0, persisted: false };
  }
  const [estimate, persisted] = await Promise.all([
    navigator.storage.estimate(),
    navigator.storage.persisted?.() ?? Promise.resolve(false),
  ]);
  return {
    used: estimate.usage ?? 0,
    quota: estimate.quota ?? 0,
    persisted,
  };
}

/**
 * Просит у системы «постоянное» хранилище. На iOS это не гарантия, но
 * установленная на экран Домой PWA и так редко вытесняется; вызов лишь
 * снижает шанс потерять музыку при нехватке места.
 */
export async function requestPersistentStorage(): Promise<boolean> {
  if (!navigator.storage?.persist) {
    return false;
  }
  try {
    if (await navigator.storage.persisted?.()) {
      return true;
    }
    return await navigator.storage.persist();
  } catch {
    return false;
  }
}

export interface BackupTrack {
  id: string;
  name: string;
  duration: number;
  addedAt: number;
  file: string;
  type: string;
  recorded?: boolean;
}

interface BackupManifest {
  version: 1;
  createdAt: number;
  tracks: BackupTrack[];
}

const EXTENSION_BY_MIME: Record<string, string> = {
  "audio/mpeg": ".mp3",
  "audio/mp4": ".m4a",
  "audio/aac": ".aac",
  "audio/flac": ".flac",
  "audio/wav": ".wav",
  "audio/aiff": ".aiff",
  "audio/ogg": ".ogg",
  "audio/x-caf": ".caf",
};

export function extensionForMime(type: string): string {
  return EXTENSION_BY_MIME[type.split(";")[0].trim().toLowerCase()] ?? ".bin";
}

/**
 * Собирает zip-копию ленты: manifest.json + сами аудиофайлы.
 *
 * Нужна, потому что при удалении иконки с экрана «Домой» iOS может стереть
 * IndexedDB, а при нехватке места — вытеснить её. Копию можно сохранить в
 * «Файлы» и восстановить после переустановки.
 */
export async function exportLibrary(): Promise<Blob> {
  const tracks = await listTracks();
  const entries: Record<string, Uint8Array> = {};
  const manifest: BackupManifest = {
    version: 1,
    createdAt: Date.now(),
    tracks: [],
  };

  for (const track of tracks) {
    const file = `tracks/${track.id}${extensionForMime(track.blob.type)}`;
    entries[file] = new Uint8Array(await track.blob.arrayBuffer());
    manifest.tracks.push({
      id: track.id,
      name: track.name,
      duration: track.duration,
      addedAt: track.addedAt,
      file,
      type: track.blob.type || mimeFor(track.name),
      ...(track.recorded ? { recorded: true } : {}),
    });
  }
  entries["manifest.json"] = new TextEncoder().encode(
    JSON.stringify(manifest, null, 2),
  );

  const archive = await new Promise<Uint8Array>((resolve, reject) => {
    zip(entries, { level: 6 }, (error, data) => {
      if (error) {
        reject(error);
      } else {
        resolve(data);
      }
    });
  });
  return new Blob([archive.slice()], { type: "application/zip" });
}

/**
 * Восстанавливает ленту из zip-копии. Треки с уже существующими id
 * пропускаются, поэтому повторный импорт не плодит дубликаты.
 */
export async function importLibrary(
  file: Blob,
): Promise<{ added: number; skipped: number }> {
  const data = new Uint8Array(await file.arrayBuffer());
  const entries = await new Promise<Unzipped>((resolve, reject) => {
    unzip(data, (error, archive) => {
      if (error) {
        reject(error);
      } else {
        resolve(archive);
      }
    });
  });

  const manifestBytes = entries["manifest.json"];
  if (!manifestBytes) {
    throw new Error("в архиве нет manifest.json");
  }
  let manifest: BackupManifest;
  try {
    manifest = JSON.parse(
      new TextDecoder().decode(manifestBytes),
    ) as BackupManifest;
  } catch {
    throw new Error("manifest.json повреждён");
  }
  if (!manifest || !Array.isArray(manifest.tracks)) {
    throw new Error("неверный формат копии");
  }

  const existing = new Set((await listTracks()).map((track) => track.id));
  const added: TrackRecord[] = [];
  let skipped = 0;

  for (const item of manifest.tracks) {
    if (
      !item ||
      typeof item.id !== "string" ||
      typeof item.name !== "string" ||
      typeof item.file !== "string" ||
      !item.file.startsWith("tracks/") ||
      item.file.includes("..")
    ) {
      skipped += 1;
      continue;
    }
    if (existing.has(item.id)) {
      skipped += 1;
      continue;
    }
    const bytes = entries[item.file];
    if (!bytes) {
      skipped += 1;
      continue;
    }
    added.push({
      id: item.id,
      name: item.name,
      blob: new Blob([bytes.slice()], {
        type:
          typeof item.type === "string" && item.type
            ? item.type
            : mimeFor(item.name),
      }),
      duration: Number.isFinite(item.duration)
        ? Math.max(0, item.duration)
        : 0,
      addedAt: Number.isFinite(item.addedAt)
        ? item.addedAt
        : Date.now() + added.length,
      ...(item.recorded === true ? { recorded: true } : {}),
    });
  }

  if (added.length > 0) {
    const db = await openDatabase();
    const transaction = db.transaction(STORE, "readwrite");
    for (const track of added) {
      transaction.objectStore(STORE).put(track);
    }
    await transactionDone(transaction);
  }

  return { added: added.length, skipped };
}

const EXTENSIONS = new Set([
  "mp3",
  "m4a",
  "aac",
  "flac",
  "wav",
  "aif",
  "aiff",
  "alac",
  "ogg",
  "opus",
  "caf",
]);

function isMediaFile(file: File): boolean {
  if (file.type.startsWith("audio/")) {
    return true;
  }
  const extension = file.name.split(".").pop()?.toLowerCase() ?? "";
  return EXTENSIONS.has(extension);
}

const MIME_BY_EXTENSION: Record<string, string> = {
  mp3: "audio/mpeg",
  m4a: "audio/mp4",
  aac: "audio/aac",
  flac: "audio/flac",
  wav: "audio/wav",
  aif: "audio/aiff",
  aiff: "audio/aiff",
  alac: "audio/mp4",
  ogg: "audio/ogg",
  opus: "audio/ogg",
  caf: "audio/x-caf",
};

function mimeFor(name: string): string {
  const extension = name.split(".").pop()?.toLowerCase() ?? "";
  return MIME_BY_EXTENSION[extension] ?? "application/octet-stream";
}

/**
 * Полная копия содержимого файла как Blob; при сбое — исходный File.
 * Байты возвращаем отдельно, чтобы длительность можно было прочитать из
 * заголовка, пока они ещё в памяти.
 */
async function copyToFileBlob(
  file: File,
): Promise<{ blob: Blob; bytes: ArrayBuffer | null }> {
  try {
    const buffer = await file.arrayBuffer();
    const blob = new Blob([buffer], {
      type: file.type && file.type !== "application/octet-stream"
        ? file.type
        : mimeFor(file.name),
    });
    return { blob, bytes: buffer };
  } catch (error) {
    console.warn("copy file", file.name, error);
    return { blob: file, bytes: null };
  }
}

/**
 * Читаем первые байты файла, чтобы отличить «пустой/недоступный файл»
 * (iCloud-плейсхолдер, нулевой размер) от «файл есть, но формат не тот».
 * На iOS файл из «Файлов» может отдавать 0 байт, если он ещё не скачан.
 */
async function peekHeader(file: File | Blob): Promise<string> {
  try {
    const head = file.slice(0, 4);
    const buffer = await head.arrayBuffer();
    const bytes = new Uint8Array(buffer);
    if (bytes.length === 0) {
      return "пусто (0 байт — файл не скачан?)";
    }
    // MP3: ID3 или кадр 0xFF Ex; WAV: "RIFF"; M4A/MP4: "ftyp" на смещении 4.
    const hex = [...bytes].map((b) => b.toString(16).padStart(2, "0")).join(" ");
    return `${bytes.length} б: ${hex}`;
  } catch (error) {
    return `заголовок не прочитан: ${error instanceof Error ? error.message : String(error)}`;
  }
}

export interface BlobHealth {
  ok: boolean;
  /** Человекочитаемая причина, если `ok === false`. */
  reason: string;
  /** Первые байты в hex — для журнала. */
  header: string;
}

/** Проверка идёт на старте приложения, поэтому не должна зависать. */
const HEAD_TIMEOUT_MS = 2000;

function readHead(blob: Blob): Promise<ArrayBuffer> {
  return new Promise((resolve, reject) => {
    const timer = globalThis.setTimeout(
      () => reject(new Error("чтение зависло")),
      HEAD_TIMEOUT_MS,
    );
    blob
      .slice(0, 16)
      .arrayBuffer()
      .then(
        (buffer) => {
          globalThis.clearTimeout(timer);
          resolve(buffer);
        },
        (error: unknown) => {
          globalThis.clearTimeout(timer);
          reject(error);
        },
      );
  });
}

/**
 * Проверяет, что содержимое трека действительно читается.
 *
 * Ошибка `MEDIA_ERR_SRC_NOT_SUPPORTED` (код 4) на iOS одинаково означает и
 * «кодек не поддерживается», и «blob из IndexedDB потерял данные». Размер
 * такой blob может остаться прежним, поэтому одной проверки `size` мало:
 * читаем первые байты. Пустой ответ, короткое чтение или нули — это потеря
 * содержимого, а не формат.
 */
export async function inspectAudioBlob(blob: Blob): Promise<BlobHealth> {
  if (blob.size === 0) {
    return { ok: false, reason: "пуст — содержимое потеряно", header: "" };
  }
  let head: Uint8Array;
  try {
    head = new Uint8Array(await readHead(blob));
  } catch (error) {
    return {
      ok: false,
      reason: "содержимое не читается",
      header: error instanceof Error ? error.message : String(error),
    };
  }
  const header = describeHeader(head);
  if (head.length < Math.min(16, blob.size)) {
    return {
      ok: false,
      reason: `обрезан (${head.length} из ${blob.size} байт)`,
      header,
    };
  }
  if (head.every((byte) => byte === 0)) {
    return { ok: false, reason: "содержимое затёрто (нули)", header };
  }
  return { ok: true, reason: "", header };
}

function describeHeader(bytes: Uint8Array): string {
  const hex = [...bytes]
    .map((byte) => byte.toString(16).padStart(2, "0"))
    .join(" ");
  let ascii = "";
  for (const byte of bytes) {
    ascii += byte >= 0x20 && byte <= 0x7e ? String.fromCharCode(byte) : ".";
  }
  return `${hex} (${ascii})`;
}

/**
 * Столько ждём метаданные при импорте. Локальный Blob уже прочитан в память,
 * поэтому загрузки тут нет: 4 секунд с запасом хватает, а прежние 10 секунд
 * на каждый файл превращали импорт пачки в минуты. Если метаданные так и не
 * пришли, файл всё равно принимается с duration=0 (`deferred`) — это
 * известное поведение iOS с частью MP3.
 */
const PROBE_TIMEOUT_MS = 4000;

/**
 * Длительность файла. `null` — Safari не смогла открыть формат: такой файл
 * в плейлист не берём, иначе он молча стоял бы в ленте.
 */
interface ProbeResult {
  ok: boolean;
  /** 0 — длительность неизвестна; уточнится при первом воспроизведении. */
  duration: number;
  deferred: boolean;
  reason: string;
}

/**
 * Длительность файла. На iOS Safari метаданные части MP3 (заметно — с
 * тегами ID3v2.4) не приходят вообще, пока трек не начнёт играть: ни
 * `loadedmetadata`, ни `error` не срабатывают. Такой файл не отбрасываем —
 * берём в ленту с duration=0 (`deferred`), а реальную длительность приложение
 * поправит при первом воспроизведении (`updateDuration`). Отказываем только
 * когда медиаэлемент прямо сообщил об ошибке формата.
 *
 * Одна повторная проба: на iOS сбой может быть не связан с форматом — системе
 * не хватило памяти, и медиаэлемент сдался. Вторая попытка через паузу обычно
 * проходит. Таймаут метаданных не повторяем: это не ошибка, файл уже принят
 * как `deferred`, и вторая попытка лишь удвоила бы ожидание.
 */
function probeDuration(file: File | Blob): Promise<ProbeResult> {
  return probeOnce(file).then(async (first) => {
    if (first.ok || first.deferred) {
      return first;
    }
    diagLog("warn", "проба: первая попытка не удалась", {
      size: file.size,
      type: file.type,
      reason: first.reason,
    });
    await new Promise((resolve) => window.setTimeout(resolve, 1200));
    const retry = await probeOnce(file);
    if (retry.ok) {
      return { ...retry, reason: `первая попытка не удалась: ${first.reason}` };
    }
    return retry;
  });
}

function probeOnce(file: File | Blob): Promise<ProbeResult> {
  return new Promise((resolve) => {
    const url = URL.createObjectURL(file);
    const audio = new Audio();
    let settled = false;
    const finish = (result: ProbeResult) => {
      if (settled) {
        return;
      }
      settled = true;
      window.clearTimeout(timer);
      audio.removeAttribute("src");
      audio.load();
      URL.revokeObjectURL(url);
      if (!result.ok) {
        console.warn("probe failed", {
          reason: result.reason,
          blobType: file.type,
          size: file.size,
        });
      }
      resolve(result);
    };
    const knownDuration = (): number => {
      const value = audio.duration;
      return Number.isFinite(value) && value > 0 ? value : 0;
    };
    const timer = window.setTimeout(() => {
      void peekHeader(file).then((header) =>
        finish({
          ok: true,
          duration: 0,
          deferred: true,
          reason: `метаданные не пришли (${header})`,
        }),
      );
    }, PROBE_TIMEOUT_MS);
    // Только метаданные: для проверки длительности не нужно тянуть и
    // декодировать весь трек, иначе импорт большой пачки упирается в память.
    audio.preload = "metadata";
    audio.addEventListener("loadedmetadata", () => {
      const duration = knownDuration();
      if (duration > 0) {
        finish({ ok: true, duration, deferred: false, reason: "" });
      }
    });
    audio.addEventListener("durationchange", () => {
      const duration = knownDuration();
      if (duration > 0) {
        finish({ ok: true, duration, deferred: false, reason: "" });
      }
    });
    audio.addEventListener("error", () => {
      const code = audio.error?.code ?? 0;
      const names: Record<number, string> = {
        1: "MEDIA_ERR_ABORTED",
        2: "MEDIA_ERR_NETWORK",
        3: "MEDIA_ERR_DECODE",
        4: "MEDIA_ERR_SRC_NOT_SUPPORTED",
      };
      void peekHeader(file).then((header) =>
        finish({
          ok: false,
          duration: 0,
          deferred: false,
          reason: `формат не открылся: code=${code} (${names[code] ?? "?"}); ${header}`,
        }),
      );
    });
    audio.src = url;
  });
}
