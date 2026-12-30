//! Worker нейросетевого разделения стемов.
//!
//! Внутри — ONNX Runtime Web (сборка только WASM, без WebGL/WebGPU) и
//! модель Open-Unmix UMX-HQ. Поток UI не блокируется: STFT, инференс и
//! iSTFT идут здесь, а готовый вокал куска возвращается в основной поток,
//! где склеивается и превращается в WAV.
//!
//! Сборка `onnxruntime-web/wasm` компактнее общей (нужен один WASM-файл
//! `ort-wasm-simd-threaded.wasm`); путь к нему передаёт основной поток,
//! потому что сайт живёт в подпапке GitHub Pages. Потоки отключены
//! (`numThreads = 1`): для SharedArrayBuffer нужны заголовки COOP/COEP,
//! которых на GitHub Pages нет.

import * as ort from "onnxruntime-web/wasm";

import {
  STEM_BINS,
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
let inputName = "mag";
let outputName = "estimate";

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

async function initSession(
  model: Uint8Array,
  wasmBase: string,
): Promise<void> {
  ort.env.logLevel = "error";
  ort.env.wasm.numThreads = 1;
  ort.env.wasm.proxy = false;
  ort.env.wasm.wasmPaths = {
    wasm: new URL("ort-wasm-simd-threaded.wasm", wasmBase).href,
    mjs: new URL("ort-wasm-simd-threaded.mjs", wasmBase).href,
  };
  const created = await ort.InferenceSession.create(model, {
    executionProviders: ["wasm"],
    graphOptimizationLevel: "all",
  });
  session = created;
  inputName = created.inputNames[0] ?? inputName;
  outputName = created.outputNames[0] ?? outputName;
}

const infer: StemInference = async (magnitudes, frames) => {
  const active = session;
  if (!active) {
    throw new Error("модель разделения ещё не загружена");
  }
  const tensor = new ort.Tensor("float32", magnitudes, [
    1,
    2,
    STEM_BINS,
    frames,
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
        await initSession(message.model, message.wasmBase);
        scope.postMessage({ type: "ready" });
      } catch (error) {
        console.error("stems worker init", error);
        scope.postMessage({ type: "init-error", message: errorMessage(error) });
      }
    })();
    return;
  }
  if (message.type === "chunk") {
    const { id } = message;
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
