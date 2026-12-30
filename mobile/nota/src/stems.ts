//! Быстрое разделение трека на вокал и инструментал на устройстве.
//!
//! Нейросеть на iPhone не тянем: для мгновенного результата хватает
//! классического центрального канала. Вокал в обычном миксе стоит по центру
//! стереопанорамы, поэтому в каждом кадре STFT оцениваем «центральность»
//! каждой частоты и забираем её в вокал. Инструментал получаем вычитанием
//! вокала из оригинала — сумма стемов всегда равна исходному миксу, а
//! стереобоковые инструменты и низ (где вокала почти нет) остаются на месте.
//!
//! Обработка идёт срезами по несколько миллисекунд: между срезами цикл
//! отдаёт управление браузеру, чтобы интерфейс не замирал, прогресс
//! обновлялся, а нажатие Stop/смена трека могли отменить задачу.

export const STEM_MAX_SECONDS = 10 * 60;

/** Размер окна STFT: разрешение по частоте ~21 Гц на 44,1 кГц. */
export const STEM_FFT_SIZE = 2048;
/** Шаг между кадрами: 50 % перекрытия, окно sqrt-Hann даёт ровный overlap-add. */
export const STEM_HOP_SIZE = 1024;

/** Полоса, в которой ищем вокал: ниже — бас и бочка, выше — тарелки и воздух. */
const LOW_START_HZ = 100;
const LOW_END_HZ = 180;
const HIGH_START_HZ = 11000;
const HIGH_END_HZ = 14000;

/** Сколько кадров набираем в один PCM-чанк (память и размер Blob-частей). */
const OUTPUT_CHUNK_FRAMES = 8192;
/** Бюджет одного непрерывного среза, мс: дальше уступаем браузеру. */
const SLICE_MS = 12;
/** Порог, с которого сообщаем прогресс (чтобы не дёргать DOM на каждом кадре). */
const PROGRESS_STEP = 0.02;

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

export interface StemRenderHooks {
  onProgress?: (fraction: number) => void;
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

function clampSample(value: number): number {
  return value < -1 ? -1 : value > 1 ? 1 : value;
}

function toPcm16(value: number): number {
  const clamped = clampSample(value);
  const scaled =
    clamped < 0 ? clamped * 0x8000 : clamped * 0x7fff;
  return scaled < -32768 ? -32768 : scaled > 32767 ? 32767 : scaled | 0;
}

function smoothStep(edge0: number, edge1: number, value: number): number {
  const span = edge1 - edge0;
  if (span === 0) {
    return value >= edge1 ? 1 : 0;
  }
  let t = (value - edge0) / span;
  t = t < 0 ? 0 : t > 1 ? 1 : t;
  return t * t * (3 - 2 * t);
}

/**
 * Разделяет стерео-буфер на два WAV (PCM16): вокал и инструментал.
 *
 * `source` — обычный `AudioBuffer` (или совместимый объект): моно-трек
 * считается центром целиком, поэтому его вокал — это весь материал в
 * голосовой полосе, а инструментал — остаток (в основном низ).
 */
export async function renderStems(
  source: StereoAudioSource,
  hooks: StemRenderHooks = {},
): Promise<StemPair> {
  const sampleRate = source.sampleRate;
  const length = source.length;
  if (!Number.isFinite(sampleRate) || sampleRate <= 0) {
    throw new Error("неизвестная частота дискретизации");
  }
  if (!Number.isFinite(length) || length <= 0) {
    throw new Error("пустой трек");
  }
  const left = source.getChannelData(0);
  const right =
    source.numberOfChannels > 1 ? source.getChannelData(1) : left;

  const n = STEM_FFT_SIZE;
  const hop = STEM_HOP_SIZE;
  const pad = n;
  const half = n >> 1;
  const binHz = sampleRate / n;

  // sqrt-Hann и в анализе, и в синтезе: сумма квадратов соседних окон
  // (перекрытие 50 %) равна единице, но нормировщик всё равно считаем —
  // на краях трека он спасает от провала громкости.
  const window = new Float64Array(n);
  for (let i = 0; i < n; i += 1) {
    window[i] = Math.sqrt(0.5 * (1 - Math.cos((TAU * i) / n)));
  }

  const table = makeFftTable(n);
  // В одном комплексном БПФ упакованы оба вещественных канала:
  // z[n] = left[n] + i * right[n].
  const re = new Float64Array(n);
  const im = new Float64Array(n);
  // Спектр вокала (моно, поэтому один канал).
  const outRe = new Float64Array(n);
  const outIm = new Float64Array(n);
  // Накопитель overlap-add для вокала и нормировщик окна.
  const acc = new Float64Array(n);
  const norm = new Float64Array(n);

  let vocalsChunk = new Int16Array(OUTPUT_CHUNK_FRAMES * 2);
  let instChunk = new Int16Array(OUTPUT_CHUNK_FRAMES * 2);
  let chunkPos = 0;
  // Готовые чанки сразу заворачиваем в Blob и отпускаем typed-массив:
  // браузер хранит байты отдельно от JS-кучи, и пиковое потребление памяти
  // не удваивается на сборке итоговых файлов.
  const vocalsParts: Blob[] = [];
  const instParts: Blob[] = [];
  let dataBytes = 0;
  const flushChunk = (): void => {
    if (chunkPos === 0) {
      return;
    }
    const bytes = chunkPos * 2 * Int16Array.BYTES_PER_ELEMENT;
    dataBytes += bytes;
    vocalsParts.push(
      new Blob([
        new Uint8Array(
          vocalsChunk.buffer,
          vocalsChunk.byteOffset,
          bytes,
        ),
      ]),
    );
    instParts.push(
      new Blob([new Uint8Array(instChunk.buffer, instChunk.byteOffset, bytes)]),
    );
  };

  const frameCount = Math.floor((pad + length - 1) / hop) + 1;
  let lastProgress = -1;
  const report = (fraction: number) => {
    if (!hooks.onProgress) {
      return;
    }
    const clamped = Math.min(1, Math.max(0, fraction));
    if (lastProgress < 0 || clamped - lastProgress >= PROGRESS_STEP || clamped >= 1) {
      lastProgress = clamped;
      hooks.onProgress(clamped);
    }
  };

  const clock = () =>
    typeof performance !== "undefined" ? performance.now() : Date.now();
  let sliceStart = clock();
  report(0);

  for (let frame = 0; frame < frameCount; frame += 1) {
    if (hooks.isCancelled?.()) {
      throw new StemCancelledError();
    }
    const base = frame * hop - pad;
    if (base >= 0 && base + n <= length) {
      for (let i = 0; i < n; i += 1) {
        const w = window[i];
        const index = base + i;
        re[i] = left[index] * w;
        im[i] = right[index] * w;
      }
    } else {
      re.fill(0);
      im.fill(0);
      const from = Math.max(0, -base);
      const to = Math.min(n, length - base);
      if (from < to) {
        for (let i = from; i < to; i += 1) {
          const w = window[i];
          const index = base + i;
          re[i] = left[index] * w;
          im[i] = right[index] * w;
        }
      }
    }

    fft(re, im, false, table);

    for (let k = 0; k <= half; k += 1) {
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
      // Mid = (L + R)/2, Side = (L - R)/2.
      const mR = 0.5 * (lR + rR);
      const mI = 0.5 * (lI + rI);
      const sR = 0.5 * (lR - rR);
      const sI = 0.5 * (lI - rI);

      const l2 = lR * lR + lI * lI;
      const r2 = rR * rR + rI * rI;
      const energy = l2 + r2;
      let coherence = 0;
      if (energy > 1e-20) {
        const corr = (2 * (lR * rR + lI * rI)) / energy;
        if (corr > 0) {
          coherence = corr > 1 ? 1 : corr;
        }
      }
      const magM = Math.sqrt(mR * mR + mI * mI);
      const magS = Math.sqrt(sR * sR + sI * sI);
      const ratio = magS / (magM + 1e-12);
      let center = coherence * (1 - ratio);
      if (center < 0) {
        center = 0;
      } else if (center > 1) {
        center = 1;
      }
      const frequency = k * binHz;
      const low = smoothStep(LOW_START_HZ, LOW_END_HZ, frequency);
      const high = 1 - smoothStep(HIGH_START_HZ, HIGH_END_HZ, frequency);
      const mask = center * low * high;
      const vR = mR * mask;
      const vI = mI * mask;
      outRe[k] = vR;
      outIm[k] = vI;
      if (k > 0 && k < half) {
        outRe[n - k] = vR;
        outIm[n - k] = -vI;
      }
    }
    outIm[0] = 0;
    outIm[half] = 0;

    fft(outRe, outIm, true, table);

    for (let i = 0; i < n; i += 1) {
      const w = window[i];
      acc[i] += outRe[i] * w;
      norm[i] += w * w;
    }

    // Первые `hop` отсчётов накопителя уже собраны полностью: будущие кадры
    // начнутся правее и в них не попадут.
    const virtualStart = frame * hop - pad;
    for (let i = 0; i < hop; i += 1) {
      const index = virtualStart + i;
      if (index < 0 || index >= length) {
        continue;
      }
      const total = norm[i];
      const vocal = total > 1e-8 ? acc[i] / total : 0;
      const instLeft = left[index] - vocal;
      const instRight = right[index] - vocal;
      const offset = chunkPos * 2;
      const vocalPcm = toPcm16(vocal);
      vocalsChunk[offset] = vocalPcm;
      vocalsChunk[offset + 1] = vocalPcm;
      instChunk[offset] = toPcm16(instLeft);
      instChunk[offset + 1] = toPcm16(instRight);
      chunkPos += 1;
      if (chunkPos === OUTPUT_CHUNK_FRAMES) {
        flushChunk();
        vocalsChunk = new Int16Array(OUTPUT_CHUNK_FRAMES * 2);
        instChunk = new Int16Array(OUTPUT_CHUNK_FRAMES * 2);
        chunkPos = 0;
      }
    }

    acc.copyWithin(0, hop);
    acc.fill(0, n - hop);
    norm.copyWithin(0, hop);
    norm.fill(0, n - hop);

    if ((frame & 7) === 7) {
      const now = clock();
      if (now - sliceStart >= SLICE_MS) {
        report((frame + 1) / frameCount);
        // Уступаем браузеру: он успевает перерисовать кадр и обработать
        // нажатия, а отмена сработает на следующей проверке.
        await new Promise<void>((resolve) => {
          globalThis.setTimeout(resolve, 0);
        });
        sliceStart = clock();
      }
    }
  }

  flushChunk();
  report(1);

  const duration = length / sampleRate;
  return {
    vocals: encodeWavPcm16(vocalsParts, dataBytes, sampleRate),
    instrumental: encodeWavPcm16(instParts, dataBytes, sampleRate),
    duration,
  };
}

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
