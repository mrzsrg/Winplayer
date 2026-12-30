//! Worker нейросетевого разделения стемов.
//!
//! Внутри — ONNX Runtime Web (сборка `all`: WebGPU + WASM) и модель UVR
//! MDX-Net `UVR-MDX-NET-Voc_FT.onnx`. Поток UI не блокируется: STFT,
//! инференс и iSTFT идут здесь, а готовый вокал куска возвращается в
//! основной поток, где склеивается и превращается в WAV.
//!
//! Инференс MDX-Net тяжёлый, поэтому по умолчанию используется WebGPU
//! (если браузер и Worker его поддерживают). На WASM в один поток
//! (SharedArrayBuffer на GitHub Pages недоступен) модель считает один кусок
//! минутами — это только запасной путь. Путь к файлам рантайма передаёт
//! основной поток, потому что сайт живёт в подпапке GitHub Pages.

import * as ort from "onnxruntime-web/all";

import {
  STEM_CHUNK_SIZE,
  STEM_FRAMES,
  STEM_FREQ_BINS,
  StemCancelledError,
  separateChunk,
  type StemInference,
} from "./stem-core";

type IncomingMessage =
  | {
      type: "init";
      model: Uint8Array;
      wasmBase: string;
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

const scope = self as unknown as WorkerScope;

let session: ort.InferenceSession | null = null;
let inputName = "input";
let outputName = "output";

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

async function initSession(
  model: Uint8Array,
  wasmBase: string,
): Promise<string> {
  ort.env.logLevel = "error";
  ort.env.wasm.numThreads = 1;
  ort.env.wasm.proxy = false;
  ort.env.wasm.wasmPaths = {
    wasm: new URL("ort-wasm-simd-threaded.jsep.wasm", wasmBase).href,
    mjs: new URL("ort-wasm-simd-threaded.jsep.mjs", wasmBase).href,
  };
  const hasWebGpu =
    typeof navigator !== "undefined" &&
    "gpu" in navigator &&
    Boolean((navigator as unknown as { gpu?: unknown }).gpu);
  let created: ort.InferenceSession | null = null;
  let backend = "wasm";
  if (hasWebGpu) {
    try {
      created = await ort.InferenceSession.create(model, {
        executionProviders: ["webgpu"],
        graphOptimizationLevel: "all",
      });
      backend = "webgpu";
    } catch (error) {
      console.warn("stems worker: WebGPU недоступен, запасной WASM", error);
    }
  }
  if (!created) {
    created = await ort.InferenceSession.create(model, {
      executionProviders: ["wasm"],
      graphOptimizationLevel: "all",
    });
  }
  session = created;
  inputName = created.inputNames[0] ?? inputName;
  outputName = created.outputNames[0] ?? outputName;
  return backend;
}

const infer: StemInference = async (spectrum) => {
  const active = session;
  if (!active) {
    throw new Error("модель разделения ещё не загружена");
  }
  const tensor = new ort.Tensor("float32", spectrum, [
    1,
    4,
    STEM_FREQ_BINS,
    STEM_FRAMES,
  ]);
  const outputs = await active.run({ [inputName]: tensor });
  const estimate = outputs[outputName];
  if (!estimate || !(estimate.data instanceof Float32Array)) {
    throw new Error("модель вернула не float32-спектр");
  }
  return estimate.data;
};

scope.onmessage = (event: MessageEvent) => {
  const message = event.data as IncomingMessage;
  if (!message || typeof message !== "object") {
    return;
  }
  if (message.type === "init") {
    void (async () => {
      try {
        const backend = await initSession(message.model, message.wasmBase);
        scope.postMessage({ type: "ready", backend });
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
        const result = await separateChunk(message.left, message.right, infer, {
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
