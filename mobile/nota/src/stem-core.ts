//! Ядро нейросетевого разделения трека на вокал и инструментал.
//!
//! Модель — Open-Unmix UMX-HQ (только вокальная ветвь, MIT): она принимает
//! амплитудный спектр стерео-микса `[1, 2, 2049, frames]` и возвращает
//! оценку амплитудного спектра вокала. STFT/iSTFT и применение маски
//! (отношение оценки к исходной амплитуде, с зажимом в 0…1) живут здесь,
//! а сам инференс подключается снаружи: в PWA это ONNX Runtime Web в
//! Worker, в тестах — подставная функция.
//!
//! Параметры сигнала: 44,1 кГц, стерео, окно 4096, шаг 1024, периодическое
//! окно Ханна, центрирование отражением (`reflect`) на `n_fft / 2`.
//! Трек режется на перекрывающиеся куски (по умолчанию 20 с с перекрытием
//! 4 с), чтобы модель не держала в памяти спектрограмму всего трека, а
//! интерфейс получал прогресс между кусками. На стыках куски склеиваются
//! плавным кроссфейдом; инструментал — точная разность исходного микса и
//! вокала.

export const STEM_MAX_SECONDS = 10 * 60;

/** Частота, с которой работает модель. */
export const STEM_SAMPLE_RATE = 44100;
/** Размер окна STFT модели. */
export const STEM_FFT_SIZE = 4096;
/** Шаг STFT модели. */
export const STEM_HOP_SIZE = 1024;
/** Число бинов амплитудного спектра: `n_fft / 2 + 1`. */
export const STEM_BINS = STEM_FFT_SIZE / 2 + 1;
/** Длительность одного куска и перекрытие соседних кусков, секунды. */
export const STEM_CHUNK_SECONDS = 20;
export const STEM_OVERLAP_SECONDS = 4;

/** Файл модели в `dist/models` (и в `assets/models` исходников). */
export const STEM_MODEL_FILE = "umx-hq-vocals.onnx";
export const STEM_MODEL_BYTES = 17_820_856;
/** SHA-256 файла `umx-hq-vocals.onnx` (edgetools/umx-hq, MIT). */
export const STEM_MODEL_SHA256 =
  "3d05709ff7197bbd4a33aee759e4e82002acb491f41c94770227ab57507b6ccb";

const TAU = Math.PI * 2;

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
 * Инференс модели: на вход амплитудный спектр `[1, 2, bins, frames]`
 * (сначала все бины левого канала, затем правого, внутри бина — кадры),
 * на выход — оценка амплитудного спектра вокала той же формы.
 */
export type StemInference = (
  magnitudes: Float32Array,
  frames: number,
) => Promise<Float32Array>;

export interface StemChunkHooks {
  onProgress?: (fraction: number) => void;
  isCancelled?: () => boolean;
}

/** Обработка одного куска: STFT → модель → маска → iSTFT. */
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

export interface StemProcessOptions {
  /** Для тестов: длительность куска и перекрытия в секундах. */
  chunkSeconds?: number;
  overlapSeconds?: number;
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

interface FftTable {
  rev: Uint32Array;
  cos: Float64Array;
  sin: Float64Array;
}

function makeFftTable(n: number): FftTable {
  const levels = Math.log2(n);
  if (!Number.isInteger(levels) || levels <= 0) {
    throw new Error(`размер FFT должен быть степенью двойки: ${n}`);
  }
  const rev = new Uint32Array(n);
  for (let i = 0; i < n; i += 1) {
    let x = i;
    let r = 0;
    for (let j = 0; j < levels; j += 1) {
      r = (r << 1) | (x & 1);
      x >>= 1;
    }
    rev[i] = r;
  }
  const half = n >> 1;
  const cos = new Float64Array(half);
  const sin = new Float64Array(half);
  for (let i = 0; i < half; i += 1) {
    const angle = (TAU * i) / n;
    cos[i] = Math.cos(angle);
    sin[i] = Math.sin(angle);
  }
  return { rev, cos, sin };
}

/** Комплексное БПФ на месте; для обратного преобразования — с делением на N. */
function fft(
  re: Float64Array,
  im: Float64Array,
  inverse: boolean,
  table: FftTable,
): void {
  const n = re.length;
  const { rev, cos, sin } = table;
  for (let i = 0; i < n; i += 1) {
    const j = rev[i];
    if (j > i) {
      const tr = re[i];
      re[i] = re[j];
      re[j] = tr;
      const ti = im[i];
      im[i] = im[j];
      im[j] = ti;
    }
  }
  for (let size = 2; size <= n; size <<= 1) {
    const half = size >> 1;
    const step = n / size;
    for (let start = 0; start < n; start += size) {
      for (let j = 0; j < half; j += 1) {
        const k = j * step;
        const wr = cos[k];
        const wi = inverse ? sin[k] : -sin[k];
        const a = start + j;
        const b = a + half;
        const tr = re[b] * wr - im[b] * wi;
        const ti = re[b] * wi + im[b] * wr;
        re[b] = re[a] - tr;
        im[b] = im[a] - ti;
        re[a] += tr;
        im[a] += ti;
      }
    }
  }
  if (inverse) {
    const scale = 1 / n;
    for (let i = 0; i < n; i += 1) {
      re[i] *= scale;
      im[i] *= scale;
    }
  }
}

const FFT_TABLE = makeFftTable(STEM_FFT_SIZE);
const PAD = STEM_FFT_SIZE >> 1;
const HALF = STEM_FFT_SIZE >> 1;

/** Периодическое окно Ханна — как `torch.hann_window(n_fft, periodic=True)`. */
const WINDOW = (() => {
  const w = new Float64Array(STEM_FFT_SIZE);
  for (let i = 0; i < STEM_FFT_SIZE; i += 1) {
    w[i] = 0.5 - 0.5 * Math.cos((TAU * i) / STEM_FFT_SIZE);
  }
  return w;
})();

function clamp(value: number, lo: number, hi: number): number {
  return value < lo ? lo : value > hi ? hi : value;
}

function clampSample(value: number): number {
  return value < -1 ? -1 : value > 1 ? 1 : value;
}

function toPcm16(value: number): number {
  const clamped = clampSample(value);
  const scaled = clamped < 0 ? clamped * 0x8000 : clamped * 0x7fff;
  return scaled < -32768 ? -32768 : scaled > 32767 ? 32767 : scaled | 0;
}

/** Отражённый индекс для `np.pad(..., mode="reflect")` любой длины. */
function reflectIndex(index: number, length: number): number {
  if (length <= 1) {
    return 0;
  }
  const period = 2 * (length - 1);
  let m = index % period;
  if (m < 0) {
    m += period;
  }
  return m < length ? m : period - m;
}

/** Копия канала с отражёнными полями по краям (центрированный STFT). */
function reflectPad(
  source: Float32Array,
  offset: number,
  length: number,
): Float32Array {
  const padded = new Float32Array(length + 2 * PAD);
  if (length === 1) {
    padded.fill(source[offset]);
    return padded;
  }
  padded.set(source.subarray(offset, offset + length), PAD);
  for (let p = 0; p < PAD; p += 1) {
    padded[p] = source[offset + reflectIndex(p - PAD, length)];
    padded[PAD + length + p] = source[
      offset + reflectIndex(length + p, length)
    ];
  }
  return padded;
}

/**
 * Обрабатывает один кусок: прямой STFT → инференс → маска на фазу микса →
 * обратный STFT. `left`/`right` — ровно отсчёты этого куска.
 */
export async function separateChunk(
  left: Float32Array,
  right: Float32Array,
  infer: StemInference,
  hooks: StemChunkHooks = {},
): Promise<{ left: Float32Array; right: Float32Array }> {
  const length = left.length;
  if (length <= 0 || right.length !== length) {
    throw new Error("пустой или несовпадающий кусок сигнала");
  }
  const n = STEM_FFT_SIZE;
  const hop = STEM_HOP_SIZE;
  const bins = STEM_BINS;
  const frames = Math.floor(length / hop) + 1;
  const paddedLeft = reflectPad(left, 0, length);
  const paddedRight = reflectPad(right, 0, length);
  const report = (fraction: number): void => {
    hooks.onProgress?.(clamp(fraction, 0, 1));
  };
  const checkCancel = (): void => {
    if (hooks.isCancelled?.()) {
      throw new StemCancelledError();
    }
  };

  // Амплитудный спектр в раскладке модели: [2][bins][frames].
  const magnitudes = new Float32Array(2 * bins * frames);
  // Комплексный спектр микса для применения маски после инференса.
  const specLRe = new Float32Array(bins * frames);
  const specLIm = new Float32Array(bins * frames);
  const specRRe = new Float32Array(bins * frames);
  const specRIm = new Float32Array(bins * frames);

  const re = new Float64Array(n);
  const im = new Float64Array(n);
  const table = FFT_TABLE;
  const window = WINDOW;
  const rightBase = bins * frames;
  const STFT_END = 0.35;
  const INFER_END = 0.65;

  report(0);
  for (let t = 0; t < frames; t += 1) {
    if ((t & 31) === 0) {
      checkCancel();
      report((t / frames) * STFT_END);
    }
    const base = t * hop;
    for (let i = 0; i < n; i += 1) {
      const w = window[i];
      re[i] = paddedLeft[base + i] * w;
      im[i] = paddedRight[base + i] * w;
    }
    fft(re, im, false, table);
    for (let k = 0; k <= HALF; k += 1) {
      const nk = (n - k) & (n - 1);
      const zaR = re[k];
      const zaI = im[k];
      const zbR = re[nk];
      const zbI = im[nk];
      // L[k] = (Z[k] + conj(Z[N-k])) / 2
      const lR = 0.5 * (zaR + zbR);
      const lI = 0.5 * (zaI - zbI);
      // R[k] = (Z[k] - conj(Z[N-k])) / (2i)
      const rR = 0.5 * (zaI + zbI);
      const rI = 0.5 * (zbR - zaR);
      const idx = k * frames + t;
      specLRe[idx] = lR;
      specLIm[idx] = lI;
      specRRe[idx] = rR;
      specRIm[idx] = rI;
      magnitudes[idx] = Math.sqrt(lR * lR + lI * lI);
      magnitudes[rightBase + idx] = Math.sqrt(rR * rR + rI * rI);
    }
  }
  report(STFT_END);
  checkCancel();

  const estimate = await infer(magnitudes, frames);
  if (estimate.length !== magnitudes.length) {
    throw new Error("модель вернула спектр неожиданного размера");
  }
  checkCancel();
  report(INFER_END);

  const outLength = length;
  const vocL = new Float32Array(outLength);
  const vocR = new Float32Array(outLength);
  const accL = new Float64Array(n);
  const accR = new Float64Array(n);
  const norm = new Float64Array(n);
  const zRe = new Float64Array(n);
  const zIm = new Float64Array(n);

  for (let t = 0; t < frames; t += 1) {
    if ((t & 31) === 0) {
      checkCancel();
      report(INFER_END + (t / frames) * (1 - INFER_END));
    }
    for (let k = 0; k <= HALF; k += 1) {
      const idx = k * frames + t;
      const magL = magnitudes[idx];
      const magR = magnitudes[rightBase + idx];
      const maskL = clamp(estimate[idx] / (magL + 1e-8), 0, 1);
      const maskR = clamp(
        estimate[rightBase + idx] / (magR + 1e-8),
        0,
        1,
      );
      const a = specLRe[idx] * maskL;
      const b = specLIm[idx] * maskL;
      const c = specRRe[idx] * maskR;
      const d = specRIm[idx] * maskR;
      if (k === 0) {
        // DC: оба спектра вещественны; Z[0] = V_L[0] + i·V_R[0].
        zRe[0] = a;
        zIm[0] = c;
      } else if (k === HALF) {
        // Найквист: индекс N/2 совпадает с зеркальным.
        zRe[HALF] = a - d;
        zIm[HALF] = b + c;
      } else {
        // Прячем оба вещественных сигнала в один комплексный спектр:
        // Z[k] = V_L[k] + i·V_R[k], зеркало — сопряжённые слагаемые.
        zRe[k] = a - d;
        zIm[k] = b + c;
        const nk = n - k;
        zRe[nk] = a + d;
        zIm[nk] = c - b;
      }
    }

    fft(zRe, zIm, true, table);
    for (let i = 0; i < n; i += 1) {
      const w = window[i];
      accL[i] += zRe[i] * w;
      accR[i] += zIm[i] * w;
      norm[i] += w * w;
    }

    // Первые `hop` отсчётов накопителя уже собраны полностью.
    const virtualStart = t * hop - PAD;
    for (let i = 0; i < hop; i += 1) {
      const index = virtualStart + i;
      if (index < 0 || index >= outLength) {
        continue;
      }
      const total = norm[i];
      if (total > 1e-9) {
        vocL[index] = accL[i] / total;
        vocR[index] = accR[i] / total;
      }
    }

    accL.copyWithin(0, hop);
    accL.fill(0, n - hop);
    accR.copyWithin(0, hop);
    accR.fill(0, n - hop);
    norm.copyWithin(0, hop);
    norm.fill(0, n - hop);
  }

  // Хвост последнего кадра после сдвига накопителя.
  const flushStart = frames * hop - PAD;
  const flushCount = Math.min(n - hop, outLength - flushStart);
  for (let j = 0; j < flushCount; j += 1) {
    const index = flushStart + j;
    if (index < 0 || index >= outLength) {
      continue;
    }
    const total = norm[j];
    if (total > 1e-9) {
      vocL[index] = accL[j] / total;
      vocR[index] = accR[j] / total;
    }
  }
  report(1);

  return { left: vocL, right: vocR };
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
 * `processor` получает очередной кусок сигнала на 44,1 кГц и возвращает
 * вокал той же длины (в PWA это Worker с ONNX Runtime, в тестах — прямой
 * вызов `separateChunk`). Результат всегда на 44,1 кГц.
 */
export async function separateTrack(
  source: StereoAudioSource,
  processor: StemChunkProcessor,
  hooks: StemProcessHooks = {},
  options: StemProcessOptions = {},
): Promise<{ duration: number; frames: number }> {
  const { duration } = validateStereoSource(source);
  const leftIn = source.getChannelData(0);
  const rightIn =
    source.numberOfChannels > 1 ? source.getChannelData(1) : leftIn;
  const normalized = normalizeRate(source, leftIn, rightIn);
  const left = normalized.left;
  const right = normalized.right;
  const n = normalized.length;

  const chunkSeconds = options.chunkSeconds ?? STEM_CHUNK_SECONDS;
  const overlapSeconds = options.overlapSeconds ?? STEM_OVERLAP_SECONDS;
  const chunkFrames = Math.max(
    STEM_HOP_SIZE * 2,
    Math.round(chunkSeconds * STEM_SAMPLE_RATE),
  );
  const overlapFrames = Math.min(
    Math.max(0, Math.round(overlapSeconds * STEM_SAMPLE_RATE)),
    chunkFrames - STEM_HOP_SIZE,
  );
  const step = Math.max(STEM_HOP_SIZE, chunkFrames - overlapFrames);
  const totalChunks =
    n <= chunkFrames ? 1 : Math.ceil((n - chunkFrames) / step) + 1;

  let emitted = 0;
  const emit = (
    globalStart: number,
    vocL: Float32Array,
    vocR: Float32Array,
    count: number,
  ): void => {
    const vocals = new Int16Array(count * 2);
    const instrumental = new Int16Array(count * 2);
    for (let i = 0; i < count; i += 1) {
      const global = globalStart + i;
      const mixL = left[global];
      const mixR = right[global];
      const vL = vocL[i];
      const vR = vocR[i];
      const offset = i * 2;
      vocals[offset] = toPcm16(vL);
      vocals[offset + 1] = toPcm16(vR);
      instrumental[offset] = toPcm16(mixL - vL);
      instrumental[offset + 1] = toPcm16(mixR - vR);
    }
    emitted += count;
    hooks.onPcm?.(vocals, instrumental, count);
  };

  let previousTailL: Float32Array | null = null;
  let previousTailR: Float32Array | null = null;
  let start = 0;
  let processedChunks = 0;
  hooks.onProgress?.(0);

  while (start < n) {
    if (hooks.isCancelled?.()) {
      throw new StemCancelledError();
    }
    hooks.onProgress?.(processedChunks / totalChunks);
    const end = Math.min(n, start + chunkFrames);
    const lengthInChunk = end - start;
    const chunk = await processor(
      left.subarray(start, end),
      right.subarray(start, end),
      {
        onProgress: (fraction) => {
          hooks.onProgress?.(
            (processedChunks + clamp(fraction, 0, 1)) / totalChunks,
          );
        },
        isCancelled: hooks.isCancelled,
      },
    );
    if (hooks.isCancelled?.()) {
      throw new StemCancelledError();
    }
    if (
      chunk.left.length !== lengthInChunk ||
      chunk.right.length !== lengthInChunk
    ) {
      throw new Error("процессор вернул кусок неожиданной длины");
    }

    const isFirst = processedChunks === 0;
    const isLast = end === n;
    if (isFirst && isLast) {
      emit(start, chunk.left, chunk.right, lengthInChunk);
    } else if (isFirst) {
      // Первый кусок: его начало уже окончательное, хвост ждёт кроссфейда.
      emit(0, chunk.left, chunk.right, step);
      previousTailL = chunk.left.slice(step);
      previousTailR = chunk.right.slice(step);
    } else if (!isLast) {
      // Середина: голова кроссфейдится с хвостом прошлого куска, остальное
      // (до границы следующего шага) уже окончательное.
      const overlap = previousTailL!.length;
      const segmentL = new Float32Array(step);
      const segmentR = new Float32Array(step);
      for (let j = 0; j < overlap; j += 1) {
        const fade = 0.5 - 0.5 * Math.cos((Math.PI * (j + 0.5)) / overlap);
        segmentL[j] = previousTailL![j] * (1 - fade) + chunk.left[j] * fade;
        segmentR[j] = previousTailR![j] * (1 - fade) + chunk.right[j] * fade;
      }
      segmentL.set(chunk.left.subarray(overlap, step), overlap);
      segmentR.set(chunk.right.subarray(overlap, step), overlap);
      emit(start, segmentL, segmentR, step);
      previousTailL = chunk.left.slice(step);
      previousTailR = chunk.right.slice(step);
    } else {
      // Последний кусок: кроссфейд головы с хвостом прошлого и остаток.
      const overlap = Math.min(previousTailL!.length, lengthInChunk);
      const segmentL = new Float32Array(lengthInChunk);
      const segmentR = new Float32Array(lengthInChunk);
      for (let j = 0; j < overlap; j += 1) {
        const fade =
          0.5 - 0.5 * Math.cos((Math.PI * (j + 0.5)) / overlap);
        segmentL[j] =
          previousTailL![j] * (1 - fade) + chunk.left[j] * fade;
        segmentR[j] =
          previousTailR![j] * (1 - fade) + chunk.right[j] * fade;
      }
      segmentL.set(chunk.left.subarray(overlap), overlap);
      segmentR.set(chunk.right.subarray(overlap), overlap);
      emit(start, segmentL, segmentR, lengthInChunk);
    }

    processedChunks += 1;
    hooks.onProgress?.(processedChunks / totalChunks);
    if (isLast) {
      break;
    }
    start += step;
  }

  if (emitted !== n) {
    throw new Error("внутренняя ошибка: потеряны отсчёты при склейке стемов");
  }
  hooks.onProgress?.(1);
  return { duration, frames: n };
}
