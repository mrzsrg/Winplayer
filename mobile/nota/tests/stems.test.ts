import { describe, expect, it } from "vitest";

import {
  STEM_CHUNK_SIZE,
  STEM_COMPENSATE,
  STEM_FFT_SIZE,
  STEM_FRAMES,
  STEM_FREQ_BINS,
  STEM_MAX_SECONDS,
  STEM_SAMPLE_RATE,
  STEM_STEP,
  STEM_TRIM,
  StemCancelledError,
  renderStemsWith,
  separateChunk,
  separateTrack,
  stemExportBaseName,
  validateStereoSource,
  type StemChunkProcessor,
  type StemInference,
  type StereoAudioSource,
} from "../src/stems";

/** Простой стерео-буфер для проверки пайплайна без Web Audio. */
function makeSource(
  left: Float32Array,
  right: Float32Array,
  sampleRate = STEM_SAMPLE_RATE,
): StereoAudioSource {
  return {
    sampleRate,
    length: left.length,
    numberOfChannels: 2,
    getChannelData: (channel: number) => (channel === 0 ? left : right),
  };
}

function makeTones(
  length: number,
  sampleRate = STEM_SAMPLE_RATE,
): { left: Float32Array; right: Float32Array; hz: [number, number] } {
  const left = new Float32Array(length);
  const right = new Float32Array(length);
  // Частоты точно в бины БПФ 7680 — без утечки при проверке полосы.
  const binHz = sampleRate / STEM_FFT_SIZE;
  const hz: [number, number] = [100 * binHz, 300 * binHz];
  for (let i = 0; i < length; i += 1) {
    const t = i / sampleRate;
    const first = Math.sin(2 * Math.PI * hz[0] * t);
    const second = Math.sin(2 * Math.PI * hz[1] * t);
    left[i] = 0.4 * first + 0.25 * second;
    right[i] = 0.3 * first + 0.2 * second;
  }
  return { left, right, hz };
}

/**
 * Подставная модель MDX-Net: копирует из комплексного спектра микса
 * `[4, 3072, 64]` заданные бины (real/imag обоих каналов) в вокал.
 */
function bandInference(select: (bin: number) => boolean): StemInference {
  const plane = STEM_FREQ_BINS * STEM_FRAMES;
  return async (spectrum) => {
    const result = new Float32Array(spectrum.length);
    for (let k = 0; k < STEM_FREQ_BINS; k += 1) {
      if (!select(k)) {
        continue;
      }
      const start = k * STEM_FRAMES;
      const end = start + STEM_FRAMES;
      for (let channel = 0; channel < 4; channel += 1) {
        const offset = channel * plane;
        result.set(spectrum.subarray(offset + start, offset + end), offset + start);
      }
    }
    return result;
  };
}

const identityInference: StemInference = async (spectrum) => spectrum.slice();

const passthroughProcessor: StemChunkProcessor = async (left, right) => ({
  left: left.slice(),
  right: right.slice(),
});

function processorWith(infer: StemInference): StemChunkProcessor {
  return (left, right, hooks) => separateChunk(left, right, infer, hooks);
}

async function readWav(
  blob: Blob,
): Promise<{ header: DataView; data: Int16Array }> {
  const buffer = await blob.arrayBuffer();
  const header = new DataView(buffer);
  const data = new Int16Array(buffer.slice(44));
  return { header, data };
}

function rms(
  data: Int16Array,
  from: number,
  to: number,
  channel: number,
): number {
  let sum = 0;
  let count = 0;
  for (let frame = from; frame < to; frame += 1) {
    const value = data[frame * 2 + channel] / 32768;
    sum += value * value;
    count += 1;
  }
  return Math.sqrt(sum / count);
}

function rmsFloat(values: Float32Array, from = 0, to = values.length): number {
  let sum = 0;
  for (let i = from; i < to; i += 1) {
    sum += values[i] * values[i];
  }
  return Math.sqrt(sum / Math.max(1, to - from));
}

describe("нейросетевое разделение на стемы (MDX-Net)", () => {
  it("раскладка спектра [4, 3072, 64]: L/R real/imag, первые 3 бина нули, iSTFT возвращает сигнал", async () => {
    const left = new Float32Array(STEM_CHUNK_SIZE);
    const right = new Float32Array(STEM_CHUNK_SIZE);
    const binLeft = 100;
    const binRight = 300;
    const ampLeft = 0.5;
    const ampRight = 0.25;
    for (let i = 0; i < STEM_CHUNK_SIZE; i += 1) {
      left[i] = ampLeft * Math.cos((2 * Math.PI * binLeft * i) / STEM_FFT_SIZE);
      right[i] = ampRight * Math.cos((2 * Math.PI * binRight * i) / STEM_FFT_SIZE);
    }
    let captured: Float32Array | null = null;
    const infer: StemInference = async (spectrum) => {
      captured = spectrum.slice();
      return spectrum;
    };
    const result = await separateChunk(left, right, infer);
    expect(captured).not.toBeNull();
    const spectrum = captured!;
    const plane = STEM_FREQ_BINS * STEM_FRAMES;
    expect(spectrum.length).toBe(4 * plane);

    // Первые три бина всех четырёх каналов моделью не используются.
    let lowBins = 0;
    for (let channel = 0; channel < 4; channel += 1) {
      for (let k = 0; k < 3; k += 1) {
        const start = channel * plane + k * STEM_FRAMES;
        for (let t = 0; t < STEM_FRAMES; t += 1) {
          lowBins = Math.max(lowBins, Math.abs(spectrum[start + t]));
        }
      }
    }
    expect(lowBins).toBe(0);

    // Косинус с окном Ханна на точном бине: пик A · N / 4.
    const expectedLeft = (ampLeft * STEM_FFT_SIZE) / 4;
    const expectedRight = (ampRight * STEM_FFT_SIZE) / 4;
    for (const frame of [0, STEM_FRAMES / 2]) {
      const idxLeft = binLeft * STEM_FRAMES + frame;
      const idxRight = binRight * STEM_FRAMES + frame;
      const magLeft = Math.hypot(spectrum[idxLeft], spectrum[plane + idxLeft]);
      const magRight = Math.hypot(
        spectrum[2 * plane + idxRight],
        spectrum[3 * plane + idxRight],
      );
      expect(Math.abs(magLeft - expectedLeft)).toBeLessThan(1);
      expect(Math.abs(magRight - expectedRight)).toBeLessThan(1);
      // Каналы независимы: чужой канал в этом бине молчит.
      const crossLeft = Math.hypot(
        spectrum[2 * plane + idxLeft],
        spectrum[3 * plane + idxLeft],
      );
      const crossRight = Math.hypot(
        spectrum[idxRight],
        spectrum[plane + idxRight],
      );
      expect(crossLeft).toBeLessThan(0.05);
      expect(crossRight).toBeLessThan(0.05);
    }

    // identity-модель возвращает тот же спектр — iSTFT собирает исходник.
    const leftError = new Float32Array(STEM_CHUNK_SIZE);
    const rightError = new Float32Array(STEM_CHUNK_SIZE);
    for (let i = 0; i < STEM_CHUNK_SIZE; i += 1) {
      leftError[i] = result.left[i] - left[i];
      rightError[i] = result.right[i] - right[i];
    }
    expect(rmsFloat(leftError) / rmsFloat(left)).toBeLessThan(0.002);
    expect(rmsFloat(rightError) / rmsFloat(right)).toBeLessThan(0.002);
  });

  it("модель забирает выбранную полосу в вокал, инструментал = микс − вокал", async () => {
    const length = 16384;
    const { left, right } = makeTones(length);
    const pair = await renderStemsWith(
      makeSource(left, right),
      processorWith(bandInference((bin) => bin >= 98 && bin <= 102)),
    );
    const vocals = await readWav(pair.vocals);
    const inst = await readWav(pair.instrumental);

    const from = STEM_TRIM;
    const to = length - STEM_TRIM;
    // Первый тон остался в вокале (с компенсацией громкости).
    expect(rms(vocals.data, from, to, 0)).toBeGreaterThan(0.2);
    expect(rms(vocals.data, from, to, 1)).toBeGreaterThan(0.15);
    // Второй тон (бин 300) ушёл в инструментал.
    expect(rms(inst.data, from, to, 0)).toBeGreaterThan(0.12);
    // Сумма стемов совпадает с исходным миксом с точностью PCM16.
    let error = 0;
    let energy = 0;
    for (let i = 0; i < length; i += 1) {
      for (let channel = 0; channel < 2; channel += 1) {
        const original = channel === 0 ? left[i] : right[i];
        const v = vocals.data[i * 2 + channel] / 32768;
        const other = inst.data[i * 2 + channel] / 32768;
        error += (v + other - original) ** 2;
        energy += original * original;
      }
    }
    expect(Math.sqrt(error / energy)).toBeLessThan(0.01);
  });

  it("склеивает куски с перекрытием без потери отсчётов", async () => {
    const length = 200000; // больше шага куска: перекрытие реально склеивается
    const left = new Float32Array(length).fill(0.1);
    const right = new Float32Array(length).fill(0.1);
    const segments: number[] = [];
    const zeroProcessor: StemChunkProcessor = async () => ({
      left: new Float32Array(STEM_CHUNK_SIZE),
      right: new Float32Array(STEM_CHUNK_SIZE),
    });
    const result = await separateTrack(
      makeSource(left, right),
      zeroProcessor,
      {
        onPcm: (_vocals, _inst, frames) => {
          segments.push(frames);
        },
      },
    );
    expect(result.frames).toBe(length);
    expect(result.duration).toBeCloseTo(length / STEM_SAMPLE_RATE, 6);
    expect(segments.length).toBeGreaterThan(1);
    expect(segments.reduce((sum, frames) => sum + frames, 0)).toBe(length);
    expect(segments[0]).toBe(STEM_STEP - STEM_TRIM);
  });

  it("кроссфейд на стыках кусков не даёт провалов и щелчков", async () => {
    const length = 200000;
    const left = new Float32Array(length).fill(0.25);
    const right = new Float32Array(length).fill(-0.2);
    const pair = await renderStemsWith(
      makeSource(left, right),
      passthroughProcessor,
    );
    const vocals = await readWav(pair.vocals);
    expect(vocals.data.length).toBe(length * 2);
    let maxError = 0;
    for (let i = 0; i < length; i += 1) {
      const expectedLeft = 0.25 * STEM_COMPENSATE;
      const expectedRight = -0.2 * STEM_COMPENSATE;
      const l = Math.abs(vocals.data[i * 2] / 32768 - expectedLeft);
      const r = Math.abs(vocals.data[i * 2 + 1] / 32768 - expectedRight);
      maxError = Math.max(maxError, l, r);
    }
    expect(maxError).toBeLessThan(0.001);
  });

  it("пишет корректный WAV-заголовок PCM16 stereo на 44,1 кГц", async () => {
    const length = 2048;
    const left = new Float32Array(length).fill(0.25);
    const right = new Float32Array(length).fill(-0.25);
    const pair = await renderStemsWith(
      makeSource(left, right, 48000),
      passthroughProcessor,
    );
    const frames = Math.round((length * STEM_SAMPLE_RATE) / 48000);
    const { header } = await readWav(pair.vocals);
    const text = (offset: number, size: number) =>
      String.fromCharCode(...new Uint8Array(header.buffer, offset, size));

    expect(text(0, 4)).toBe("RIFF");
    expect(text(8, 4)).toBe("WAVE");
    expect(text(12, 4)).toBe("fmt ");
    expect(text(36, 4)).toBe("data");
    expect(header.getUint16(20, true)).toBe(1);
    expect(header.getUint16(22, true)).toBe(2);
    expect(header.getUint32(24, true)).toBe(STEM_SAMPLE_RATE);
    expect(header.getUint32(28, true)).toBe(STEM_SAMPLE_RATE * 4);
    expect(header.getUint16(32, true)).toBe(4);
    expect(header.getUint16(34, true)).toBe(16);
    expect(header.getUint32(40, true)).toBe(frames * 2 * 2);
    expect(pair.vocals.type).toBe("audio/wav");
    expect(pair.vocals.size).toBe(44 + frames * 4);
    expect(pair.instrumental.size).toBe(44 + frames * 4);
  });

  it("сообщает прогресс и отменяется по флагу", async () => {
    const length = 200000;
    const left = new Float32Array(length).fill(0.1);
    const right = new Float32Array(length).fill(0.1);
    const progress: number[] = [];
    let cancelled = false;
    const reportingProcessor: StemChunkProcessor = async (chunkLeft, chunkRight, hooks) => {
      hooks?.onProgress?.(0.5);
      return { left: chunkLeft.slice(), right: chunkRight.slice() };
    };

    await expect(
      renderStemsWith(makeSource(left, right), reportingProcessor, {
        onProgress: (fraction) => {
          progress.push(fraction);
          if (fraction >= 0.5) {
            cancelled = true;
          }
        },
        isCancelled: () => cancelled,
      }),
    ).rejects.toBeInstanceOf(StemCancelledError);
    expect(progress[0]).toBe(0);
    expect(progress.some((value) => value > 0)).toBe(true);
  });

  it("отменяется внутри куска, если процессор проверяет флаг", async () => {
    const length = 4096;
    const left = new Float32Array(length).fill(0.1);
    const right = new Float32Array(length).fill(0.1);
    let cancelled = false;
    const processor: StemChunkProcessor = (chunkLeft, chunkRight, hooks) =>
      separateChunk(chunkLeft, chunkRight, identityInference, {
        isCancelled: () => cancelled || (hooks?.isCancelled?.() ?? false),
        onProgress: (fraction) => {
          hooks?.onProgress?.(fraction);
          if (fraction > 0.4) {
            cancelled = true;
          }
        },
      });
    await expect(
      renderStemsWith(makeSource(left, right), processor, {
        isCancelled: () => cancelled,
      }),
    ).rejects.toBeInstanceOf(StemCancelledError);
  });

  it("проверяет длительность, пустой трек и частоту дискретизации", () => {
    const ok = new Float32Array(600);
    expect(
      validateStereoSource(makeSource(ok, ok, 1)),
    ).toEqual({ duration: 600, frames: 600 });
    const long = new Float32Array(STEM_MAX_SECONDS + 11);
    expect(() => validateStereoSource(makeSource(long, long, 1))).toThrow(
      /10 минут/,
    );
    expect(() =>
      validateStereoSource(makeSource(new Float32Array(0), new Float32Array(0))),
    ).toThrow(/пустой/);
    expect(() =>
      validateStereoSource(makeSource(new Float32Array(10), new Float32Array(10), 0)),
    ).toThrow(/частот/);
    expect(() =>
      validateStereoSource(makeSource(new Float32Array(10), new Float32Array(10), -1)),
    ).toThrow(/частот/);
  });

  it("чистит имя трека для файлов вокала и инструментала", () => {
    expect(stemExportBaseName("Песня: лето/2026?")).toBe(
      "Песня_ лето_2026_",
    );
    expect(stemExportBaseName("track.mp3")).toBe("track");
    expect(stemExportBaseName("  ...  ")).toBe("track");
    expect(stemExportBaseName("")).toBe("track");
    expect(stemExportBaseName("a<b>c|d\\e\"f*g")).toBe("a_b_c_d_e_f_g");
  });
});
