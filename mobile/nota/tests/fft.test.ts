import { describe, expect, it } from "vitest";

import { FFT_7680 } from "../src/stem-fft";

const N = 7680;

describe("БПФ 7680 для MDX-Net", () => {
  it("импульс в нуле даёт единичный спектр", () => {
    const re = new Float64Array(N);
    const im = new Float64Array(N);
    re[0] = 1;
    FFT_7680.transform(re, im, false);
    for (let k = 0; k < N; k += 1) {
      expect(Math.abs(re[k] - 1)).toBeLessThan(1e-11);
      expect(Math.abs(im[k])).toBeLessThan(1e-11);
    }
  });

  it("совпадает с наивным ДПФ по выбранным бинам", () => {
    const xRe = new Float64Array(N);
    const xIm = new Float64Array(N);
    for (let n = 0; n < N; n += 1) {
      xRe[n] = Math.sin(n * 0.37) + 0.25 * Math.cos(n * 1.91);
      xIm[n] = 0.3 * Math.cos(n * 0.73) - 0.1 * Math.sin(n * 2.41);
    }
    const re = xRe.slice();
    const im = xIm.slice();
    FFT_7680.transform(re, im, false);
    for (const k of [0, 1, 2, 7, 100, 1536, 3071, 3072, 3839, 3840, 7679]) {
      let expectedRe = 0;
      let expectedIm = 0;
      for (let n = 0; n < N; n += 1) {
        const angle = (-2 * Math.PI * k * n) / N;
        const c = Math.cos(angle);
        const s = Math.sin(angle);
        expectedRe += xRe[n] * c - xIm[n] * s;
        expectedIm += xRe[n] * s + xIm[n] * c;
      }
      expect(Math.abs(re[k] - expectedRe)).toBeLessThan(1e-8);
      expect(Math.abs(im[k] - expectedIm)).toBeLessThan(1e-8);
    }
  });

  it("обратное преобразование возвращает исходный сигнал", () => {
    const xRe = new Float64Array(N);
    const xIm = new Float64Array(N);
    for (let n = 0; n < N; n += 1) {
      xRe[n] = Math.sin(n * 0.11) + 0.4 * Math.cos(n * 0.53);
      xIm[n] = 0.2 * Math.sin(n * 0.29) - 0.3 * Math.cos(n * 0.83);
    }
    const re = xRe.slice();
    const im = xIm.slice();
    FFT_7680.transform(re, im, false);
    FFT_7680.transform(re, im, true);
    let maxError = 0;
    for (let n = 0; n < N; n += 1) {
      maxError = Math.max(
        maxError,
        Math.abs(re[n] - xRe[n]),
        Math.abs(im[n] - xIm[n]),
      );
    }
    expect(maxError).toBeLessThan(1e-10);
  });
});
