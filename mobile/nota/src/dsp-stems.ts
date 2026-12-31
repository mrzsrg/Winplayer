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
const SIDE_LEAK = 0.42;

/**
 * «Модель» из маски: на вход спектр микса, на выход — спектр центрованно-
 * го вокала (записан в оба канала: вокал считается моно-центровым).
 */
export const dspInfer: StemInference = async (spectrum) => {
  const out = new Float32Array(spectrum.length);
  for (let k = 3; k < BINS; k += 1) {
    const band = BAND[k];
    if (band <= 0) {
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
      const centered = 1 - sideMag / (centerMag + 1e-9);
      if (centered <= 0) {
        continue;
      }
      // Плавный порог вместо квадрата: слабо центрированное (панорами-\n      // рованные инструменты) уходит в ноль, уверенно центрированное (вокал)
      // — в единицу; середина гасится, чтобы не тащить инструменты в вокал.
      const g = smoothstep(0.35, 0.85, centered);
      const m = band * g;
      // Вокал собирается как mono-центр + доля ширины (SIDE_LEAK), чтобы
      // реверб/дубль не оставались в инструментале.
      const midR = 0.5 * (lr + rr);
      const midI = 0.5 * (li + ri);
      const sideR = 0.5 * dR;
      const sideI = 0.5 * dI;
      out[i] = (midR + SIDE_LEAK * sideR) * m;
      out[CH + i] = (midI + SIDE_LEAK * sideI) * m;
      out[2 * CH + i] = (midR - SIDE_LEAK * sideR) * m;
      out[3 * CH + i] = (midI - SIDE_LEAK * sideI) * m;
    }
  }
  return out;
};