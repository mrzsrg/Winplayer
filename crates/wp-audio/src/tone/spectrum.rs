//! Кольцевые буферы для спектра и потокового DSP.

use super::*;

/// Кольцевое окно последних моно-сэмплов для спектра (без блокировок).
pub struct SpectrumWindow {
    data: Vec<AtomicU32>,
    mask: usize,
    write: AtomicUsize,
}

impl SpectrumWindow {
    pub fn new(capacity: usize) -> Self {
        let capacity = capacity.max(64).next_power_of_two();
        Self {
            data: (0..capacity).map(|_| AtomicU32::new(0)).collect(),
            mask: capacity - 1,
            write: AtomicUsize::new(0),
        }
    }

    pub fn push(&self, sample: f32) {
        let pos = self.write.load(Ordering::Relaxed);
        self.data[pos & self.mask].store(sample.to_bits(), Ordering::Relaxed);
        self.write.store(pos.wrapping_add(1), Ordering::Release);
    }

    pub fn latest(&self, max_samples: usize) -> Vec<f32> {
        let end = self.write.load(Ordering::Acquire);
        let len = max_samples.min(self.data.len()).min(end);
        let start = end - len;
        (start..end)
            .map(|i| f32::from_bits(self.data[i & self.mask].load(Ordering::Relaxed)))
            .collect()
    }

    pub fn clear(&self) {
        for cell in &self.data {
            cell.store(0, Ordering::Relaxed);
        }
        self.write.store(self.data.len(), Ordering::Release);
    }
}

/// Lock-free SPSC-кольцо целых кадров (interleaved).
pub(super) struct SampleRing {
    data: Vec<AtomicU32>,
    mask: usize,
    channels: usize,
    write: AtomicUsize,
    read: AtomicUsize,
}

impl SampleRing {
    pub(super) fn new(capacity_frames: usize, channels: usize) -> Self {
        let capacity = capacity_frames.max(2).next_power_of_two();
        Self {
            data: (0..capacity * channels)
                .map(|_| AtomicU32::new(0))
                .collect(),
            mask: capacity - 1,
            channels,
            write: AtomicUsize::new(0),
            read: AtomicUsize::new(0),
        }
    }

    pub(super) fn capacity_frames(&self) -> usize {
        self.mask + 1
    }

    pub(super) fn available_frames(&self) -> usize {
        let write = self.write.load(Ordering::Acquire);
        let read = self.read.load(Ordering::Acquire);
        write.wrapping_sub(read)
    }

    pub(super) fn free_frames(&self) -> usize {
        self.capacity_frames() - self.available_frames()
    }

    pub(super) fn write_frames(&self, frames: &[f32]) -> usize {
        let ch = self.channels;
        debug_assert_eq!(frames.len() % ch, 0);
        let total = frames.len() / ch;
        let write = self.write.load(Ordering::Relaxed);
        let read = self.read.load(Ordering::Acquire);
        let free = self.capacity_frames() - write.wrapping_sub(read);
        let n = total.min(free);
        if n == 0 {
            return 0;
        }

        let start = write & self.mask;
        let first = n.min(self.capacity_frames() - start);
        for (offset, value) in frames[..first * ch].iter().enumerate() {
            self.data[start * ch + offset].store(value.to_bits(), Ordering::Relaxed);
        }
        let rest = n - first;
        for (offset, value) in frames[first * ch..(first + rest) * ch].iter().enumerate() {
            self.data[offset].store(value.to_bits(), Ordering::Relaxed);
        }
        self.write.store(write.wrapping_add(n), Ordering::Release);
        n
    }

    pub(super) fn read_frame(&self, out: &mut [f32]) -> bool {
        let read = self.read.load(Ordering::Relaxed);
        let write = self.write.load(Ordering::Acquire);
        if read == write {
            return false;
        }
        let ch = self.channels;
        let start = (read & self.mask) * ch;
        for (offset, out_sample) in out[..ch].iter_mut().enumerate() {
            *out_sample = f32::from_bits(self.data[start + offset].load(Ordering::Relaxed));
        }
        self.read.store(read.wrapping_add(1), Ordering::Release);
        true
    }

    pub(super) fn flush(&self) {
        let write = self.write.load(Ordering::Acquire);
        self.read.store(write, Ordering::Release);
    }
}
