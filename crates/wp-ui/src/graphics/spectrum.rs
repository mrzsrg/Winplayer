//! БПФ и раскладка полос спектроанализатора.

use super::*;

/// Radix-2 БПФ на месте (forward).
pub(crate) fn fft_in_place(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    debug_assert_eq!(n, im.len());
    debug_assert!(n.is_power_of_two());
    if n <= 1 {
        return;
    }

    // Перестановка битов.
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }

    let mut len = 2usize;
    while len <= n {
        let angle = -2.0 * std::f32::consts::PI / len as f32;
        let (sin, cos) = angle.sin_cos();
        let half = len / 2;
        let mut start = 0usize;
        while start < n {
            let mut wr = 1.0f32;
            let mut wi = 0.0f32;
            for offset in 0..half {
                let a = start + offset;
                let b = a + half;
                let tr = wr * re[b] - wi * im[b];
                let ti = wr * im[b] + wi * re[b];
                re[b] = re[a] - tr;
                im[b] = im[a] - ti;
                re[a] += tr;
                im[a] += ti;
                let next_wr = wr * cos - wi * sin;
                wi = wr * sin + wi * cos;
                wr = next_wr;
            }
            start += len;
        }
        len <<= 1;
    }
}

/// Преобразует буфер сэмплов в 10 логарифмических полос спектра (0..1).
pub(crate) fn spectrum_bands(
    samples: &[f32],
    sample_rate: u32,
    previous: &[f32; SPECTRUM_COLS],
) -> [f32; SPECTRUM_COLS] {
    let n = SPECTRUM_FFT_SIZE;
    let mut re = vec![0.0f32; n];
    let mut im = vec![0.0f32; n];
    let take = samples.len().min(n);
    if take == 0 {
        return [0.0; SPECTRUM_COLS];
    }
    let start = samples.len() - take;
    for (index, sample) in samples[start..].iter().enumerate() {
        // Окно Ханна.
        let window = 0.5
            - 0.5 * (2.0 * std::f32::consts::PI * index as f32 / (take.max(2) - 1) as f32).cos();
        re[index] = sample * window;
    }
    fft_in_place(&mut re, &mut im);

    let rate = sample_rate.max(8000) as f32;
    let nyquist = rate * 0.5;
    let f_min = 40.0f32;
    let f_max = 16000.0f32.min(nyquist);
    let mut bands = [0.0f32; SPECTRUM_COLS];
    for (column, band) in bands.iter_mut().enumerate() {
        let lo = f_min * (f_max / f_min).powf(column as f32 / SPECTRUM_COLS as f32);
        let hi = f_min * (f_max / f_min).powf((column + 1) as f32 / SPECTRUM_COLS as f32);
        let bin_lo = ((lo / rate * n as f32).floor() as usize).max(1);
        let bin_hi = ((hi / rate * n as f32).ceil() as usize).min(n / 2);
        if bin_hi <= bin_lo {
            continue;
        }
        let mut peak = 0.0f32;
        for bin in bin_lo..=bin_hi {
            let magnitude = (re[bin] * re[bin] + im[bin] * im[bin]).sqrt() / (n as f32 * 0.5);
            peak = peak.max(magnitude);
        }
        let db = 20.0 * (peak.max(1e-9)).log10();
        let normalized =
            ((db - SPECTRUM_DB_MIN) / (SPECTRUM_DB_MAX - SPECTRUM_DB_MIN)).clamp(0.0, 1.0);
        let target = normalized * SPECTRUM_ROWS as f32;
        // Мгновенная атака, плавный спад (multiplicative decay factor как в референсном плеере).
        *band = if target >= previous[column] {
            target
        } else {
            (previous[column] * SPECTRUM_DECAY_FACTOR).max(target)
        };
    }
    bands
}
