//! Ядро нейросетевого разделения трека на вокал и инструментал.
//!
//! Модель — UVR MDX-Net `UVR-MDX-NET-Voc_FT.onnx` (MIT, 66,8 МБ): она
//! принимает комплексный спектр стерео-микса `[1, 4, 3072, 64]`
//! (real/imag левого и правого каналов) и возвращает комплексный спектр
//! вокала той же формы. Пайплайн повторяет `wp-audio/src/stem.rs` по
//! STFT/iSTFT и демуксу, но работает окнами по 64 кадра вместо 256: модель
//! полностью свёрточная по времени, а меньший кусок в 4 раза снижает пик
//! GPU-памяти (см. `src/model-shape.ts`). STFT 7680 с шагом 1024
//! (периодическое окно Ханна, центрирование отражением внутри куска),
//! модель видит первые 3072 бина из 3841 и 64 кадра, iSTFT собирает кусок
//! длиной 64512 отсчётов, а демукс режет трек на куски с перекрытием 25 %
//! и склеивает их симметричным окном Ханна. Инструментал — точная разность
//! исходного микса и вокала.
//!
//! Сам инференс подключается снаружи: в PWA это ONNX Runtime Web в
//! Worker'е, в тестах — подставная функция.

import { FFT_7680 } from "./stem-fft";

export const STEM_MAX_SECONDS = 10 * 60;

/** Частота, с которой работает модель. */
export const STEM_SAMPLE_RATE = 44100;
/** Размер окна STFT модели. */
export const STEM_FFT_SIZE = 7680;
/** Шаг STFT модели. */
export const STEM_HOP_SIZE = 1024;
/** Число бинов, которое видит модель (`DIM_F` в `stem.rs`). */
export const STEM_FREQ_BINS = 3072;
/**
 * Число кадров одного инференса. В `stem.rs` было 256, но модель полностью
 * свёрточная по времени, а 64 кадра (кратно 32 из-за пяти downsampling'ов)
 * в 4 раза снижают пик GPU-буферов и не дают iPhone убить PWA.
 */
export const STEM_FRAMES = 64;
/** Длина куска сигнала для одного инференса: `hop · (frames − 1)`. */
export const STEM_CHUNK_SIZE = STEM_HOP_SIZE * (STEM_FRAMES - 1);
/** Полуокно STFT: обрезка по краям куска. */
export const STEM_TRIM = STEM_FFT_SIZE / 2;
/** Полезная часть куска без краёв. */
export const STEM_GEN_SIZE = STEM_CHUNK_SIZE - 2 * STEM_TRIM;
/** Доля перекрытия соседних кусков при демуксе. */
export const STEM_OVERLAP = 0.25;
/** Шаг соседних кусков: `floor((1 − overlap) · chunk)`. */
export const STEM_STEP = Math.floor((1 - STEM_OVERLAP) * STEM_CHUNK_SIZE);
/** Компенсация громкости вокала (как в эталонном `stem.rs`). */
export const STEM_COMPENSATE = 1.021;

/**
 * Файл модели в `dist/models`; исходник лежит в `assets/models`.
 * При сборке/раздаче из него убирается имя размерности батча и последняя
 * размерность формы становится равной `STEM_FRAMES` (`src/model-shape.ts`):
 * иначе ONNX Runtime держит все буферы WebGPU живыми до конца `run`, а полные
 * 256 кадров дают пик ~0,65 ГБ, которого iPhone не выдерживает.
 */
export const STEM_MODEL_FILE = "UVR-MDX-NET-Voc_FT.onnx";
export const STEM_MODEL_BYTES = 66_762_464;
/**
 * SHA-256 файла `UVR-MDX-NET-Voc_FT.onnx` после преобразования
 * (`patchStemModel(source, STEM_FRAMES)`). Исходник с Hugging Face
 * (aaatmy/uvr-mdx-net-onnx, MIT) — 66 762 490 байт, SHA-256
 * `534b2070fcc7df514b13ef660dc8cbb328679c2374d04354a5c42bb14ecce111`.
 */
export const STEM_MODEL_SHA256 =
  "34a4111bcddc5605eb50897aeb3c3b8c2ae476c8a6b9c9a009caae858297e5dc";
/**
 * Cloudflare Pages ограничивает размер одного файла 25 МиБ, поэтому в
 * тестовой сборке (`NOTA_CF_TEST=1`) модель дробится на части этого размера
 * (`vite.config.ts` пишет `models/<файл>.part<i>`, `stems.ts` склеивает).
 * 66 762 464 байта → 3 части по ~21,2 МиБ.
 */
export const STEM_MODEL_PART_BYTES = 22_254_155;

const TAU = Math.PI * 2;
const N_FFT = STEM_FFT_SIZE;
const HOP = STEM_HOP_SIZE;
const DIM_F = STEM_FREQ_BINS;
const DIM_T = STEM_FRAMES;
const CHUNK_SIZE = STEM_CHUNK_SIZE;
const TRIM = STEM_TRIM;
const GEN_SIZE = STEM_GEN_SIZE;
const STEP = STEM_STEP;
const COMPENSATE = STEM_COMPENSATE;
/** Длина кадра iSTFT до обрезки краёв: `(DIM_T−1)·HOP + N_FFT`. */
const ISTFT_LEN = (DIM_T - 1) * HOP + N_FFT;
/** Размер входного/выходного тензора модели: `[1, 4, 3072, 64]`. */
const SPECTRUM_SIZE = 4 * DIM_F * DIM_T;

export interface StereoAudioSource {
  sampleRate: number;
  length: number;
  numberOfChannels: number;
  getChannelData(channel: number): Float32Array;
}

export interface StemPair {
  vocals: Blob;
  instrumental: Blob;
  duration: number;
}

/** Этап подготовки стемов: загрузка модели, запуск рантайма или инференс. */
export type StemStage = "model" | "init" | "separate";

export interface StemRenderHooks {
  /**
   * Общий прогресс 0…1 и, если известен, этап с собственным прогрессом
   * 0…1 (загрузка модели / обработка звука).
   */
  onProgress?: (
    fraction: number,
    stage?: StemStage,
    stageFraction?: number,
  ) => void;
  /**
   * Исполнитель инференса, когда Worker готов: `"webgpu"` или `"wasm"`,
   * сборка рантайма: `"jspi"` или `"wasm"`, и фактическое число потоков WASM.
   */
  onBackend?: (backend: string, runtime?: string, threads?: number) => void;
  /**
   * Принудительно CPU-инференс (WASM) вместо WebGPU. Безопасный режим
   * для устройств, которые iOS убивала по лимиту памяти вкладки: WebKit
   * на CPU держит около 1 ГБ, WebGPU-пик выше и может не влезть.
   */
  forceCpu?: boolean;
  /**
   * Потолок потоков WASM для CPU-инференса (1 — один поток). Worker
   * дополнительно срезает его по crossOriginIsolated и ядрам устройства.
   */
  maxThreads?: number;
  isCancelled?: () => boolean;
}

export class StemCancelledError extends Error {
  constructor() {
    super("разделение стемов отменено");
    this.name = "StemCancelledError";
  }
}

/**
 * Имя трека для файлов стемов: как `export_base_name` в `wp-audio/src/stem.rs`.
 * Убирает расширение, заменяет недопустимые символы пути на `_`, обрезает
 * хвостовые точки и пробелы; пустое имя становится `track`.
 */
export function stemExportBaseName(name: string): string {
  const raw = name.replace(/\.[^./\\]*$/, "");
  const cleaned = raw.replace(/[\p{Cc}<>:"/\\|?*]/gu, "_");
  const trimmed = cleaned.trim().replace(/[. ]+$/g, "");
  return trimmed.length > 0 ? trimmed : "track";
}

/**
 * Инференс модели: на вход комплексный спектр `[4, 3072, 64]`
 * (real/imag левого канала, затем real/imag правого; внутри бина — кадры),
 * на выход — комплексный спектр вокала той же формы.
 */
export type StemInference = (spectrum: Float32Array) => Promise<Float32Array>;

export interface StemChunkHooks {
  onProgress?: (fraction: number) => void;
  isCancelled?: () => boolean;
}

/** Обработка одного куска: STFT → модель → iSTFT. */
export type StemChunkProcessor = (
  left: Float32Array,
  right: Float32Array,
  hooks?: StemChunkHooks,
) => Promise<{ left: Float32Array; right: Float32Array }>;

export interface StemPcmSink {
  (
    vocals: Int16Array,
    instrumental: Int16Array,
    frames: number,
  ): void;
}

export interface StemProcessHooks {
  onProgress?: (fraction: number) => void;
  onPcm?: StemPcmSink;
  isCancelled?: () => boolean;
}

/** Проверяет исходник до загрузки модели и возвращает его длительность. */
export function validateStereoSource(source: StereoAudioSource): {
  duration: number;
  frames: number;
} {
  const rate = source.sampleRate;
  const length = source.length;
  if (!Number.isFinite(rate) || rate <= 0) {
    throw new Error("неизвестная частота дискретизации");
  }
  if (!Number.isFinite(length) || length <= 0) {
    throw new Error("пустой трек");
  }
  const leftIn = source.getChannelData(0);
  const rightIn =
    source.numberOfChannels > 1 ? source.getChannelData(1) : leftIn;
  if (leftIn.length < length || rightIn.length < length) {
    throw new Error("буфер короче заявленной длины");
  }
  const duration = length / rate;
  if (duration > STEM_MAX_SECONDS + 0.05) {
    throw new Error("трек длиннее 10 минут — разделение недоступно");
  }
  return { duration, frames: length };
}

/** Периодическое окно Ханна — как `torch.hann_window(n_fft, periodic=True)`. */
const STFT_WINDOW = (() => {
  const w = new Float32Array(N_FFT);
  for (let i = 0; i < N_FFT; i += 1) {
    w[i] = 0.5 - 0.5 * Math.cos((TAU * i) / N_FFT);
  }
  return w;
})();

/**
 * Сумма квадратов окна по всем кадрам iSTFT — делитель при сборке кадра.
 * Считается один раз при загрузке модуля.
 */
const ISTFT_DIVIDER = (() => {
  const divider = new Float64Array(ISTFT_LEN);
  const wsq = new Float64Array(N_FFT);
  for (let i = 0; i < N_FFT; i += 1) {
    const w = STFT_WINDOW[i];
    wsq[i] = w * w;
  }
  for (let t = 0; t < DIM_T; t += 1) {
    const start = t * HOP;
    for (let i = 0; i < N_FFT; i += 1) {
      divider[start + i] += wsq[i];
    }
  }
  return divider;
})();

function clamp(fraction: number, lo: number, hi: number): number {
  return fraction < lo ? lo : fraction > hi ? hi : fraction;
}

function clampSample(value: number): number {
  return value < -1 ? -1 : value > 1 ? 1 : value;
}

function toPcm16(value: number): number {
  const clamped = clampSample(value);
  const scaled = clamped < 0 ? clamped * 0x8000 : clamped * 0x7fff;
  return scaled < -32768 ? -32768 : scaled > 32767 ? 32767 : scaled | 0;
}

/** Симметричное окно Ханна по реальной длине куска (для склейки демукса). */
function symmetricHann(length: number): Float32Array {
  const w = new Float32Array(length);
  if (length <= 1) {
    w.fill(1);
    return w;
  }
  const denom = length - 1;
  for (let i = 0; i < length; i += 1) {
    w[i] = 0.5 - 0.5 * Math.cos((TAU * i) / denom);
  }
  return w;
}

/**
 * Дополняет кусок отражёнными полями по краям (`reflect`, как в `stem.rs`) и
 * считает прямой STFT в раскладке модели `[4, 3072, 64]`.
 */
function forwardSpectrum(
  left: Float32Array,
  right: Float32Array,
  spectrum: Float32Array,
  paddedLeft: Float32Array,
  paddedRight: Float32Array,
  reportFrame: (frame: number) => void,
): void {
  paddedLeft.set(left, TRIM);
  paddedRight.set(right, TRIM);
  // Отражение относительно краёв куска: слева источник идёт от TRIM к 1,
  // справа — от CHUNK_SIZE−2 вниз.
  for (let p = 0; p < TRIM; p += 1) {
    const srcLeft = TRIM - p;
    paddedLeft[p] = left[srcLeft];
    paddedRight[p] = right[srcLeft];
    const srcRight = CHUNK_SIZE - 2 - p;
    paddedLeft[TRIM + CHUNK_SIZE + p] = left[srcRight];
    paddedRight[TRIM + CHUNK_SIZE + p] = right[srcRight];
  }

  const re = new Float64Array(N_FFT);
  const im = new Float64Array(N_FFT);
  const fft = FFT_7680;
  const window = STFT_WINDOW;
  const ch0 = 0;
  const ch1 = DIM_F * DIM_T;
  const ch2 = 2 * DIM_F * DIM_T;
  const ch3 = 3 * DIM_F * DIM_T;

  for (let t = 0; t < DIM_T; t += 1) {
    reportFrame(t);
    const base = t * HOP;
    for (let i = 0; i < N_FFT; i += 1) {
      const w = window[i];
      re[i] = paddedLeft[base + i] * w;
      im[i] = paddedRight[base + i] * w;
    }
    fft.transform(re, im, false);
    for (let k = 0; k < DIM_F; k += 1) {
      const nk = N_FFT - k;
      const zr = re[k];
      const zi = im[k];
      const mr = re[nk];
      const mi = im[nk];
      // L = (Z[k] + conj(Z[N−k])) / 2; R = (Z[k] − conj(Z[N−k])) / (2i).
      const lr = 0.5 * (zr + mr);
      const li = 0.5 * (zi - mi);
      const rr = 0.5 * (zi + mi);
      const ri = 0.5 * (mr - zr);
      const offset = k * DIM_T + t;
      spectrum[ch0 + offset] = lr;
      spectrum[ch1 + offset] = li;
      spectrum[ch2 + offset] = rr;
      spectrum[ch3 + offset] = ri;
    }
  }
  // Первые три бина (DC и две НЧ-составляющие) моделью не используются.
  for (let channel = 0; channel < 4; channel += 1) {
    const base = channel * DIM_F * DIM_T;
    for (let k = 0; k < 3; k += 1) {
      spectrum.fill(0, base + k * DIM_T, base + (k + 1) * DIM_T);
    }
  }
}

/**
 * Обратный STFT спектра модели: действительный iFFT с нулями в бинах
 * 3072…3840, окно Ханна и деление на сумму квадратов окна. Возвращает
 * вокал длиной `CHUNK_SIZE` (первые 3072 бина, как в `stem.rs`).
 */
function inverseSpectrum(
  spectrum: Float32Array,
  reportFrame: (frame: number) => void,
): { left: Float32Array; right: Float32Array } {
  const accL = new Float64Array(ISTFT_LEN);
  const accR = new Float64Array(ISTFT_LEN);
  const zRe = new Float64Array(N_FFT);
  const zIm = new Float64Array(N_FFT);
  const fft = FFT_7680;
  const window = STFT_WINDOW;
  const divider = ISTFT_DIVIDER;
  const ch0 = 0;
  const ch1 = DIM_F * DIM_T;
  const ch2 = 2 * DIM_F * DIM_T;
  const ch3 = 3 * DIM_F * DIM_T;

  for (let t = 0; t < DIM_T; t += 1) {
    reportFrame(t);
    // Бины 3072…3840 и их зеркала остаются нулевыми всегда.
    // Упаковываем два действительных канала в один комплексный спектр:
    // Z[k] = V_L[k] + i·V_R[k]; зеркало Z[N−k] = conj(V_L[k]) + i·conj(V_R[k]).
    const lr0 = spectrum[ch0 + t];
    const rr0 = spectrum[ch2 + t];
    zRe[0] = lr0;
    zIm[0] = rr0;
    for (let k = 1; k < DIM_F; k += 1) {
      const offset = k * DIM_T + t;
      const lr = spectrum[ch0 + offset];
      const li = spectrum[ch1 + offset];
      const rr = spectrum[ch2 + offset];
      const ri = spectrum[ch3 + offset];
      zRe[k] = lr - ri;
      zIm[k] = li + rr;
      const nk = N_FFT - k;
      zRe[nk] = lr + ri;
      zIm[nk] = rr - li;
    }
    fft.transform(zRe, zIm, true);
    const start = t * HOP;
    for (let i = 0; i < N_FFT; i += 1) {
      const w = window[i];
      accL[start + i] += zRe[i] * w;
      accR[start + i] += zIm[i] * w;
    }
  }

  const outLeft = new Float32Array(CHUNK_SIZE);
  const outRight = new Float32Array(CHUNK_SIZE);
  for (let i = 0; i < CHUNK_SIZE; i += 1) {
    const index = TRIM + i;
    const total = divider[index];
    if (total > 1e-12) {
      const l = accL[index] / total;
      const r = accR[index] / total;
      outLeft[i] = Number.isFinite(l) ? l : 0;
      outRight[i] = Number.isFinite(r) ? r : 0;
    }
  }
  return { left: outLeft, right: outRight };
}

/**
 * Обрабатывает один кусок длиной `STEM_CHUNK_SIZE`: прямой STFT →
 * инференс → обратный STFT. Без окна склейки и компенсации — их применяет
 * `separateTrack` при демуксе.
 */
export async function separateChunk(
  left: Float32Array,
  right: Float32Array,
  infer: StemInference,
  hooks: StemChunkHooks = {},
): Promise<{ left: Float32Array; right: Float32Array }> {
  if (
    left.length !== CHUNK_SIZE ||
    right.length !== CHUNK_SIZE
  ) {
    throw new Error(
      `кусок сигнала должен быть длиной ${CHUNK_SIZE} отсчётов`,
    );
  }
  const report = (fraction: number): void => {
    hooks.onProgress?.(clamp(fraction, 0, 1));
  };
  const checkCancel = (): void => {
    if (hooks.isCancelled?.()) {
      throw new StemCancelledError();
    }
  };

  report(0);
  const spectrum = new Float32Array(SPECTRUM_SIZE);
  const paddedLeft = new Float32Array(ISTFT_LEN);
  const paddedRight = new Float32Array(ISTFT_LEN);
  const STFT_END = 0.1;
  const INFER_END = 0.75;
  let lastCancelFrame = -1;
  const stftFrame = (t: number): void => {
    if ((t & 15) === 0) {
      checkCancel();
      lastCancelFrame = t;
      report((t / DIM_T) * STFT_END);
    }
  };
  forwardSpectrum(
    left,
    right,
    spectrum,
    paddedLeft,
    paddedRight,
    stftFrame,
  );
  if (lastCancelFrame < 0) {
    lastCancelFrame = 0;
  }
  report(STFT_END);
  checkCancel();

  const estimate = await infer(spectrum);
  if (estimate.length !== SPECTRUM_SIZE) {
    throw new Error("модель вернула спектр неожиданного размера");
  }
  checkCancel();
  report(INFER_END);

  const result = inverseSpectrum(estimate, (t) => {
    if ((t & 15) === 0) {
      checkCancel();
      report(INFER_END + (t / DIM_T) * (1 - INFER_END));
    }
  });
  report(1);
  return result;
}

function normalizeRate(
  source: StereoAudioSource,
  leftIn: Float32Array,
  rightIn: Float32Array,
): { left: Float32Array; right: Float32Array; length: number } {
  const rate = source.sampleRate;
  const length = source.length;
  if (rate === STEM_SAMPLE_RATE) {
    return {
      left: leftIn.subarray(0, length),
      right: rightIn.subarray(0, length),
      length,
    };
  }
  // Запасной путь, если буфер пришёл не на 44,1 кГц (в приложении декодер
  // стемов сразу просит OfflineAudioContext на 44,1 кГц): линейная
  // передискретизация. Выходные WAV всегда на частоте модели.
  const outLength = Math.max(
    1,
    Math.round((length * STEM_SAMPLE_RATE) / rate),
  );
  const left = new Float32Array(outLength);
  const right = new Float32Array(outLength);
  const step = rate / STEM_SAMPLE_RATE;
  const last = length - 1;
  for (let i = 0; i < outLength; i += 1) {
    const position = i * step;
    const i0 = Math.min(last, Math.floor(position));
    const i1 = Math.min(last, i0 + 1);
    const frac = position - i0;
    left[i] = leftIn[i0] * (1 - frac) + leftIn[i1] * frac;
    right[i] = rightIn[i0] * (1 - frac) + rightIn[i1] * frac;
  }
  return { left, right, length: outLength };
}

/**
 * Разделяет стерео-буфер на вокал и инструментал, отдавая готовые PCM16-
 * сегменты через `hooks.onPcm` (в порядке следования по треку).
 *
 * Демукс повторяет `demix` из `stem.rs`: `pad = GEN_SIZE + TRIM − (n mod
 * GEN_SIZE)`, длина микса `mixture_len = TRIM + n + pad`, куски по
 * `CHUNK_SIZE` с шагом `STEP`, окно Ханна по реальной длине куска и
 * накопление `result / divider`. Готовые отсчёты фиксируются после каждого
 * куска (следующий кусок начинается позже), поэтому весь трек в памяти не
 * держится: хранится только «хвост» перекрытия размером меньше `STEP`.
 *
 * `processor` получает очередной кусок длиной `CHUNK_SIZE` на 44,1 кГц
 * (с нулями до/после трека) и возвращает вокал той же длины. В PWA это
 * Worker с ONNX Runtime, в тестах — прямой вызов `separateChunk`.
 */
export async function separateTrack(
  source: StereoAudioSource,
  processor: StemChunkProcessor,
  hooks: StemProcessHooks = {},
): Promise<{ duration: number; frames: number }> {
  const { duration } = validateStereoSource(source);
  const leftIn = source.getChannelData(0);
  const rightIn =
    source.numberOfChannels > 1 ? source.getChannelData(1) : leftIn;
  const normalized = normalizeRate(source, leftIn, rightIn);
  const left = normalized.left;
  const right = normalized.right;
  const n = normalized.length;

  const pad = GEN_SIZE + TRIM - (n % GEN_SIZE);
  const mixtureLen = TRIM + n + pad;
  const totalChunks = Math.max(1, Math.ceil(mixtureLen / STEP));

  // «Хвост» перекрытия прошлого куска: уже взвешенные суммы и делитель
  // для индексов [i, i + carryLen), где i — начало текущего куска.
  let carryResL = new Float64Array(0);
  let carryResR = new Float64Array(0);
  let carryDiv = new Float64Array(0);
  let carryLen = 0;

  let emitted = 0;
  const emitRange = (
    globalStart: number,
    vocL: Float32Array,
    vocR: Float32Array,
    from: number,
    to: number,
  ): void => {
    const count = to - from;
    if (count <= 0) {
      return;
    }
    const vocals = new Int16Array(count * 2);
    const instrumental = new Int16Array(count * 2);
    for (let j = from; j < to; j += 1) {
      const trackIndex = globalStart + j - TRIM;
      const outIndex = j - from;
      const offset = outIndex * 2;
      const vL = vocL[outIndex];
      const vR = vocR[outIndex];
      const mixL = left[trackIndex];
      const mixR = right[trackIndex];
      vocals[offset] = toPcm16(vL);
      vocals[offset + 1] = toPcm16(vR);
      instrumental[offset] = toPcm16(mixL - vL);
      instrumental[offset + 1] = toPcm16(mixR - vR);
    }
    emitted += count;
    hooks.onPcm?.(vocals, instrumental, count);
  };

  let processedChunks = 0;
  hooks.onProgress?.(0);
  const windowCache = new Map<number, Float32Array>();
  const getWindow = (length: number): Float32Array => {
    let w = windowCache.get(length);
    if (!w) {
      w = symmetricHann(length);
      // В кэше держим только окно полного куска и последнего (их два).
      if (windowCache.size >= 2) {
        windowCache.clear();
      }
      windowCache.set(length, w);
    }
    return w;
  };

  let i = 0;
  while (i < mixtureLen) {
    if (hooks.isCancelled?.()) {
      throw new StemCancelledError();
    }
    hooks.onProgress?.(processedChunks / totalChunks);
    const actual = Math.min(CHUNK_SIZE, mixtureLen - i);
    const partL = new Float32Array(CHUNK_SIZE);
    const partR = new Float32Array(CHUNK_SIZE);
    const lo = Math.max(i, TRIM);
    const hi = Math.min(i + actual, TRIM + n);
    if (lo < hi) {
      partL.set(left.subarray(lo - TRIM, hi - TRIM), lo - i);
      partR.set(right.subarray(lo - TRIM, hi - TRIM), lo - i);
    }
    const chunk = await processor(partL, partR, {
      onProgress: (fraction) => {
        hooks.onProgress?.(
          (processedChunks + clamp(fraction, 0, 1)) / totalChunks,
        );
      },
      isCancelled: hooks.isCancelled,
    });
    if (hooks.isCancelled?.()) {
      throw new StemCancelledError();
    }
    if (
      chunk.left.length !== CHUNK_SIZE ||
      chunk.right.length !== CHUNK_SIZE
    ) {
      throw new Error("процессор вернул кусок неожиданной длины");
    }

    const w = getWindow(actual);
    const finLen = Math.min(actual, STEP);
    // Готовые отсчёты текущего куска: [0, finLen). Следующий кусок
    // начинается ровно с i + STEP, поэтому дальше эти значения не изменятся.
    const from = Math.max(0, TRIM - i);
    const to = Math.min(finLen, TRIM + n - i);
    if (to > from) {
      const count = to - from;
      const vocL = new Float32Array(count);
      const vocR = new Float32Array(count);
      for (let j = from; j < to; j += 1) {
        const wj = w[j];
        const prevL = j < carryLen ? carryResL[j] : 0;
        const prevR = j < carryLen ? carryResR[j] : 0;
        const prevD = j < carryLen ? carryDiv[j] : 0;
        const total = prevD + wj;
        if (total > 1e-8) {
          vocL[j - from] =
            ((prevL + chunk.left[j] * wj) / total) * COMPENSATE;
          vocR[j - from] =
            ((prevR + chunk.right[j] * wj) / total) * COMPENSATE;
        }
      }
      emitRange(i, vocL, vocR, from, to);
    }

    // Хвост текущего куска [finLen, actual) ждёт следующего куска.
    const nextCarryLen = actual - finLen;
    const nextResL = new Float64Array(nextCarryLen);
    const nextResR = new Float64Array(nextCarryLen);
    const nextDiv = new Float64Array(nextCarryLen);
    for (let j = finLen; j < actual; j += 1) {
      const wj = w[j];
      const k = j - finLen;
      nextResL[k] = chunk.left[j] * wj;
      nextResR[k] = chunk.right[j] * wj;
      nextDiv[k] = wj;
    }
    carryResL = nextResL;
    carryResR = nextResR;
    carryDiv = nextDiv;
    carryLen = nextCarryLen;

    processedChunks += 1;
    hooks.onProgress?.(processedChunks / totalChunks);
    i += STEP;
  }

  if (emitted !== n) {
    throw new Error("внутренняя ошибка: потеряны отсчёты при склейке стемов");
  }
  hooks.onProgress?.(1);
  return { duration, frames: n };
}
