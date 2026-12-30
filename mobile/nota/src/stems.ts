//! Нейросетевое разделение трека на вокал и инструментал в PWA.
//!
//! Модель UVR MDX-Net `UVR-MDX-NET-Voc_FT.onnx` (66,8 МБ, MIT; собирается
//! из исходника без имени размерности батча — см. `model-shape.ts`) и ONNX
//! Runtime Web загружаются один раз, проверяются по SHA-256 и кэшируются в
//! Cache Storage; дальше разделение идёт на телефоне офлайн в Worker'е.
//! Инференс выполняется через нативный WebGPU EP (JSPI-сборка), если браузер
//! его поддерживает; иначе остаётся медленный запасной путь на обычном WASM
//! без Asyncify. JSEP-сборка не используется: на WebKit/iOS её OMG JIT
//! раздувает память и убивает вкладку. Первый запуск скачивает модель и
//! рантайм, последующие треки модель уже не тянут.
//!
//! Сам DSP-пайплайн (STFT → модель → iSTFT) и демукс живут в
//! `stem-core.ts`, инференс — в `stem-worker.ts`, а здесь — загрузка/кэш
//! модели, связь с Worker и сборка WAV.

import {
  STEM_MODEL_BYTES,
  STEM_MODEL_FILE,
  STEM_MODEL_SHA256,
  STEM_SAMPLE_RATE,
  StemCancelledError,
  separateTrack,
  validateStereoSource,
  type StemChunkProcessor,
  type StemPair,
  type StemProcessHooks,
  type StemRenderHooks,
  type StereoAudioSource,
} from "./stem-core";

export {
  STEM_CHUNK_SIZE,
  STEM_COMPENSATE,
  STEM_FFT_SIZE,
  STEM_FRAMES,
  STEM_FREQ_BINS,
  STEM_GEN_SIZE,
  STEM_HOP_SIZE,
  STEM_MAX_SECONDS,
  STEM_MODEL_BYTES,
  STEM_MODEL_FILE,
  STEM_MODEL_SHA256,
  STEM_OVERLAP,
  STEM_SAMPLE_RATE,
  STEM_STEP,
  STEM_TRIM,
  StemCancelledError,
  separateChunk,
  separateTrack,
  stemExportBaseName,
  validateStereoSource,
} from "./stem-core";
export type {
  StemChunkHooks,
  StemChunkProcessor,
  StemInference,
  StemPair,
  StemPcmSink,
  StemProcessHooks,
  StemRenderHooks,
  StemStage,
  StereoAudioSource,
} from "./stem-core";

/** Версия `onnxruntime-web`; должна совпадать с package.json и Vite-плагином. */
export const STEM_ORT_VERSION = "1.31.1";
const STEM_ORT_DIR = `ort-${STEM_ORT_VERSION}`;

/**
 * Общий с service worker постоянный Cache Storage для модели и WASM.
 * Версия поднята до v3: в v2 лежала исходная модель с именованной
 * размерностью батча, а с v3 — преобразованная (меньше пик GPU-памяти).
 */
export const STEM_MODEL_CACHE = "nota203-neural-v3";

/** Доля общего прогресса, отведённая загрузке/проверке модели. */
const MODEL_SHARE = 0.15;
const PROGRESS_STEP = 0.005;

interface CacheLike {
  match(request: RequestInfo | URL): Promise<Response | undefined>;
  put(request: RequestInfo | URL, response: Response): Promise<void>;
  delete(request: RequestInfo | URL): Promise<boolean>;
}

function resolveAsset(path: string): string {
  return new URL(path, document.baseURI).href;
}

function modelUrl(): string {
  return resolveAsset(
    `models/${STEM_MODEL_FILE}?v=${STEM_MODEL_SHA256.slice(0, 8)}`,
  );
}

async function sha256Hex(bytes: Uint8Array): Promise<string | null> {
  const subtle = globalThis.crypto?.subtle;
  if (!subtle) {
    // На несекьюрном http (кроме localhost) WebCrypto недоступен; размер
    // файла всё равно проверяем, а о пропуске хэша предупреждаем в консоли.
    console.warn("stems: WebCrypto недоступен, SHA-256 модели не проверен");
    return null;
  }
  const digest = await subtle.digest("SHA-256", bytes as unknown as BufferSource);
  return Array.from(new Uint8Array(digest), (byte) =>
    byte.toString(16).padStart(2, "0"),
  ).join("");
}

async function verifyModel(bytes: Uint8Array): Promise<boolean> {
  if (bytes.byteLength !== STEM_MODEL_BYTES) {
    return false;
  }
  const hash = await sha256Hex(bytes);
  return hash === null || hash === STEM_MODEL_SHA256;
}

async function openNeuralCache(): Promise<CacheLike | null> {
  if (typeof caches === "undefined") {
    return null;
  }
  try {
    return (await caches.open(STEM_MODEL_CACHE)) as unknown as CacheLike;
  } catch (error) {
    console.warn("stems: Cache Storage недоступен", error);
    return null;
  }
}

async function readCachedModel(url: string): Promise<Uint8Array | null> {
  const cache = await openNeuralCache();
  if (!cache) {
    return null;
  }
  try {
    const response = await cache.match(url);
    if (!response) {
      return null;
    }
    const bytes = new Uint8Array(await response.arrayBuffer());
    if (await verifyModel(bytes)) {
      return bytes;
    }
    await cache.delete(url);
    console.warn("stems: кэш модели повреждён, скачиваю заново");
  } catch (error) {
    console.warn("stems: не удалось прочитать модель из кэша", error);
  }
  return null;
}

async function writeCachedModel(url: string, bytes: Uint8Array): Promise<void> {
  const cache = await openNeuralCache();
  if (!cache) {
    return;
  }
  try {
    const copy = bytes.slice();
    const response = new Response(copy as unknown as BodyInit, {
      headers: {
        "content-type": "application/octet-stream",
        "content-length": String(copy.byteLength),
      },
    });
    await cache.put(url, response);
  } catch (error) {
    // Квота или приватный режим: разделение всё равно уже работает,
    // просто в следующий раз модель скачается снова.
    console.warn("stems: не удалось сохранить модель в кэш", error);
  }
}

async function downloadModel(
  url: string,
  hooks: StemRenderHooks,
): Promise<Uint8Array> {
  const controller = new AbortController();
  let cancelled = false;
  const cancelTimer = hooks.isCancelled
    ? setInterval(() => {
        if (!cancelled && hooks.isCancelled?.()) {
          cancelled = true;
          controller.abort();
        }
      }, 120)
    : null;
  const checkCancelled = (): void => {
    if (cancelled || hooks.isCancelled?.()) {
      cancelled = true;
      controller.abort();
      throw new StemCancelledError();
    }
  };
  const report = (fraction: number): void => {
    hooks.onProgress?.(fraction * MODEL_SHARE, "model", fraction);
  };

  try {
    checkCancelled();
    report(0);
    let response: Response;
    try {
      response = await fetch(url, { signal: controller.signal });
    } catch (error) {
      if (cancelled || hooks.isCancelled?.()) {
        throw new StemCancelledError();
      }
      throw new Error(
        "не удалось скачать модель разделения — проверьте интернет",
        { cause: error },
      );
    }
    checkCancelled();
    if (!response.ok) {
      throw new Error(`не удалось скачать модель (HTTP ${response.status})`);
    }
    const declared = Number(response.headers.get("content-length"));
    const total =
      Number.isFinite(declared) && declared > 0 ? declared : STEM_MODEL_BYTES;
    const preallocate =
      Number.isFinite(declared) && declared === STEM_MODEL_BYTES;
    const chunks: Uint8Array[] = [];
    let target = preallocate ? new Uint8Array(STEM_MODEL_BYTES) : null;
    let loaded = 0;
    let lastReport = -1;
    const body = response.body;
    if (!body) {
      const bytes = new Uint8Array(await response.arrayBuffer());
      checkCancelled();
      if (bytes.byteLength !== STEM_MODEL_BYTES) {
        throw new Error("файл модели разделения неполный");
      }
      report(1);
      return bytes;
    }
    const reader = body.getReader();
    try {
      while (true) {
        const { done, value } = await reader.read();
        if (done) {
          break;
        }
        checkCancelled();
        if (!value || value.length === 0) {
          continue;
        }
        if (target) {
          if (loaded + value.length > target.length) {
            throw new Error("файл модели разделения больше ожидаемого");
          }
          target.set(value, loaded);
        } else {
          chunks.push(value);
        }
        loaded += value.length;
        const fraction = Math.min(1, loaded / total);
        if (fraction - lastReport >= PROGRESS_STEP || fraction >= 1) {
          lastReport = fraction;
          report(fraction);
        }
      }
    } catch (error) {
      try {
        await reader.cancel();
      } catch {
        // поток уже закрыт
      }
      if (cancelled || hooks.isCancelled?.()) {
        throw new StemCancelledError();
      }
      throw error;
    }
    checkCancelled();
    if (!target) {
      if (loaded !== STEM_MODEL_BYTES) {
        throw new Error("файл модели разделения неполный");
      }
      target = new Uint8Array(STEM_MODEL_BYTES);
      let offset = 0;
      for (const chunk of chunks) {
        target.set(chunk, offset);
        offset += chunk.length;
      }
    } else if (loaded !== target.length) {
      if (loaded < target.length) {
        throw new Error("файл модели разделения неполный");
      }
      throw new Error("файл модели разделения больше ожидаемого");
    }
    report(1);
    return target;
  } finally {
    if (cancelTimer !== null) {
      clearInterval(cancelTimer);
    }
  }
}

let cachedModelBytes: Uint8Array | null = null;

async function loadModelBytes(hooks: StemRenderHooks): Promise<Uint8Array> {
  if (cachedModelBytes) {
    hooks.onProgress?.(MODEL_SHARE, "model", 1);
    return cachedModelBytes;
  }
  const url = modelUrl();
  let bytes = await readCachedModel(url);
  if (!bytes) {
    bytes = await downloadModel(url, hooks);
    if (hooks.isCancelled?.()) {
      throw new StemCancelledError();
    }
    if (bytes.byteLength !== STEM_MODEL_BYTES) {
      throw new Error("файл модели разделения неполный");
    }
    const hash = await sha256Hex(bytes);
    if (hash !== null && hash !== STEM_MODEL_SHA256) {
      throw new Error(
        "файл модели разделения повреждён — не совпала контрольная сумма",
      );
    }
    await writeCachedModel(url, bytes);
    if (hooks.isCancelled?.()) {
      throw new StemCancelledError();
    }
  }
  cachedModelBytes = bytes;
  hooks.onProgress?.(MODEL_SHARE, "model", 1);
  return bytes;
}

// ── Worker с ONNX Runtime ────────────────────────────────────────────────

interface PendingChunk {
  resolve(value: { left: Float32Array; right: Float32Array }): void;
  reject(error: unknown): void;
  onProgress?: (fraction: number) => void;
}

type WorkerReply =
  | { type: "ready"; backend?: string; runtime?: string }
  | { type: "init-error"; message: string }
  | { type: "chunk-progress"; id: number; fraction: number }
  | {
      type: "chunk-done";
      id: number;
      left: Float32Array;
      right: Float32Array;
    }
  | { type: "chunk-error"; id: number; message: string }
  | { type: "chunk-cancelled"; id: number };

let stemWorker: Worker | null = null;
let workerReady = false;
let workerBackend: string | null = null;
let workerRuntime: string | null = null;
let workerInitPromise: Promise<void> | null = null;
let initSettled: { resolve: () => void; reject: (error: unknown) => void } | null =
  null;
let nextRequestId = 1;
const pendingChunks = new Map<number, PendingChunk>();

function terminateWorker(error: unknown): void {
  const active = stemWorker;
  stemWorker = null;
  workerReady = false;
  workerBackend = null;
  workerRuntime = null;
  workerInitPromise = null;
  const settle = initSettled;
  initSettled = null;
  if (active) {
    active.onmessage = null;
    active.onerror = null;
    active.terminate();
  }
  const pending = [...pendingChunks.values()];
  pendingChunks.clear();
  for (const item of pending) {
    item.reject(error);
  }
  settle?.reject(error);
}

function handleWorkerMessage(event: MessageEvent): void {
  const message = event.data as WorkerReply;
  if (!message || typeof message !== "object") {
    return;
  }
  if (message.type === "ready") {
    workerReady = true;
    workerBackend = message.backend ?? null;
    workerRuntime = message.runtime ?? null;
    if (message.backend && message.backend !== "webgpu") {
      console.warn(
        "stems: WebGPU недоступен, разделение идёт на медленном WASM",
      );
    }
    const settle = initSettled;
    initSettled = null;
    settle?.resolve();
    return;
  }
  if (message.type === "init-error") {
    terminateWorker(
      new Error(`не удалось загрузить модель разделения: ${message.message}`),
    );
    return;
  }
  const pending = pendingChunks.get(message.id);
  if (!pending) {
    return;
  }
  if (message.type === "chunk-progress") {
    pending.onProgress?.(message.fraction);
    return;
  }
  if (message.type === "chunk-done") {
    pendingChunks.delete(message.id);
    pending.resolve({ left: message.left, right: message.right });
    return;
  }
  if (message.type === "chunk-cancelled") {
    pendingChunks.delete(message.id);
    pending.reject(new StemCancelledError());
    return;
  }
  if (message.type === "chunk-error") {
    pendingChunks.delete(message.id);
    pending.reject(new Error(message.message || "ошибка нейросети"));
  }
}

function waitWithCancel(
  promise: Promise<void>,
  isCancelled: (() => boolean) | undefined,
  onCancel: () => void,
): Promise<void> {
  if (!isCancelled) {
    return promise;
  }
  return new Promise<void>((resolve, reject) => {
    let done = false;
    const timer = setInterval(() => {
      if (!done && isCancelled()) {
        done = true;
        clearInterval(timer);
        reject(new StemCancelledError());
        onCancel();
      }
    }, 100);
    const finish = (fn: () => void): void => {
      if (done) {
        return;
      }
      done = true;
      clearInterval(timer);
      fn();
    };
    promise.then(
      () => finish(resolve),
      (error) => finish(() => reject(error)),
    );
  });
}

async function ensureNeuralWorker(
  model: Uint8Array,
  hooks: StemRenderHooks,
): Promise<Worker> {
  if (stemWorker && workerReady) {
    return stemWorker;
  }
  if (!workerInitPromise) {
    let worker: Worker;
    try {
      worker = new Worker(new URL("./stem-worker.ts", import.meta.url), {
        type: "module",
        name: "nota-stems",
      });
    } catch (error) {
      throw new Error("не удалось запустить поток разделения стемов", {
        cause: error,
      });
    }
    stemWorker = worker;
    workerReady = false;
    workerInitPromise = new Promise<void>((resolve, reject) => {
      initSettled = { resolve, reject };
    });
    worker.onmessage = (event) => handleWorkerMessage(event);
    worker.onerror = (event) => {
      terminateWorker(
        new Error(
          `не удалось запустить нейросеть: ${event.message || "ошибка ONNX Runtime"}`,
        ),
      );
    };
    // Файлы рантайма (JSPI+WebGPU и обычный WASM) лежат в
    // dist/ort-<версия>/. `wasmBase` — абсолютный URL этой папки.
    const wasmBase = resolveAsset(`${STEM_ORT_DIR}/`);
    // Модель копируется в Worker структурным клонированием (без transfer):
    // байты остаются в основном потоке, чтобы после отмены не скачивать
    // модель заново.
    worker.postMessage({ type: "init", model, wasmBase });
  }
  const initPromise = workerInitPromise;
  await waitWithCancel(initPromise, hooks.isCancelled, () => {
    terminateWorker(new StemCancelledError());
  });
  if (!stemWorker) {
    throw new Error("поток разделения стемов остановлен");
  }
  return stemWorker;
}

function createWorkerProcessor(
  hooks: StemRenderHooks,
  worker: Worker,
): StemChunkProcessor {
  return (left, right, chunkHooks) => {
    const cancelled = (): boolean =>
      hooks.isCancelled?.() === true || chunkHooks?.isCancelled?.() === true;
    if (cancelled()) {
      return Promise.reject(new StemCancelledError());
    }
    const id = nextRequestId;
    nextRequestId += 1;
    const leftCopy = new Float32Array(left);
    const rightCopy = new Float32Array(right);
    return new Promise((resolve, reject) => {
      let timer: ReturnType<typeof setInterval> | null = null;
      const cleanup = (): void => {
        if (timer !== null) {
          clearInterval(timer);
          timer = null;
        }
      };
      const entry: PendingChunk = {
        resolve: (value) => {
          cleanup();
          resolve(value);
        },
        reject: (error) => {
          cleanup();
          reject(error);
        },
        onProgress: (fraction) => chunkHooks?.onProgress?.(fraction),
      };
      pendingChunks.set(id, entry);
      timer = setInterval(() => {
        if (cancelled() && pendingChunks.has(id)) {
          // Инференс в WASM не умеет прерываться изнутри: останавливаем
          // Worker целиком, а сессию при следующем запуске поднимем заново
          // из уже проверенных байтов модели.
          terminateWorker(new StemCancelledError());
        }
      }, 120);
      try {
        worker.postMessage(
          { type: "chunk", id, left: leftCopy, right: rightCopy },
          [leftCopy.buffer, rightCopy.buffer],
        );
      } catch (error) {
        pendingChunks.delete(id);
        entry.reject(error);
      }
    });
  };
}

// ── Сборка WAV и публичный API ───────────────────────────────────────────

function encodeWavPcm16(
  parts: Blob[],
  dataBytes: number,
  sampleRate: number,
): Blob {
  const header = new DataView(new ArrayBuffer(44));
  const text = (offset: number, value: string) => {
    for (let index = 0; index < value.length; index += 1) {
      header.setUint8(offset + index, value.charCodeAt(index));
    }
  };
  text(0, "RIFF");
  header.setUint32(4, Math.min(0xffff_ffff, 36 + dataBytes), true);
  text(8, "WAVE");
  text(12, "fmt ");
  header.setUint32(16, 16, true);
  header.setUint16(20, 1, true);
  header.setUint16(22, 2, true);
  header.setUint32(24, sampleRate, true);
  header.setUint32(28, sampleRate * 4, true);
  header.setUint16(32, 4, true);
  header.setUint16(34, 16, true);
  text(36, "data");
  header.setUint32(40, Math.min(0xffff_ffff, dataBytes), true);
  return new Blob([header.buffer, ...parts], { type: "audio/wav" });
}

/**
 * Разделяет буфер готовым процессором кусков и собирает два WAV (PCM16).
 * Вынесено из `renderStems`, чтобы тесты могли подставить простой
 * процессор без Worker, ONNX Runtime и настоящей модели.
 */
export async function renderStemsWith(
  source: StereoAudioSource,
  processor: StemChunkProcessor,
  hooks: StemProcessHooks = {},
): Promise<StemPair> {
  const vocalsParts: Blob[] = [];
  const instrumentalParts: Blob[] = [];
  let dataBytes = 0;
  const result = await separateTrack(source, processor, {
    onProgress: hooks.onProgress,
    isCancelled: hooks.isCancelled,
    onPcm: (vocals, instrumental, frames) => {
      if (frames <= 0) {
        return;
      }
      const bytes = frames * 2 * Int16Array.BYTES_PER_ELEMENT;
      dataBytes += bytes;
      vocalsParts.push(
        new Blob([
          new Uint8Array(
            vocals.buffer as ArrayBuffer,
            vocals.byteOffset,
            bytes,
          ),
        ]),
      );
      instrumentalParts.push(
        new Blob([
          new Uint8Array(
            instrumental.buffer as ArrayBuffer,
            instrumental.byteOffset,
            bytes,
          ),
        ]),
      );
    },
  });
  return {
    vocals: encodeWavPcm16(vocalsParts, dataBytes, STEM_SAMPLE_RATE),
    instrumental: encodeWavPcm16(
      instrumentalParts,
      dataBytes,
      STEM_SAMPLE_RATE,
    ),
    duration: result.duration,
  };
}

/**
 * Разделяет стерео-буфер на два WAV (PCM16, 44,1 кГц): вокал и инструментал.
 * Модель и рантайм грузятся один раз и работают офлайн из кэша.
 */
export async function renderStems(
  source: StereoAudioSource,
  hooks: StemRenderHooks = {},
): Promise<StemPair> {
  validateStereoSource(source);
  if (hooks.isCancelled?.()) {
    throw new StemCancelledError();
  }
  const readyNow =
    cachedModelBytes !== null && stemWorker !== null && workerReady;
  let base = 0;
  let worker: Worker;
  if (readyNow) {
    worker = stemWorker!;
    if (workerBackend) {
      hooks.onBackend?.(workerBackend, workerRuntime ?? undefined);
    }
    hooks.onProgress?.(0, "separate", 0);
  } else {
    const needsDownload = cachedModelBytes === null;
    base = needsDownload ? MODEL_SHARE : 0;
    let bytes: Uint8Array;
    if (needsDownload) {
      hooks.onProgress?.(0, "model", 0);
      bytes = await loadModelBytes(hooks);
    } else {
      bytes = cachedModelBytes!;
    }
    if (hooks.isCancelled?.()) {
      throw new StemCancelledError();
    }
    if (typeof Worker === "undefined") {
      throw new Error(
        "браузер не поддерживает Worker — нейросетевое разделение недоступно",
      );
    }
    hooks.onProgress?.(base, "init", 0);
    worker = await ensureNeuralWorker(bytes, hooks);
    if (workerBackend) {
      hooks.onBackend?.(workerBackend, workerRuntime ?? undefined);
    }
    hooks.onProgress?.(base, "separate", 0);
  }
  const processor = createWorkerProcessor(hooks, worker);
  return renderStemsWith(source, processor, {
    onProgress: (fraction) => {
      hooks.onProgress?.(base + fraction * (1 - base), "separate", fraction);
    },
    isCancelled: hooks.isCancelled,
  });
}
