//! Быстрое разделение трека на вокал и инструментал на устройстве.
//!
//! Нейросеть на iPhone не тянем: для мгновенного результата используется
//! классический DSP без модели. Вокал в обычном миксе стоит по центру
//! стереопанорамы, поэтому в каждом кадре STFT оцениваем «центральность»
//! каждой частоты (когерентность L/R со сглаживанием по времени и соседним
//! бинам) и отделяем гармоническое от перкуссионного (HPSS медианными
//! фильтрами по времени и частоте). Маски для двух стемов асимметричные:
//! вокал берёт только уверенный центр и гармонику (меньше инструментов),
//! а из инструментала агрессивнее вычитается центровая гармоника (меньше
//! остаточного вокала), при этом центр перкуссии остаётся в инструментале.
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
const LOW_START_HZ = 110;
const LOW_END_HZ = 210;
const HIGH_START_HZ = 11000;
const HIGH_END_HZ = 14500;

/** Полуширина медианного фильтра HPSS: 7 кадров (~160 мс) и 7 бинов (~150 Гц). */
const HPSS_RADIUS = 3;
/** Кольцо кадров для HPSS: текущий кадр плюс по 3 кадра с каждой стороны. */
const RING_SIZE = HPSS_RADIUS * 2 + 1;
/** Доля нового кадра в сглаживании пространственной статистики L/R. */
const SPATIAL_TIME_BLEND = 0.6;
/** Полуширина сглаживания когерентности по частоте (соседние бины). */
const SPATIAL_FREQ_RADIUS = 1;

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

/** Медиана семи значений: сортировочная сеть из 16 сравнений, без аллокаций. */
function median7(a: number, b: number, c: number, d: number, e: number, f: number, g: number): number {
  let x0 = a;
  let x1 = b;
  let x2 = c;
  let x3 = d;
  let x4 = e;
  let x5 = f;
  let x6 = g;
  if (x0 > x6) {
    const t = x0;
    x0 = x6;
    x6 = t;
  }
  if (x2 > x3) {
    const t = x2;
    x2 = x3;
    x3 = t;
  }
  if (x4 > x5) {
    const t = x4;
    x4 = x5;
    x5 = t;
  }
  if (x0 > x2) {
    const t = x0;
    x0 = x2;
    x2 = t;
  }
  if (x1 > x4) {
    const t = x1;
    x1 = x4;
    x4 = t;
  }
  if (x3 > x6) {
    const t = x3;
    x3 = x6;
    x6 = t;
  }
  if (x0 > x1) {
    const t = x0;
    x0 = x1;
    x1 = t;
  }
  if (x2 > x5) {
    const t = x2;
    x2 = x5;
    x5 = t;
  }
  if (x3 > x4) {
    const t = x3;
    x3 = x4;
    x4 = t;
  }
  if (x1 > x2) {
    const t = x1;
    x1 = x2;
    x2 = t;
  }
  if (x4 > x6) {
    const t = x4;
    x4 = x6;
    x6 = t;
  }
  if (x2 > x3) {
    const t = x2;
    x2 = x3;
    x3 = t;
  }
  if (x4 > x5) {
    const t = x4;
    x4 = x5;
    x5 = t;
  }
  if (x1 > x2) {
    const t = x1;
    x1 = x2;
    x2 = t;
  }
  if (x3 > x4) {
    const t = x3;
    x3 = x4;
    x4 = t;
  }
  if (x5 > x6) {
    const t = x5;
    x5 = x6;
    x6 = t;
  }
  return x3;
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
 * считается центром целиком, поэтому его вокал — это гармоника в
 * голосовой полосе, а инструментал — остаток (перкуссия и низ).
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
  const bins = half + 1;
  const binHz = sampleRate / n;

  // sqrt-Hann и в анализе, и в синтезе: сумма квадратов соседних окон
  // (перекрытие 50 %) равна единице, но нормировщик всё равно считаем —
  // на краях трека он спасает от провала громкости.
  const window = new Float64Array(n);
  for (let i = 0; i < n; i += 1) {
    window[i] = Math.sqrt(0.5 * (1 - Math.cos((TAU * i) / n)));
  }

  // Вес голосовой полосы по частоте: плавные края без щелчков на границах.
  const bandWeight = new Float64Array(bins);
  for (let k = 0; k < bins; k += 1) {
    const frequency = k * binHz;
    const low = smoothStep(LOW_START_HZ, LOW_END_HZ, frequency);
    const high = 1 - smoothStep(HIGH_START_HZ, HIGH_END_HZ, frequency);
    bandWeight[k] = low * high;
  }

  const table = makeFftTable(n);
  // В одном комплексном БПФ упакованы оба вещественных канала:
  // z[n] = left[n] + i * right[n].
  const re = new Float64Array(n);
  const im = new Float64Array(n);
  // Спектры двух стемов: вокал (мягкая маска) и то, что вычитаем из микса
  // для инструментала (агрессивная маска). Оба — моно, по центру.
  const vocRe = new Float64Array(n);
  const vocIm = new Float64Array(n);
  const remRe = new Float64Array(n);
  const remIm = new Float64Array(n);
  // Накопители overlap-add для вокала и вычитаемой центральной части.
  const accVocal = new Float64Array(n);
  const accRemove = new Float64Array(n);
  const norm = new Float64Array(n);

  // Кольцо кадров для HPSS (медиана по времени) и пространственной оценки.
  const ringMag: Float32Array[] = [];
  const ringCenter: Float32Array[] = [];
  const ringMidRe: Float32Array[] = [];
  const ringMidIm: Float32Array[] = [];
  for (let slot = 0; slot < RING_SIZE; slot += 1) {
    ringMag.push(new Float32Array(bins));
    ringCenter.push(new Float32Array(bins));
    ringMidRe.push(new Float32Array(bins));
    ringMidIm.push(new Float32Array(bins));
  }

  // Сглаженная по времени статистика L/R для устойчивой оценки центра.
  const emaCross = new Float64Array(bins);
  const emaLeft = new Float64Array(bins);
  const emaRight = new Float64Array(bins);
  const rawCross = new Float64Array(bins);
  const rawLeft = new Float64Array(bins);
  const rawRight = new Float64Array(bins);
  const keep = 1 - SPATIAL_TIME_BLEND;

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

  /** Разбирает кадр `step` в кольцо спектров: центр, mid и модуль. */
  const analyzeFrame = (step: number): void => {
    const slot = step % RING_SIZE;
    const mag = ringMag[slot];
    const center = ringCenter[slot];
    const midRe = ringMidRe[slot];
    const midIm = ringMidIm[slot];
    if (step >= frameCount) {
      mag.fill(0);
      center.fill(0);
      midRe.fill(0);
      midIm.fill(0);
      return;
    }
    const base = step * hop - pad;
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
      // Mid = (L + R)/2.
      const mR = 0.5 * (lR + rR);
      const mI = 0.5 * (lI + rI);
      midRe[k] = mR;
      midIm[k] = mI;
      mag[k] = Math.sqrt(mR * mR + mI * mI);
      rawCross[k] = lR * rR + lI * rI;
      rawLeft[k] = lR * lR + lI * lI;
      rawRight[k] = rR * rR + rI * rI;
    }

    // Сглаживаем взаимную и собственные энергии по времени: одиночные
    // всплески не должны «перекрашивать» кадр целиком.
    for (let k = 0; k < bins; k += 1) {
      emaCross[k] = emaCross[k] * keep + rawCross[k] * SPATIAL_TIME_BLEND;
      emaLeft[k] = emaLeft[k] * keep + rawLeft[k] * SPATIAL_TIME_BLEND;
      emaRight[k] = emaRight[k] * keep + rawRight[k] * SPATIAL_TIME_BLEND;
    }

    // Когерентность L/R: 1 — точный центр (одинаковые фаза и уровень),
    // 0 — противофаза, несвязанные каналы или сильный перекос панорамы.
    for (let k = 0; k < bins; k += 1) {
      let cross = 0;
      let energyLeft = 0;
      let energyRight = 0;
      let weightSum = 0;
      const kFrom = Math.max(0, k - SPATIAL_FREQ_RADIUS);
      const kTo = Math.min(half, k + SPATIAL_FREQ_RADIUS);
      for (let j = kFrom; j <= kTo; j += 1) {
        const weight = j === k ? 1 : 0.5;
        cross += emaCross[j] * weight;
        energyLeft += emaLeft[j] * weight;
        energyRight += emaRight[j] * weight;
        weightSum += weight;
      }
      const energy = energyLeft + energyRight;
      let coherence = 0;
      if (energy > 1e-20 && weightSum > 0) {
        coherence = (2 * cross) / energy;
        if (coherence < 0) {
          coherence = 0;
        } else if (coherence > 1) {
          coherence = 1;
        }
      }
      center[k] = coherence;
    }
  };

  /** Считает маски HPSS и синтезирует кадр `tOut` в накопители. */
  const synthesizeFrame = (tOut: number): void => {
    const curSlot = tOut % RING_SIZE;
    const curMag = ringMag[curSlot];
    const curCenter = ringCenter[curSlot];
    const curMidRe = ringMidRe[curSlot];
    const curMidIm = ringMidIm[curSlot];
    // Семь кадров вокруг текущего: по времени для гармоники.
    const magM3 = ringMag[(tOut + RING_SIZE - 3) % RING_SIZE];
    const magM2 = ringMag[(tOut + RING_SIZE - 2) % RING_SIZE];
    const magM1 = ringMag[(tOut + RING_SIZE - 1) % RING_SIZE];
    const magP1 = ringMag[(tOut + 1) % RING_SIZE];
    const magP2 = ringMag[(tOut + 2) % RING_SIZE];
    const magP3 = ringMag[(tOut + 3) % RING_SIZE];

    for (let k = 0; k <= half; k += 1) {
      const hMed = median7(
        magM3[k],
        magM2[k],
        magM1[k],
        curMag[k],
        magP1[k],
        magP2[k],
        magP3[k],
      );
      const b0 = k > 3 ? k - 3 : 0;
      const b1 = k > 2 ? k - 2 : 0;
      const b2 = k > 1 ? k - 1 : 0;
      const b3 = k;
      const b4 = k < half - 1 ? k + 1 : half;
      const b5 = k < half - 2 ? k + 2 : half;
      const b6 = k < half - 3 ? k + 3 : half;
      const pMed = median7(
        curMag[b0],
        curMag[b1],
        curMag[b2],
        curMag[b3],
        curMag[b4],
        curMag[b5],
        curMag[b6],
      );
      const h2 = hMed * hMed;
      const p2 = pMed * pMed;
      const harmonic = h2 / (h2 + p2 + 1e-30);

      const spatial = curCenter[k];
      const spatialVocal = smoothStep(0.25, 0.85, spatial);
      const spatialInst = smoothStep(0.04, 0.5, spatial);
      const harmonicInst = smoothStep(0.12, 0.6, harmonic);
      const band = bandWeight[k];
      // Выше ~5 кГц вокал — это шипящие и дыхание, шумоподобные, а не
      // гармоника: не даём HPSS срезать их из вокала, но в инструментале
      // всё равно вычитаем центральный верх (тарелки обычно широкие).
      const hfNoise = smoothStep(4500, 9000, k * binHz);
      const harmonicVocal = harmonic + (1 - harmonic) * hfNoise * 0.45;
      const removeHarmonic = harmonicInst + (1 - harmonicInst) * hfNoise;
      const vocalMask = band * spatialVocal * harmonicVocal;
      const removeMask = band * spatialInst * removeHarmonic;

      const mR = curMidRe[k];
      const mI = curMidIm[k];
      const vR = mR * vocalMask;
      const vI = mI * vocalMask;
      const rR = mR * removeMask;
      const rI = mI * removeMask;
      vocRe[k] = vR;
      vocIm[k] = vI;
      remRe[k] = rR;
      remIm[k] = rI;
      if (k > 0 && k < half) {
        const nk = n - k;
        vocRe[nk] = vR;
        vocIm[nk] = -vI;
        remRe[nk] = rR;
        remIm[nk] = -rI;
      }
    }
    vocIm[0] = 0;
    vocIm[half] = 0;
    remIm[0] = 0;
    remIm[half] = 0;

    fft(vocRe, vocIm, true, table);
    fft(remRe, remIm, true, table);

    for (let i = 0; i < n; i += 1) {
      const w = window[i];
      accVocal[i] += vocRe[i] * w;
      accRemove[i] += remRe[i] * w;
      norm[i] += w * w;
    }

    // Первые `hop` отсчётов накопителя уже собраны полностью: будущие кадры
    // начнутся правее и в них не попадут.
    const virtualStart = tOut * hop - pad;
    for (let i = 0; i < hop; i += 1) {
      const index = virtualStart + i;
      if (index < 0 || index >= length) {
        continue;
      }
      const total = norm[i];
      const vocal = total > 1e-8 ? accVocal[i] / total : 0;
      const removal = total > 1e-8 ? accRemove[i] / total : 0;
      const instLeft = left[index] - removal;
      const instRight = right[index] - removal;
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

    accVocal.copyWithin(0, hop);
    accVocal.fill(0, n - hop);
    accRemove.copyWithin(0, hop);
    accRemove.fill(0, n - hop);
    norm.copyWithin(0, hop);
    norm.fill(0, n - hop);
  };

  // Каждый кадр анализируется один раз; синтез кадра `tOut` идёт, когда
  // готовы и он сам, и три кадра после него (окно медианы HPSS).
  const totalSteps = frameCount + HPSS_RADIUS;
  for (let step = 0; step < totalSteps; step += 1) {
    if (hooks.isCancelled?.()) {
      throw new StemCancelledError();
    }
    analyzeFrame(step);
    if (step < HPSS_RADIUS) {
      continue;
    }
    const tOut = step - HPSS_RADIUS;
    synthesizeFrame(tOut);
    report((tOut + 1) / frameCount);
    if ((tOut & 7) === 7) {
      const now = clock();
      if (now - sliceStart >= SLICE_MS) {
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
