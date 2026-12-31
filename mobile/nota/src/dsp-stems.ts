//! Быстрое не-нейросетевое разделение стемов для «лёгкой» сборки GitHub.
//!
//! Вместо модели MDX-Net — центрово-боковой анализ спектра: вокал в
//! популярных миксах панорамирован в центр, поэтому бин с `L≈R` (высокая
//! «центрованность») внутри вокальной полосы уходит в вокал, а всё
//! остальное остаётся в инструментале (`instrumental = mix − vocals`,
//! см. `separateTrack` в `stem-core`).
//!
//! Это осознанно черновой режим: он быстрее нейросети на порядки (секунды
//! вместо минут), но хуже по качеству — широкие бэки, реверы и панорами-
//! рованный вокал проскакивает в инструментал, бас/бочка намеренно остаются
//! в инструментале (полосовая маска ниже ~120 Гц их не пропускает).
//!
//! Спектр берётся в раскладке модели `[4, 3072, 64]` (L re / L im / R re /
//! R im), поэтому весь пайплайн STFT → iSTFT → демукс из `stem-core`
//! переиспользуется как есть, а «модель» заменяется маской.

import {
  STEM_FFT_SIZE,
  STEM_FREQ_BINS,
  STEM_FRAMES,
  STEM_SAMPLE_RATE,
  type StemInference,
} from "./stem-core";

const BINS = STEM_FREQ_BINS;
const FRAMES = STEM_FRAMES;
const CH = BINS * FRAMES;
const HZ_PER_BIN = STEM_SAMPLE_RATE / STEM_FFT_SIZE;

function smoothstep(edge0: number, edge1: number, x: number): number {
  const t = Math.min(1, Math.max(0, (x - edge0) / (edge1 - edge0)));
  return t * t * (3 - 2 * t);
}

/**
 * Вокальная полоса: низ (<120 Гц — бас, бочка) и очень верх (>11 кГц —
 * шум/воздух) не пропускаем: бас должен остаться в инструментале.
 */
const BAND: Float32Array = (() => {
  const mask = new Float32Array(BINS);
  for (let k = 0; k < BINS; k += 1) {
    const hz = k * HZ_PER_BIN;
    mask[k] = smoothstep(140, 240, hz) * (1 - smoothstep(9500, 12000, hz));
  }
  return mask;
})();

/** Доля стерео-ширины, забираемая в вокал: у широкого/ревербованного вокала
 * часть энергии живёт в side, и если её не забрать, она останется в
 * инструментале (после instrumental = mix − vocals). */
const SIDE_LEAK = 0.55;

/** Экспериментальный гармонический гейт: вокал — тянущийся по времени
 * источник, перкуссия (снэр, щечки) — всплески. Бины с высокой временнóй
 * вариабельностью энергии гасятся, чтобы барабаны меньше протекали в вокал.
 * Мягкий порог: сильно не душит sustained-вокал. */
const HARM_WIN = 5;
const HARM_LOW = 0.3;
const HARM_HIGH = 0.75;

/**
 * «Модель» из маски: на вход спектр микса, на выход — спектр центрованно-
 * го вокала (записан в оба канала: вокал считается моно-центровым).
 */
export const dspInfer: StemInference = async (spectrum) => {
  const out = new Float32Array(spectrum.length);
  const half = (HARM_WIN - 1) >> 1;
  // Проход 1: центр/сторона и magnitude mid — кладём в буферы, чтобы потом
  // посчитать временнóю вариабельность (гармонический гейт).
  const midMag = new Float32Array(BINS * FRAMES);
  const centered = new Float32Array(BINS * FRAMES);
  for (let k = 3; k < BINS; k += 1) {
    if (BAND[k] <= 0) {
      continue;
    }
    const base = k * FRAMES;
    for (let t = 0; t < FRAMES; t += 1) {
      const i = base + t;
      const lr = spectrum[i];
      const li = spectrum[CH + i];
      const rr = spectrum[2 * CH + i];
      const ri = spectrum[3 * CH + i];
      const aL = Math.sqrt(lr * lr + li * li);
      const aR = Math.sqrt(rr * rr + ri * ri);
      const dR = lr - rr;
      const dI = li - ri;
      const sideMag = Math.sqrt(dR * dR + dI * dI);
      const centerMag = (aL + aR) / 2;
      centered[i] = 1 - sideMag / (centerMag + 1e-9);
      midMag[i] = (aL + aR) / 4 + sideMag / 4;
    }
  }
  // Проход 2: маска = полоса × центрованность × гармоничность.
  for (let k = 3; k < BINS; k += 1) {
    const band = BAND[k];
    if (band <= 0) {
      continue;
    }
    const base = k * FRAMES;
    for (let t = 0; t < FRAMES; t += 1) {
      const i = base + t;
      const c = centered[i];
      if (c <= 0) {
        continue;
      }
      // Временнáя вариабельность magnitude в окне: всплеск (перкуссия) даёт
      // большое std/mean, тянущийся тон (вокал) — малое.
      let sum = 0;
      let sum2 = 0;
      let n = 0;
      const t0 = Math.max(0, t - half);
      const t1 = Math.min(FRAMES - 1, t + half);
      for (let w = t0; w <= t1; w += 1) {
        const v = midMag[base + w];
        sum += v;
        sum2 += v * v;
        n += 1;
      }
      const mean = sum / n;
      const std = Math.sqrt(Math.max(0, sum2 / n - mean * mean));
      const harm = 1 - smoothstep(HARM_LOW, HARM_HIGH, mean > 1e-9 ? std / mean : 0);
      const g = smoothstep(0.45, 0.9, c) * harm;
      const m = band * g;
      const lr = spectrum[i];
      const li = spectrum[CH + i];
      const rr = spectrum[2 * CH + i];
      const ri = spectrum[3 * CH + i];
      const midR = 0.5 * (lr + rr);
      const midI = 0.5 * (li + ri);
      const sideR = 0.5 * (lr - rr);
      const sideI = 0.5 * (li - ri);
      out[i] = (midR + SIDE_LEAK * sideR) * m;
      out[CH + i] = (midI + SIDE_LEAK * sideI) * m;
      out[2 * CH + i] = (midR - SIDE_LEAK * sideR) * m;
      out[3 * CH + i] = (midI - SIDE_LEAK * sideI) * m;
    }
  }
  return out;
};