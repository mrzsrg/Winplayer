import { describe, expect, it } from "vitest";

import {
  STEM_FFT_SIZE,
  STEM_HOP_SIZE,
  StemCancelledError,
  renderStems,
  stemExportBaseName,
  type StereoAudioSource,
} from "../src/stems";

function near(actual: number, expected: number, epsilon: number): void {
  expect(Math.abs(actual - expected), `${actual} ≈ ${expected}`).toBeLessThan(
    epsilon,
  );
}

/** Простой стерео-буфер для проверки DSP без Web Audio. */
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

async function readPcm(blob: Blob): Promise<{ header: DataView; data: Int16Array }> {
  const buffer = await blob.arrayBuffer();
  const header = new DataView(buffer);
  const data = new Int16Array(buffer.slice(44));
  return { header, data };
}

describe("разделение на стемы", () => {
  it("вокал остаётся моно, а инструментал сохраняет стерео", async () => {
    const length = STEM_FFT_SIZE * 10;
    const left = new Float32Array(length);
    const right = new Float32Array(length);
    const sampleRate = 44100;
    for (let i = 0; i < length; i += 1) {
      const t = i / sampleRate;
      // Центр (вокал) + разнесённые по панораме инструменты.
      const center = 0.3 * Math.sin(2 * Math.PI * 1000 * t);
      const sideL = 0.2 * Math.sin(2 * Math.PI * 2500 * t);
      const sideR = 0.2 * Math.sin(2 * Math.PI * 3500 * t);
      left[i] = center + sideL;
      right[i] = center + sideR;
    }

    const pair = await renderStems(makeSource(left, right));
    expect(pair.duration).toBeCloseTo(length / sampleRate, 6);
    const vocals = await readPcm(pair.vocals);
    const inst = await readPcm(pair.instrumental);

    expect(vocals.data.length).toBe(length * 2);
    expect(inst.data.length).toBe(length * 2);
    let stereoDiff = 0;
    const from = STEM_FFT_SIZE * 2;
    const to = length - STEM_FFT_SIZE * 2;
    for (let frame = from; frame < to; frame += 1) {
      const vL = vocals.data[frame * 2];
      const vR = vocals.data[frame * 2 + 1];
      // Вокал — моно: оба канала совпадают.
      expect(vL).toBe(vR);
      const iL = inst.data[frame * 2] / 32768;
      const iR = inst.data[frame * 2 + 1] / 32768;
      stereoDiff += Math.abs(iL - iR);
    }
    // Инструментал не схлопнут в моно: боковые инструменты на месте.
    expect(stereoDiff / (to - from)).toBeGreaterThan(0.1);
  });

  it("перкуссию по центру оставляет в инструментале, а гармонику — в вокале", async () => {
    const length = STEM_FFT_SIZE * 24;
    const sampleRate = 44100;
    const left = new Float32Array(length);
    const right = new Float32Array(length);
    const toneHz = (47 * sampleRate) / STEM_FFT_SIZE;
    let seed = 123456789;
    const noise = () => {
      seed = (seed * 1103515245 + 12345) & 0x7fffffff;
      return (seed / 0x7fffffff) * 2 - 1;
    };
    for (let i = 0; i < length; i += 1) {
      const tone = 0.25 * Math.sin((2 * Math.PI * toneHz * i) / sampleRate);
      left[i] = tone;
      right[i] = tone;
    }
    // Короткие шумовые всплески строго по центру — как бочка/снейр.
    for (const start of [9000, 18000, 27000, 36000]) {
      for (let i = 0; i < 512; i += 1) {
        const burst = 0.4 * noise();
        left[start + i] += burst;
        right[start + i] += burst;
      }
    }

    const pair = await renderStems(makeSource(left, right));
    const vocals = await readPcm(pair.vocals);
    const inst = await readPcm(pair.instrumental);
    const rms = (
      data: Int16Array,
      from: number,
      to: number,
      channel: number,
    ): number => {
      let sum = 0;
      for (let frame = from; frame < to; frame += 1) {
        const value = data[frame * 2 + channel] / 32768;
        sum += value * value;
      }
      return Math.sqrt(sum / (to - from));
    };

    // Окно всплеска против окна чистого тона между всплесками.
    const burstFrom = 18000;
    const burstTo = 18512;
    const quietFrom = 15000;
    const quietTo = 15512;
    const vocalBurst = rms(vocals.data, burstFrom, burstTo, 0);
    const vocalQuiet = rms(vocals.data, quietFrom, quietTo, 0);
    const instBurst = rms(inst.data, burstFrom, burstTo, 0);
    const instQuiet = rms(inst.data, quietFrom, quietTo, 0);
    // Гармонический тон остался в вокале, всплеск почти не пролез.
    expect(vocalBurst / vocalQuiet).toBeLessThan(1.3);
    // Всплеск остался в инструментале и заметно громче остатка тона.
    expect(instBurst).toBeGreaterThan(0.08);
    expect(instBurst / (instQuiet + 1e-6)).toBeGreaterThan(4);
  });

  it("забирает центральный тон в вокал, а боковые — в инструментал", async () => {
    const length = STEM_FFT_SIZE * 12;
    const sampleRate = 44100;
    const left = new Float32Array(length);
    const right = new Float32Array(length);
    // Точное попадание в бины, чтобы не мешала утечка спектра.
    const centerHz = (47 * sampleRate) / STEM_FFT_SIZE;
    const sideHz = (116 * sampleRate) / STEM_FFT_SIZE;
    const tone = (hz: number, amplitude: number) => (i: number) =>
      amplitude * Math.sin((2 * Math.PI * hz * i) / sampleRate);

    // Центр: тон в фазе в обоих каналах. Боковой тон: в левом канале +,
    // в правом — с обратной фазой (в mid его нет).
    const center = tone(centerHz, 0.4);
    const side = tone(sideHz, 0.3);
    for (let i = 0; i < length; i += 1) {
      left[i] = center(i) + side(i);
      right[i] = center(i) - side(i);
    }

    const pair = await renderStems(makeSource(left, right));
    const vocals = await readPcm(pair.vocals);
    const inst = await readPcm(pair.instrumental);

    const rms = (
      data: Int16Array,
      from: number,
      to: number,
      channel: number,
    ): number => {
      let sum = 0;
      let count = 0;
      for (let frame = from; frame < to; frame += 1) {
        const value = data[frame * 2 + channel] / 32768;
        sum += value * value;
        count += 1;
      }
      return Math.sqrt(sum / count);
    };

    // Отбрасываем края, где overlap-add окна ещё не установился.
    const from = STEM_FFT_SIZE * 2;
    const to = length - STEM_FFT_SIZE * 2;
    // Вокал — только центральный тон (амплитуда 0.4 → RMS ≈ 0.283),
    // моно в обоих каналах.
    near(rms(vocals.data, from, to, 0), 0.4 / Math.SQRT2, 0.03);
    near(rms(vocals.data, from, to, 1), 0.4 / Math.SQRT2, 0.03);
    // Боковой тон ушёл целиком в инструментал: +0.3 слева и −0.3 справа
    // (RMS бокового тона ≈ 0.212).
    near(rms(inst.data, from, to, 0), 0.3 / Math.SQRT2, 0.05);
    near(rms(inst.data, from, to, 1), 0.3 / Math.SQRT2, 0.05);
    // Центрального тона в инструментале почти нет: mid бокового тона ≈ 0.
    let instMidSum = 0;
    for (let frame = from; frame < to; frame += 1) {
      const l = inst.data[frame * 2] / 32768;
      const r = inst.data[frame * 2 + 1] / 32768;
      instMidSum += (l + r) ** 2;
    }
    expect(Math.sqrt(instMidSum / (to - from))).toBeLessThan(0.03);
  });

  it("пишет корректный WAV-заголовок PCM16 stereo", async () => {
    const length = 2048;
    const left = new Float32Array(length).fill(0.25);
    const right = new Float32Array(length).fill(-0.25);
    const pair = await renderStems(makeSource(left, right, 48000));
    const { header } = await readPcm(pair.vocals);
    const text = (offset: number, size: number) =>
      String.fromCharCode(
        ...new Uint8Array(header.buffer, offset, size),
      );

    expect(text(0, 4)).toBe("RIFF");
    expect(text(8, 4)).toBe("WAVE");
    expect(text(12, 4)).toBe("fmt ");
    expect(text(36, 4)).toBe("data");
    expect(header.getUint16(20, true)).toBe(1);
    expect(header.getUint16(22, true)).toBe(2);
    expect(header.getUint32(24, true)).toBe(48000);
    expect(header.getUint32(28, true)).toBe(48000 * 4);
    expect(header.getUint16(32, true)).toBe(4);
    expect(header.getUint16(34, true)).toBe(16);
    expect(header.getUint32(40, true)).toBe(length * 2 * 2);
    expect(pair.vocals.type).toBe("audio/wav");
    expect(pair.vocals.size).toBe(44 + length * 4);
    expect(pair.instrumental.size).toBe(44 + length * 4);
  });

  it("сообщает прогресс и отменяется по флагу", async () => {
    const length = STEM_HOP_SIZE * 40;
    const left = new Float32Array(length).fill(0.1);
    const right = new Float32Array(length).fill(0.1);
    const progress: number[] = [];
    let cancelled = false;

    await expect(
      renderStems(makeSource(left, right), {
        onProgress: (fraction) => {
          progress.push(fraction);
          if (fraction >= 0.1) {
            cancelled = true;
          }
        },
        isCancelled: () => cancelled,
      }),
    ).rejects.toBeInstanceOf(StemCancelledError);
    expect(progress[0]).toBe(0);
    expect(progress.some((value) => value > 0)).toBe(true);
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
