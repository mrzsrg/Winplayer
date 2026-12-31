//! Worker нейросетевого разделения стемов.
//!
//! Внутри — ONNX Runtime Web и модель UVR MDX-Net
//! `UVR-MDX-NET-Voc_FT.onnx`. Поток UI не блокируется: STFT, инференс и
//! iSTFT идут здесь, а готовый вокал куска возвращается в основной поток,
//! где склеивается и превращается в WAV.
//!
//! Рантайм выбирается по возможностям браузера:
//! - `onnxruntime-web/jspi` (нативный WebGPU EP): основной путь для Safari
//!   27+/iOS 27+, Chrome/Edge 137+ и Firefox 153+, где есть JSPI и WebGPU.
//!   Сборка использует JSPI (стек-переключение движка) вместо Asyncify,
//!   поэтому в wasm нет гигантских инструментированных функций. На них
//!   оптимизирующий компилятор WebKit (OMG JIT) раздувает память до
//!   нескольких гигабайт и iOS убивает вкладку/ PWA (issues #26827, #33516);
//!   JSPI-сборка этим не страдает.
//! - `onnxruntime-web/wasm` (обычный WASM без Asyncify и JSEP): запасной
//!   путь, если JSPI нет или WebGPU не завёлся.
//!
//! Многопоточность WASM выключена: для SharedArrayBuffer нужны COOP/COEP-
//! заголовки (GitHub Pages их не задаёт, их добавляет service worker), но
//! изолированный контекст + pthread-сборка ORT жёстко роняют Worker ещё и
//! в однопоточном режиме, а проверить путь на iOS Safari нельзя. Поэтому
//! инференс всегда однопоточный; механизм потоков (maxThreads, фолбэки)
//! оставлен в коде на будущее.
//!
//! Путь к файлам рантайма передаёт основной поток, потому что сайт живёт в
//! подпапке GitHub Pages.

import {
  STEM_CHUNK_SIZE,
  STEM_FRAMES,
  STEM_FREQ_BINS,
  StemCancelledError,
  separateChunk,
  type StemInference,
} from "./stem-core";
import { dspInfer } from "./dsp-stems";

type OrtModule = typeof import("onnxruntime-web/jspi");
type OrtSession = Awaited<
  ReturnType<OrtModule["InferenceSession"]["create"]>
>;
type OrtRuntime = "jspi" | "wasm";

type IncomingMessage =
  /** Лёгкая сборка (GitHub): модель не передаётся, «модель» — маска из
   * `dsp-stems`, ONNX Runtime не загружается вовсе. */
  | { type: "init"; lite: true }
  | {
      type: "init";
      model: Uint8Array;
      wasmBase: string;
      /** Безопасный режим: сразу CPU-WASM, без пробы WebGPU. */
      forceCpu?: boolean;
      /**
       * Потолок потоков WASM (главный поток считает его по ядрам и флагам
       * безопасного режима). Worker срезает его по crossOriginIsolated.
       */
      maxThreads?: number;
    }
  | {
      type: "chunk";
      id: number;
      left: Float32Array;
      right: Float32Array;
    };

interface WorkerScope {
  postMessage(message: unknown, transfer?: Transferable[]): void;
  onmessage: ((event: MessageEvent) => void) | null;
}

interface InitResult {
  backend: "webgpu" | "wasm";
  runtime: OrtRuntime;
  /** Сколько потоков WASM реально работает (1 — однопоточно). */
  threads: number;
}

const scope = self as unknown as WorkerScope;

// Непойманные ошибки и unhandled rejection внутри Worker'а до main потока
// не видны (worker.onerror приходит с пустым сообщением). Пересылаем
// подробности, чтобы причина попала в журнал диагностики.
const errorBridge = self as unknown as {
  addEventListener(type: string, listener: (event: ErrorEvent) => void): void;
};
for (const type of ["error", "unhandledrejection"] as const) {
  errorBridge.addEventListener(type, (event) => {
    const e = event as unknown as {
      error?: unknown;
      reason?: unknown;
      message?: string;
    };
    const reason = e.error ?? e.reason ?? e.message;
    scope.postMessage({
      type: "worker-error",
      message:
        reason instanceof Error
          ? reason.message
          : String(reason || "неизвестная ошибка worker'а"),
      stack: reason instanceof Error ? reason.stack : undefined,
    });
  });
}

let ort: OrtModule | null = null;
let session: OrtSession | null = null;
let inputName = "input";
let outputName = "output";

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/**
 * Многопоточный WASM работает только в crossOriginIsolated-документе
 * (нужен SharedArrayBuffer → COOP/COEP-заголовки). Сейчас service worker
 * их не добавляет (изолированный контекст ронял ORT-воркер), поэтому
 * изоляции нет и поток всегда один. Запасной путь на случай включения.
 */
function effectiveThreads(requested: number): number {
  if (!Number.isFinite(requested) || requested <= 1) {
    return 1;
  }
  const isolated =
    typeof self !== "undefined" &&
    (self as unknown as { crossOriginIsolated?: boolean }).crossOriginIsolated ===
      true;
  if (!isolated) {
    return 1;
  }
  const cores =
    typeof navigator !== "undefined"
      ? navigator.hardwareConcurrency || requested
      : requested;
  return Math.max(1, Math.min(requested, 4, cores));
}

/** Есть ли в движке WebAssembly JSPI (`Suspending` + `promising`). */
function hasJspi(): boolean {
  const wasm = typeof WebAssembly !== "undefined" ? WebAssembly : null;
  if (!wasm) {
    return false;
  }
  const api = wasm as unknown as {
    Suspending?: unknown;
    promising?: unknown;
  };
  return (
    typeof api.Suspending === "function" &&
    typeof api.promising === "function"
  );
}

function hasWebGpu(): boolean {
  return (
    typeof navigator !== "undefined" &&
    "gpu" in navigator &&
    Boolean((navigator as unknown as { gpu?: unknown }).gpu)
  );
}

async function loadOrt(runtime: OrtRuntime): Promise<OrtModule> {
  const loaded =
    runtime === "jspi"
      ? await import("onnxruntime-web/jspi")
      : await import("onnxruntime-web/wasm");
  const maybeDefault = loaded as { default?: OrtModule } & OrtModule;
  return (maybeDefault.default ?? loaded) as OrtModule;
}

async function initSession(
  model: Uint8Array,
  wasmBase: string,
  forceCpu: boolean,
  requestedThreads: number,
): Promise<InitResult> {
  const runtime: OrtRuntime = hasJspi() ? "jspi" : "wasm";
  const api = await loadOrt(runtime);
  ort = api;
  api.env.logLevel = "error";
  // numThreads читается при первой инициализации WASM (внутри первого
  // InferenceSession.create), так что выставить его здесь — вовремя.
  const threadsNow = effectiveThreads(requestedThreads);
  api.env.wasm.numThreads = threadsNow;
  api.env.wasm.proxy = false;
  const file =
    runtime === "jspi"
      ? "ort-wasm-simd-threaded.jspi"
      : "ort-wasm-simd-threaded";
  api.env.wasm.wasmPaths = {
    wasm: new URL(`${file}.wasm`, wasmBase).href,
    mjs: new URL(`${file}.mjs`, wasmBase).href,
  };
  let created: OrtSession | null = null;
  let backend: InitResult["backend"] = "wasm";
  // Нативный WebGPU EP есть только в JSPI-сборке. Сборка `/wasm` умеет
  // только CPU, а JSEP-путь (`/all`) на WebKit/iOS опасен раздуванием
  // памяти OMG JIT — поэтому его здесь нет вовсе. В безопасном режиме
  // (`forceCpu`) WebGPU тоже пропускаем: на iOS WebGPU-буферы считаются
  // в лимит вкладки (~2 ГБ), и пик первого инференса мог его убивать.
  if (runtime === "jspi" && hasWebGpu() && !forceCpu) {
    try {
      created = await api.InferenceSession.create(model, {
        executionProviders: [
          {
            name: "webgpu",
            // Без кэша буферов: промежуточные буферы уничтожаются сразу после
            // использования, а не живут до конца `run` или до следующего
            // запуска (по умолчанию — bucket-кэш). На стенде Edge с 64-кадровой
            // моделью это даёт пик GPU-буферов ~0,17 ГБ вместо ~0,65 ГБ с
            // `lazyRelease` и ~1,35 ГБ со статическим батчем.
            storageBufferCacheMode: "disabled",
            defaultBufferCacheMode: "disabled",
          },
        ],
        // По одной отправке в очередь: ORT успевает освобождать буферы
        // предыдущих узлов, не дожидаясь конца всего графа. Вместе с
        // безымянной размерностью батча и 64 кадрами в модели это снижает
        // пик GPU-буферов до ~0,17 ГБ (лимит вкладки iOS меньше 2 ГБ, без
        // этого iPhone убивает PWA на первом инференсе).
        //
        // ConstantFolding выключен: он вычислял бы константы на CPU и
        // держал их копии и в WASM-куче (которая не сжимается), и на GPU
        // (microsoft/onnxruntime#33793). Для модели без связанных весов
        // это дешёвая страховка от лишних копий.
        extra: {
          ep: { webgpuexecutionprovider: { maxNumPendingDispatches: "1" } },
          "optimization.disable_specified_optimizers": "ConstantFolding",
        },
        graphOptimizationLevel: "all",
      });
      backend = "webgpu";
    } catch (error) {
      console.warn("stems worker: WebGPU недоступен, запасной WASM", error);
    }
  }
  if (!created) {
    const createWasm = () =>
      api.InferenceSession.create(model, {
        executionProviders: ["wasm"],
        graphOptimizationLevel: "all",
        extra: {
          "optimization.disable_specified_optimizers": "ConstantFolding",
        },
      });
    try {
      created = await createWasm();
    } catch (error) {
      // Многопоточный WASM может не собраться под этим рантаймом (JSPI +
      // pthread'ы) — не падая, повторяем в один поток.
      if (threadsNow <= 1) {
        throw error;
      }
      console.warn("stems worker: WASM-сессия без многопоточности", error);
      api.env.wasm.numThreads = 1;
      created = await createWasm();
    }
  }
  session = created;
  inputName = created.inputNames[0] ?? inputName;
  outputName = created.outputNames[0] ?? outputName;
  // ORT мог сам занизить numThreads (нет SharedArrayBuffer и т.п.) —
  // читаем фактическое значение, чтобы журнал показывал правду.
  const actualThreads = api.env.wasm.numThreads ?? 1;
  return { backend, runtime, threads: actualThreads };
}

const neuralInfer: StemInference = async (spectrum) => {
  const active = session;
  const api = ort;
  if (!active || !api) {
    throw new Error("модель разделения ещё не загружена");
  }
  const tensor = new api.Tensor("float32", spectrum, [
    1,
    4,
    STEM_FREQ_BINS,
    STEM_FRAMES,
  ]);
  const outputs = await active.run({ [inputName]: tensor });
  const estimate = outputs[outputName] as { data?: unknown } | undefined;
  if (!estimate || !(estimate.data instanceof Float32Array)) {
    throw new Error("модель вернула не float32-спектр");
  }
  return estimate.data;
};

/** Текущий исполнитель: нейросеть или маска лёгкой сборки. */
let activeInfer: StemInference = neuralInfer;

scope.onmessage = (event: MessageEvent) => {
  const message = event.data as IncomingMessage;
  if (!message || typeof message !== "object") {
    return;
  }
  if (message.type === "init") {
    if ("lite" in message) {
      activeInfer = dspInfer;
      scope.postMessage({ type: "ready", backend: "dsp", threads: 1 });
      return;
    }
    void (async () => {
      try {
        const { backend, runtime, threads } = await initSession(
          message.model,
          message.wasmBase,
          message.forceCpu === true,
          typeof message.maxThreads === "number" ? message.maxThreads : 1,
        );
        // Модель уже скопирована в WASM/WebGPU внутри сессии; отпускаем
        // 64-мегабайтный буфер, чтобы он не висел в Worker'е до конца жизни.
        message.model = new Uint8Array(0);
        scope.postMessage({ type: "ready", backend, runtime, threads });
      } catch (error) {
        console.error("stems worker init", error);
        scope.postMessage({ type: "init-error", message: errorMessage(error) });
      }
    })();
    return;
  }
  if (message.type === "chunk") {
    const { id } = message;
    if (
      message.left.length !== STEM_CHUNK_SIZE ||
      message.right.length !== STEM_CHUNK_SIZE
    ) {
      scope.postMessage({
        type: "chunk-error",
        id,
        message: "кусок неожиданной длины",
      });
      return;
    }
    void (async () => {
      try {
        const result = await separateChunk(message.left, message.right, activeInfer, {
          onProgress: (fraction) => {
            scope.postMessage({ type: "chunk-progress", id, fraction });
          },
        });
        scope.postMessage(
          {
            type: "chunk-done",
            id,
            left: result.left,
            right: result.right,
          },
          [result.left.buffer, result.right.buffer],
        );
      } catch (error) {
        if (error instanceof StemCancelledError) {
          scope.postMessage({ type: "chunk-cancelled", id });
          return;
        }
        console.error("stems worker chunk", error);
        scope.postMessage({
          type: "chunk-error",
          id,
          message: errorMessage(error),
        });
      }
    })();
  }
};
