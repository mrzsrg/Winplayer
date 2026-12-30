//! Комплексное БПФ длиной 7680 для модели UVR MDX-Net.
//!
//! 7680 = 512 × 15 = 2⁹ × 3 × 5, поэтому обычное radix-2 БПФ не подходит.
//! Число раскладывается по КТО: индекс входа `n = m + 512·l` (m < 512,
//! l < 15), индекс выхода `k = r + 15·q` (r < 15, q < 512). Сначала для
//! каждого `m` считается 15-точечное ДПФ (через 3-точечное и 5-точечное),
//! затем для каждого `r` — 512-точечное radix-2 БПФ с поворотными
//! множителями. Прямое и обратное преобразования используют одну таблицу
//! (знак синуса выбирается параметром), обратное делится на N.

const N = 7680;
const M = 512;
const L = 15;
const INV_N = 1 / N;

const COS_72 = Math.cos((2 * Math.PI) / 5); // 0.30901699437494745
const COS_144 = Math.cos((4 * Math.PI) / 5); // -0.8090169943749473
const SIN_72 = Math.sin((2 * Math.PI) / 5); // 0.9510565162951535
const SIN_36 = Math.sin(Math.PI / 5); // 0.5877852522924731
const SIN_120 = Math.sin((2 * Math.PI) / 3); // 0.8660254037844386

export class Fft7680 {
  /** Промежуточный результат 15-точечных ДПФ: `[m][r]`. */
  private readonly yRe = new Float64Array(N);
  private readonly yIm = new Float64Array(N);
  /** Входные отсчёты одного 15-точечного ДПФ. */
  private readonly xRe = new Float64Array(L);
  private readonly xIm = new Float64Array(L);
  /** Результаты пятиточечных ДПФ: `[n1][r]`. */
  private readonly d5Re = new Float64Array(L);
  private readonly d5Im = new Float64Array(L);
  /** Буфер 512-точечного radix-2 БПФ. */
  private readonly tmpRe = new Float64Array(M);
  private readonly tmpIm = new Float64Array(M);
  private readonly rev = new Uint16Array(M);
  private readonly cosM = new Float64Array(M / 2);
  private readonly sinM = new Float64Array(M / 2);
  /** Поворотные множители W_N^{m·r}, уложенные как `[r][m]`. */
  private readonly twCos = new Float64Array(N);
  private readonly twSin = new Float64Array(N);
  /** Поворотные множители 15-точечного ДПФ W_15^{n1·r}. */
  private readonly t15Cos = new Float64Array(5);
  private readonly t15Sin = new Float64Array(5);
  private readonly t15x2Cos = new Float64Array(5);
  private readonly t15x2Sin = new Float64Array(5);

  constructor() {
    const levels = Math.log2(M);
    for (let i = 0; i < M; i += 1) {
      let x = i;
      let r = 0;
      for (let j = 0; j < levels; j += 1) {
        r = (r << 1) | (x & 1);
        x >>= 1;
      }
      this.rev[i] = r;
    }
    for (let i = 0; i < M / 2; i += 1) {
      const angle = (2 * Math.PI * i) / M;
      this.cosM[i] = Math.cos(angle);
      this.sinM[i] = Math.sin(angle);
    }
    for (let r = 0; r < L; r += 1) {
      for (let m = 0; m < M; m += 1) {
        const angle = (2 * Math.PI * m * r) / N;
        const index = r * M + m;
        this.twCos[index] = Math.cos(angle);
        this.twSin[index] = Math.sin(angle);
      }
    }
    for (let r = 0; r < 5; r += 1) {
      const a1 = (2 * Math.PI * r) / 15;
      const a2 = (4 * Math.PI * r) / 15;
      this.t15Cos[r] = Math.cos(a1);
      this.t15Sin[r] = Math.sin(a1);
      this.t15x2Cos[r] = Math.cos(a2);
      this.t15x2Sin[r] = Math.sin(a2);
    }
  }

  /**
   * БПФ на месте: `re`/`im` — действительная и мнимая части длины 7680.
   * Прямое: `X[k] = Σ x[n]·e^{-2πi·nk/N}`, обратное — со знаком `+` и
   * делением на N.
   */
  transform(
    re: Float64Array,
    im: Float64Array,
    inverse: boolean,
  ): void {
    const sign = inverse ? 1 : -1;
    const {
      yRe,
      yIm,
      xRe,
      xIm,
      d5Re,
      d5Im,
      tmpRe,
      tmpIm,
      rev,
      cosM,
      sinM,
      twCos,
      twSin,
      t15Cos,
      t15Sin,
      t15x2Cos,
      t15x2Sin,
    } = this;
    const s1 = sign * SIN_72;
    const s2 = sign * SIN_36;
    const s3 = sign * SIN_120;

    // Шаг 1: для каждого m — 15-точечное ДПФ по входным l.
    for (let m = 0; m < M; m += 1) {
      for (let l = 0; l < L; l += 1) {
        xRe[l] = re[m + M * l];
        xIm[l] = im[m + M * l];
      }
      // Три пятиточечных ДПФ по n2: вход l = n1 + 3·n2.
      for (let n1 = 0; n1 < 3; n1 += 1) {
        const a0r = xRe[n1];
        const a0i = xIm[n1];
        const a1r = xRe[n1 + 3];
        const a1i = xIm[n1 + 3];
        const a2r = xRe[n1 + 6];
        const a2i = xIm[n1 + 6];
        const a3r = xRe[n1 + 9];
        const a3i = xIm[n1 + 9];
        const a4r = xRe[n1 + 12];
        const a4i = xIm[n1 + 12];
        const s14r = a1r + a4r;
        const s14i = a1i + a4i;
        const d14r = a1r - a4r;
        const d14i = a1i - a4i;
        const s23r = a2r + a3r;
        const s23i = a2i + a3i;
        const d23r = a2r - a3r;
        const d23i = a2i - a3i;
        const base = n1 * 5;
        d5Re[base] = a0r + s14r + s23r;
        d5Im[base] = a0i + s14i + s23i;
        const b1r = a0r + COS_72 * s14r + COS_144 * s23r;
        const b1i = a0i + COS_72 * s14i + COS_144 * s23i;
        const t1r = s1 * d14r + s2 * d23r;
        const t1i = s1 * d14i + s2 * d23i;
        // A1 = b1 + i·t1, A4 = b1 − i·t1.
        d5Re[base + 1] = b1r - t1i;
        d5Im[base + 1] = b1i + t1r;
        d5Re[base + 4] = b1r + t1i;
        d5Im[base + 4] = b1i - t1r;
        const b2r = a0r + COS_144 * s14r + COS_72 * s23r;
        const b2i = a0i + COS_144 * s14i + COS_72 * s23i;
        const t2r = s2 * d14r - s1 * d23r;
        const t2i = s2 * d14i - s1 * d23i;
        // A2 = b2 + i·t2, A3 = b2 − i·t2.
        d5Re[base + 2] = b2r - t2i;
        d5Im[base + 2] = b2i + t2r;
        d5Re[base + 3] = b2r + t2i;
        d5Im[base + 3] = b2i - t2r;
      }
      // Пять трёхточечных ДПФ по n1 с поворотными множителями W_15^{n1·r}.
      const outBase = m * L;
      for (let r = 0; r < 5; r += 1) {
        const b0r = d5Re[r];
        const b0i = d5Im[r];
        const r1r = d5Re[5 + r];
        const r1i = d5Im[5 + r];
        const c1 = t15Cos[r];
        const sn1 = sign * t15Sin[r];
        const w1r = r1r * c1 - r1i * sn1;
        const w1i = r1r * sn1 + r1i * c1;
        const r2r = d5Re[10 + r];
        const r2i = d5Im[10 + r];
        const c2 = t15x2Cos[r];
        const sn2 = sign * t15x2Sin[r];
        const w2r = r2r * c2 - r2i * sn2;
        const w2i = r2r * sn2 + r2i * c2;
        const sumr = w1r + w2r;
        const sumi = w1i + w2i;
        const br = b0r - 0.5 * sumr;
        const bi = b0i - 0.5 * sumi;
        const dr = w1r - w2r;
        const di = w1i - w2i;
        const tr = s3 * dr;
        const ti = s3 * di;
        yRe[outBase + r] = b0r + sumr;
        yIm[outBase + r] = b0i + sumi;
        // q = 1: br + i·t; q = 2: br − i·t (r + 5 и r + 10).
        yRe[outBase + r + 5] = br - ti;
        yIm[outBase + r + 5] = bi + tr;
        yRe[outBase + r + 10] = br + ti;
        yIm[outBase + r + 10] = bi - tr;
      }
    }

    // Шаг 2: для каждого r — 512-точечное radix-2 БПФ по m.
    const scale = inverse ? INV_N : 1;
    for (let r = 0; r < L; r += 1) {
      const twBase = r * M;
      if (r === 0) {
        for (let m = 0; m < M; m += 1) {
          const j = rev[m];
          const base = m * L;
          tmpRe[j] = yRe[base];
          tmpIm[j] = yIm[base];
        }
      } else {
        for (let m = 0; m < M; m += 1) {
          const base = m * L;
          const yr = yRe[base + r];
          const yi = yIm[base + r];
          const c = twCos[twBase + m];
          const sn = sign * twSin[twBase + m];
          const j = rev[m];
          tmpRe[j] = yr * c - yi * sn;
          tmpIm[j] = yr * sn + yi * c;
        }
      }
      for (let size = 2; size <= M; size <<= 1) {
        const half = size >> 1;
        const step = M / size;
        for (let start = 0; start < M; start += size) {
          for (let j = 0; j < half; j += 1) {
            const k = j * step;
            const wr = cosM[k];
            const wi = sign * sinM[k];
            const a = start + j;
            const b = a + half;
            const br = tmpRe[b];
            const bi = tmpIm[b];
            const tr = br * wr - bi * wi;
            const ti = br * wi + bi * wr;
            const ar = tmpRe[a];
            const ai = tmpIm[a];
            tmpRe[b] = ar - tr;
            tmpIm[b] = ai - ti;
            tmpRe[a] = ar + tr;
            tmpIm[a] = ai + ti;
          }
        }
      }
      for (let q = 0; q < M; q += 1) {
        const index = r + L * q;
        re[index] = tmpRe[q] * scale;
        im[index] = tmpIm[q] * scale;
      }
    }
  }
}

export const FFT_7680 = new Fft7680();
