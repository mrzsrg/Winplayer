import { describe, expect, it } from "vitest";

import {
  STEM_BINS,
  STEM_FFT_SIZE,
  STEM_SAMPLE_RATE,
  StemCancelledError,
  renderStemsWith,
  separateChunk,
  separateTrack,
  stemExportBaseName,
  type StemChunkProcessor,
  type StemInference,
  type StereoAudioSource,
} from "../src/stems";

/** Простой стерео-буфер для проверки пайплайна без Web Audio. */
function makeSource(
  left: Float32Array,
  right: Float32Array,
  sampleRate = 44100,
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
  // Частоты точно в бины STFT: меньше утечки при проверке полосы.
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

/** Подставная модель: выбирает заданные бины по обоим каналам. */
function bandInference(
  select: (bin: number) => boolean,
): StemInference {
  const bins = STEM_BINS;
  return async (magnitudes, frames) => {
    const result = new Float32Array(magnitudes.length);
    const rightBase = bins * frames;
    for (let k = 0; k < bins; k += 1) {
      if (!select(k)) {
        continue;
      }
      const start = k * frames;
      const end = start + frames;
      result.set(magnitudes.subarray(start, end), start);
      result.set(
        magnitudes.subarray(rightBase + start, rightBase + end),
        rightBase + start,
      );
    }
    return result;
  };
}

const identityInference: StemInference = async (magnitudes) =>
  magnitudes.slice();

function processorWith(infer: StemInference): StemChunkProcessor {
  return (left, right, hooks) =>
    separateChunk(left, right, infer, hooks);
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

describe("нейросетевое разделение на стемы", () => {
  it("identity-маска точно восстанавливает микс (STFT → маска → iSTFT)", async () => {
    const length = 8192;
    const left = new Float32Array(length);
    const right = new Float32Array(length);
    for (let i = 0; i < length; i += 1) {
      const t = i / STEM_SAMPLE_RATE;
      left[i] =
        0.3 * Math.sin(2 * Math.PI * 440 * t) +
        0.15 * Math.cos(2 * Math.PI * 1500 * t);
      right[i] =
        0.25 * Math.sin(2 * Math.PI * 660 * t) -
        0.1 * Math.sin(2 * Math.PI * 2200 * t);
    }
    const pair = await renderStemsWith(
      makeSource(left, right),
      processorWith(identityInference),
    );
    expect(pair.duration).toBeCloseTo(length / STEM_SAMPLE_RATE, 6);
    const vocals = await readWav(pair.vocals);
    const inst = await readWav(pair.instrumental);

    let vocalError = 0;
    let instEnergy = 0;
    let mixEnergy = 0;
    for (let i = 0; i < length; i += 1) {
      for (let channel = 0; channel < 2; channel += 1) {
        const original = channel === 0 ? left[i] : right[i];
        const v = vocals.data[i * 2 + channel] / 32768;
        const other = inst.data[i * 2 + channel] / 32768;
        vocalError += (v - original) ** 2;
        instEnergy += other * other;
        mixEnergy += original * original;
      }
    }
    expect(Math.sqrt(vocalError / mixEnergy)).toBeLessThan(0.002);
    expect(Math.sqrt(instEnergy / mixEnergy)).toBeLessThan(0.002);
  });

  it("маска забирает выбранную полосу в вокал, инструментал = микс − вокал", async () => {
    const { left, right } = makeTones(16384);
    const pair = await renderStemsWith(
      makeSource(left, right),
      processorWith(bandInference((bin) => bin >= 98 && bin <= 102)),
    );
    const vocals = await readWav(pair.vocals);
    const inst = await readWav(pair.instrumental);

    const from = STEM_FFT_SIZE;
    const to = 16384 - STEM_FFT_SIZE;
    // Первый тон остался в вокале.
    expect(rms(vocals.data, from, to, 0)).toBeGreaterThan(0.2);
    expect(rms(vocals.data, from, to, 1)).toBeGreaterThan(0.15);
    // Второй тон (бины 300) ушёл в инструментал.
    expect(rms(inst.data, from, to, 0)).toBeGreaterThan(0.12);
    // Сумма стемов совпадает с исходным миксом с точностью PCM16.
    let error = 0;
    let energy = 0;
    for (let i = 0; i < 16384; i += 1) {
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
    const length = STEM_SAMPLE_RATE; // 1 секунда
    const { left, right } = makeTones(length);
    const segments: number[] = [];
    const processor = processorWith(identityInference);
    const result = await separateTrack(
      makeSource(left, right),
      processor,
      {
        onPcm: (_vocals, _inst, frames) => {
          segments.push(frames);
        },
      },
      { chunkSeconds: 0.25, overlapSeconds: 0.05 },
    );
    expect(result.frames).toBe(length);
    expect(segments.length).toBeGreaterThan(1);
    expect(segments.reduce((sum, frames) => sum + frames, 0)).toBe(length);
  });

  it("кроссфейд на стыках кусков не даёт провалов и щелчков", async () => {
    const length = STEM_SAMPLE_RATE;
    const left = new Float32Array(length).fill(0.25);
    const right = new Float32Array(length).fill(-0.2);
    const pair = await renderStemsWith(
      makeSource(left, right),
      processorWith(identityInference),
      {},
      { chunkSeconds: 0.25, overlapSeconds: 0.05 },
    );
    const vocals = await readWav(pair.vocals);
    expect(vocals.data.length).toBe(length * 2);
    let maxError = 0;
    for (let i = 0; i < length; i += 1) {
      const l = Math.abs(vocals.data[i * 2] / 32768 - 0.25);
      const r = Math.abs(vocals.data[i * 2 + 1] / 32768 + 0.2);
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
      processorWith(identityInference),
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
    const length = STEM_SAMPLE_RATE;
    const left = new Float32Array(length).fill(0.1);
    const right = new Float32Array(length).fill(0.1);
    const progress: number[] = [];
    let cancelled = false;

    await expect(
      renderStemsWith(
        makeSource(left, right),
        processorWith(identityInference),
        {
          onProgress: (fraction) => {
            progress.push(fraction);
            if (fraction >= 0.1) {
              cancelled = true;
            }
          },
          isCancelled: () => cancelled,
        },
        { chunkSeconds: 0.25, overlapSeconds: 0.05 },
      ),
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
        isCancelled: () => cancelled,
        onProgress: (fraction) => {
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
