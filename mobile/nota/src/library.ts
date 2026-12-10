//! Лента: импорт музыки в IndexedDB.
//!
//! iOS не отдаёт приложениям файлы из «Музыки» (там DRM), поэтому треки
//! попадают в приложение через системный выбор файлов: «Файлы», iCloud Drive,
//! AirDrop с компьютера или «Общий доступ» из другого приложения.

export interface TrackRecord {
  id: string;
  name: string;
  blob: Blob;
  duration: number;
  addedAt: number;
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

export interface ImportFailure {
  name: string;
  reason: string;
}

export async function addFiles(
  files: File[],
): Promise<{ added: TrackRecord[]; rejected: ImportFailure[] }> {
  const added: TrackRecord[] = [];
  const rejected: ImportFailure[] = [];
  for (const file of files) {
    if (!isMediaFile(file)) {
      rejected.push({ name: file.name, reason: "не аудиофайл" });
      continue;
    }
    // На iOS файл из «Файлов» — часто отложенная ссылка (iCloud-плейсхолдер):
    // blob-ссылка на сам `File` может не открываться ни в <audio>, ни в
    // Web Audio. Читаем содержимое в память и кладём копию — и в ленту,
    // и на проверку длительности. Заодно это чинит известный баг iOS:
    // `File`, переживший перезапуск IndexedDB, может стать пустым.
    const blob = await copyToFileBlob(file);
    const probe = await probeDuration(blob);
    if (!probe.ok) {
      rejected.push({ name: file.name, reason: probe.reason });
      continue;
    }
    added.push({
      id: crypto.randomUUID(),
      name: file.name.replace(/\.[^.]+$/, ""),
      blob,
      duration: probe.duration,
      addedAt: Date.now() + added.length,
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
  return { added, rejected };
}

export async function removeTrack(id: string): Promise<void> {
  const db = await openDatabase();
  const transaction = db.transaction(STORE, "readwrite");
  transaction.objectStore(STORE).delete(id);
  await transactionDone(transaction);
}

export async function clearTracks(): Promise<void> {
  const db = await openDatabase();
  const transaction = db.transaction(STORE, "readwrite");
  transaction.objectStore(STORE).clear();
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

export async function storageUsage(): Promise<{ used: number; quota: number }> {
  if (!navigator.storage?.estimate) {
    return { used: 0, quota: 0 };
  }
  const estimate = await navigator.storage.estimate();
  return { used: estimate.usage ?? 0, quota: estimate.quota ?? 0 };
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

/** Полная копия содержимого файла как Blob; при сбое — исходный File. */
async function copyToFileBlob(file: File): Promise<Blob> {
  try {
    const buffer = await file.arrayBuffer();
    return new Blob([buffer], {
      type: file.type && file.type !== "application/octet-stream"
        ? file.type
        : mimeFor(file.name),
    });
  } catch (error) {
    console.warn("copy file", file.name, error);
    return file;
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
 */
function probeDuration(file: File | Blob): Promise<ProbeResult> {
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
    }, 10_000);
    audio.preload = "auto";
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
