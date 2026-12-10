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

export async function addFiles(
  files: File[],
): Promise<{ added: TrackRecord[]; rejected: string[] }> {
  const added: TrackRecord[] = [];
  const rejected: string[] = [];
  for (const file of files) {
    if (!isMediaFile(file)) {
      rejected.push(file.name);
      continue;
    }
    const duration = await probeDuration(file);
    if (duration === null) {
      rejected.push(file.name);
      continue;
    }
    added.push({
      id: crypto.randomUUID(),
      name: file.name.replace(/\.[^.]+$/, ""),
      blob: file,
      duration,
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

/**
 * Длительность файла. `null` — Safari не смогла открыть формат: такой файл
 * в плейлист не берём, иначе он молча стоял бы в ленте.
 */
function probeDuration(file: File): Promise<number | null> {
  return new Promise((resolve) => {
    const url = URL.createObjectURL(file);
    const audio = new Audio();
    let settled = false;
    const finish = (value: number | null) => {
      if (settled) {
        return;
      }
      settled = true;
      audio.removeAttribute("src");
      audio.load();
      URL.revokeObjectURL(url);
      resolve(value);
    };
    const timer = window.setTimeout(() => finish(null), 15_000);
    audio.preload = "metadata";
    audio.addEventListener(
      "loadedmetadata",
      () => {
        window.clearTimeout(timer);
        const duration = audio.duration;
        finish(Number.isFinite(duration) && duration > 0 ? duration : null);
      },
      { once: true },
    );
    audio.addEventListener(
      "error",
      () => {
        window.clearTimeout(timer);
        finish(null);
      },
      { once: true },
    );
    audio.src = url;
  });
}
