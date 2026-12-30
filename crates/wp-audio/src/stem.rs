//! Разделение трека на вокал и инструментал (UVR MDX-Net).
//!
//! Модель `UVR-MDX-NET-Voc_FT.onnx` работает на 44,1 кГц стерео и принимает
//! комплексный спектр чанка `[1, 4, 3072, 256]` (real/imag × L/R). Пайплайн
//! повторяет эталонный `mdx_proto.py`: STFT с `n_fft = 7680`, `hop = 1024`,
//! перекрытие чанков 25 %, обратное STFT с делением на сумму квадратов окна и
//! компенсация усиления `1.021`. Инструментал получается точным вычитанием
//! вокала из исходного микса, поэтому сумма стемов равна оригиналу.
//!
//! Разделение идёт в отдельном потоке (`Worker`): аудиопоток только ставит
//! задачу, опрашивает прогресс и забирает готовые файлы. Готовые стемы лежат
//! в кэше `%LOCALAPPDATA%\Winplayer\stems` в WAV f32; при повторном открытии
//! трека они читаются сразу, без нейросети. Модель при первом использовании
//! скачивается в `%LOCALAPPDATA%\Winplayer\models` с проверкой SHA-256.
//! Runtime ONNX Runtime/DirectML ищется в `assets/ort` рядом с exe/проектом
//! (или в `WINPLAYER_ORT_DIR`), модель — в `assets/models` или
//! `WINPLAYER_STEM_MODEL`.

use std::fs::{self, File};
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use ndarray::Array4;
use ort::ep::DirectML;
use ort::session::Session;
use ort::value::TensorRef;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};
use rodio::Source;
use rodio::source::SeekError;
use rustfft::num_complex::Complex32;
use sha2::{Digest, Sha256};

use crate::convert;
use crate::player::AudioPlayer;

/// Частота, с которой работает модель.
const SAMPLE_RATE: u32 = 44_100;
const N_FFT: usize = 7680;
const HOP: usize = 1024;
const DIM_F: usize = 3072;
const DIM_T: usize = 256;
const COMPENSATE: f32 = 1.021;
const OVERLAP: f32 = 0.25;
const TRIM: usize = N_FFT / 2;
const CHUNK_SIZE: usize = HOP * (DIM_T - 1);
const GEN_SIZE: usize = CHUNK_SIZE - 2 * TRIM;
/// Пауза между DML-чанками (мс): GPU-очереди рендерера и видеовыводу
/// остаются щели между чанками сепарации, а не сплошная очередь. Цена —
/// ~40 мс на чанк (~2 с на полный трек).
const STEM_CHUNK_PAUSE_MS: u64 = 40;

/// Имя модели в кэше и рядом с плеером.
pub const MODEL_FILE: &str = "UVR-MDX-NET-Voc_FT.onnx";
/// Ожидаемый размер модели в байтах.
pub const MODEL_SIZE: u64 = 66_762_490;
/// SHA-256 официального релиза UVR-MDX-NET-Voc_FT.onnx.
pub const MODEL_SHA256: &str = "534b2070fcc7df514b13ef660dc8cbb328679c2374d04354a5c42bb14ecce111";
/// Зеркало модели (MIT, aaatmy/uvr-mdx-net-onnx).
const MODEL_URL: &str =
    "https://huggingface.co/aaatmy/uvr-mdx-net-onnx/resolve/main/UVR-MDX-NET-Voc_FT.onnx";

/// Режим воспроизведения: микс, только вокал или только инструментал.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StemMode {
    #[default]
    Mix,
    Vocals,
    Instrumental,
}

impl StemMode {
    pub(crate) fn from_bits(bits: u8) -> Self {
        match bits {
            1 => Self::Vocals,
            2 => Self::Instrumental,
            _ => Self::Mix,
        }
    }

    pub(crate) fn bits(self) -> u8 {
        match self {
            Self::Mix => 0,
            Self::Vocals => 1,
            Self::Instrumental => 2,
        }
    }

    /// Веса (вокал, инструментал) для микширования стемов.
    fn gains(self) -> (f32, f32) {
        match self {
            Self::Mix => (1.0, 1.0),
            Self::Vocals => (1.0, 0.0),
            Self::Instrumental => (0.0, 1.0),
        }
    }
}

/// Состояние подготовки стемов для текущего трека.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StemStatus {
    #[default]
    Idle,
    Preparing,
    Ready,
    Failed,
}

impl StemStatus {
    pub(crate) fn from_bits(bits: u8) -> Self {
        match bits {
            1 => Self::Preparing,
            2 => Self::Ready,
            3 => Self::Failed,
            _ => Self::Idle,
        }
    }

    pub(crate) fn bits(self) -> u8 {
        match self {
            Self::Idle => 0,
            Self::Preparing => 1,
            Self::Ready => 2,
            Self::Failed => 3,
        }
    }
}

/// Пути к готовым стемам в кэше.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StemPaths {
    pub(crate) vocals: PathBuf,
    pub(crate) instrumental: PathBuf,
    pub(crate) frames: u32,
}

/// Итог сохранения стемов текущего трека в пользовательскую папку
/// (например, «Загрузки»).
#[derive(Clone, Debug)]
pub struct StemExportResult {
    /// Исходный трек, стемы которого сохранялись.
    pub source: PathBuf,
    /// Пути сохранённых файлов (вокал и инструментал).
    pub files: Vec<PathBuf>,
    /// Ошибка сохранения; при успехе `None`.
    pub error: Option<String>,
}

fn periodic_hann(n: usize) -> Vec<f32> {
    (0..n)
        .map(|k| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * k as f32 / n as f32).cos())
        .collect()
}

fn symmetric_hann(n: usize) -> Vec<f32> {
    if n <= 1 {
        return vec![1.0; n];
    }
    (0..n)
        .map(|k| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * k as f32 / (n - 1) as f32).cos())
        .collect()
}

fn reflect_index(mut i: isize, n: usize) -> usize {
    let n = n as isize;
    if n == 1 {
        return 0;
    }
    loop {
        if i < 0 {
            i = -i;
        }
        if i >= n {
            i = 2 * n - 2 - i;
        }
        if (0..n).contains(&i) {
            return i as usize;
        }
    }
}

/// STFT/iSTFT для одного чанка модели.
struct Stft {
    window: Vec<f32>,
    forward: Arc<dyn RealToComplex<f32>>,
    inverse: Arc<dyn ComplexToReal<f32>>,
}

impl Stft {
    fn new() -> Self {
        let mut planner = RealFftPlanner::<f32>::new();
        Self {
            window: periodic_hann(N_FFT),
            forward: planner.plan_fft_forward(N_FFT),
            inverse: planner.plan_fft_inverse(N_FFT),
        }
    }

    /// Стерео-чанк `[2][CHUNK_SIZE]` → вход модели `[1, 4, DIM_F, DIM_T]`.
    fn forward(&self, left: &[f32], right: &[f32]) -> Array4<f32> {
        let mut out = Array4::<f32>::zeros((1, 4, DIM_F, DIM_T));
        let mut input = self.forward.make_input_vec();
        let mut spectrum = self.forward.make_output_vec();
        let mut scratch = self.forward.make_scratch_vec();
        let pad = N_FFT / 2;
        for (c, channel) in [left, right].into_iter().enumerate() {
            for t in 0..DIM_T {
                let start = t * HOP;
                for (k, slot) in input.iter_mut().enumerate() {
                    let src = reflect_index(start as isize + k as isize - pad as isize, CHUNK_SIZE);
                    *slot = channel[src] * self.window[k];
                }
                self.forward
                    .process_with_scratch(&mut input, &mut spectrum, &mut scratch)
                    .expect("forward FFT buffers match");
                for f in 0..DIM_F {
                    out[[0, c * 2, f, t]] = spectrum[f].re;
                    out[[0, c * 2 + 1, f, t]] = spectrum[f].im;
                }
            }
        }
        // Модель обучена с обнулёнными первыми тремя бинами (DC/инфразвук).
        for c in 0..4 {
            for f in 0..3 {
                for t in 0..DIM_T {
                    out[[0, c, f, t]] = 0.0;
                }
            }
        }
        out
    }

    /// Выход модели `[1, 4, DIM_F, DIM_T]` → стерео-чанк `(left, right)`.
    fn inverse(&self, spec: &Array4<f32>) -> (Vec<f32>, Vec<f32>) {
        let out_len = (DIM_T - 1) * HOP + N_FFT;
        let mut outputs = [vec![0.0f64; out_len], vec![0.0f64; out_len]];
        let wsq_frame: Vec<f64> = self
            .window
            .iter()
            .map(|&w| (w as f64) * (w as f64))
            .collect();
        let mut divider = vec![0.0f64; out_len];
        for t in 0..DIM_T {
            let start = t * HOP;
            for k in 0..N_FFT {
                divider[start + k] += wsq_frame[k];
            }
        }
        let mut input = self.inverse.make_input_vec();
        let mut output = self.inverse.make_output_vec();
        let mut scratch = self.inverse.make_scratch_vec();
        let scale = 1.0 / N_FFT as f32;
        for c in 0..2 {
            for t in 0..DIM_T {
                input.fill(Complex32::new(0.0, 0.0));
                for f in 0..DIM_F {
                    input[f] = Complex32::new(spec[[0, c * 2, f, t]], spec[[0, c * 2 + 1, f, t]]);
                }
                // DC и Найквист вещественны: realfft отвергает ненулевую
                // мнимую часть у крайних бинов.
                input[0].im = 0.0;
                input[N_FFT / 2].im = 0.0;
                self.inverse
                    .process_with_scratch(&mut input, &mut output, &mut scratch)
                    .expect("inverse FFT buffers match");
                let start = t * HOP;
                for k in 0..N_FFT {
                    let sample = output[k] * scale * self.window[k];
                    outputs[c][start + k] += sample as f64;
                }
            }
        }
        let result = outputs
            .into_iter()
            .map(|channel| {
                channel
                    .into_iter()
                    .zip(&divider)
                    .skip(TRIM)
                    .take(CHUNK_SIZE)
                    .map(|(v, &d)| {
                        let y = v / d.max(1e-12);
                        if y.is_finite() { y as f32 } else { 0.0 }
                    })
                    .collect()
            })
            .collect::<Vec<_>>();
        let mut it = result.into_iter();
        (
            it.next().expect("left channel"),
            it.next().expect("right channel"),
        )
    }
}

/// Результат фоновой задачи разделения.
pub(crate) struct JobResult {
    pub(crate) generation: u64,
    pub(crate) path: PathBuf,
    pub(crate) result: Result<StemPaths, String>,
}

/// Задача для фонового потока.
struct Job {
    generation: u64,
    path: PathBuf,
    cancel: Arc<AtomicBool>,
    progress: Arc<AtomicU32>,
}

/// Фоновый поток разделения: держит загруженную ORT-сессию между треками.
pub(crate) struct Worker {
    tx: Option<Sender<Job>>,
    rx: Receiver<JobResult>,
    shutdown: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    pub(crate) fn spawn() -> Self {
        let (tx, job_rx) = mpsc::channel::<Job>();
        let (result_tx, rx) = mpsc::channel::<JobResult>();
        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_thread = Arc::clone(&shutdown);
        let thread = thread::Builder::new()
            .name("wp-stems".to_owned())
            .spawn(move || worker_main(job_rx, result_tx, shutdown_thread))
            .map_err(|error| log::error!("Stem worker: cannot spawn thread: {error}"))
            .ok();
        Self {
            tx: Some(tx),
            rx,
            shutdown,
            thread,
        }
    }

    pub(crate) fn submit(
        &self,
        generation: u64,
        path: PathBuf,
        cancel: Arc<AtomicBool>,
        progress: Arc<AtomicU32>,
    ) -> std::result::Result<(), String> {
        let Some(tx) = &self.tx else {
            return Err("фоновый поток разделения не запущен".to_owned());
        };
        tx.send(Job {
            generation,
            path,
            cancel,
            progress,
        })
        .map_err(|_| "фоновый поток разделения завершился".to_owned())
    }

    pub(crate) fn try_recv(&self) -> Option<JobResult> {
        match self.rx.try_recv() {
            Ok(result) => Some(result),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => None,
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        // Закрываем канал: `recv` в фоновом потоке сразу вернётся.
        self.tx.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn worker_main(job_rx: Receiver<Job>, result_tx: Sender<JobResult>, shutdown: Arc<AtomicBool>) {
    // Сессия ONNX Runtime переживает задачи: модель загружается один раз за
    // жизнь фонового потока, а не на каждый трек.
    let mut session: Option<Session> = None;
    let mut session_dml = false;
    while let Ok(job) = job_rx.recv() {
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_job(&mut session, &mut session_dml, &job, &shutdown)
        }))
        .unwrap_or_else(|_| Err("фоновый поток разделения аварийно завершился".to_owned()));
        let _ = result_tx.send(JobResult {
            generation: job.generation,
            path: job.path,
            result: outcome,
        });
    }
}

fn set_progress(progress: &AtomicU32, value: f32) {
    progress.store(value.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
}

fn cancelled(cancel: &AtomicBool, shutdown: &AtomicBool) -> bool {
    cancel.load(Ordering::Acquire) || shutdown.load(Ordering::Acquire)
}

fn check_cancel(cancel: &AtomicBool, shutdown: &AtomicBool) -> Result<()> {
    if cancelled(cancel, shutdown) {
        bail!("cancelled");
    }
    Ok(())
}

fn run_job(
    session: &mut Option<Session>,
    session_dml: &mut bool,
    job: &Job,
    shutdown: &AtomicBool,
) -> std::result::Result<StemPaths, String> {
    let started = Instant::now();
    let paths = cache_paths_for(&job.path).map_err(|error| format!("{error:#}"))?;
    set_progress(&job.progress, 0.01);
    check_cancel(&job.cancel, shutdown).map_err(|error| format!("{error:#}"))?;

    if session.is_none() {
        let (loaded, is_dml) = load_session(&job.cancel, &job.progress, shutdown, false)
            .map_err(|e| format!("{e:#}"))?;
        *session = Some(loaded);
        *session_dml = is_dml;
    }
    check_cancel(&job.cancel, shutdown).map_err(|error| format!("{error:#}"))?;
    let (left, right) = decode_input(&job.path, &job.cancel, shutdown, &job.progress)
        .map_err(|error| format!("{error:#}"))?;
    let (vocals_l, vocals_r) = {
        let s = session.as_mut().expect("session loaded above");
        match demix(&left, &right, s, &job.cancel, &job.progress, shutdown) {
            Ok(result) => result,
            Err(error) => {
                // Смерть устройства DML (TDR, `887A0005 device removed`)
                // убивает сессию на середине трека: пересобрать её на CPU
                // и пройти трек ещё раз — лучше медленно, чем потерять
                // стемы вовсе. Отменённую задачу и уже CPU-сессию не
                // ретираим.
                if !*session_dml || cancelled(&job.cancel, shutdown) {
                    return Err(format!("{error:#}"));
                }
                log::warn!("Stem: DirectML demix failed ({error:#}); rebuilding session on CPU");
                set_progress(&job.progress, 0.09);
                // Мёртвая DML-сессия держит свою `Environment`, а среда на
                // процесс бывает одна: сначала выкинуть сессию, иначе
                // `init_from` упадёт с «only one environment is allowed».
                *session = None;
                let (loaded, _) = load_session(&job.cancel, &job.progress, shutdown, true)
                    .map_err(|e| format!("{e:#}"))?;
                *session = Some(loaded);
                *session_dml = false;
                let s = session.as_mut().expect("session rebuilt above");
                demix(&left, &right, s, &job.cancel, &job.progress, shutdown)
                    .map_err(|error| format!("{error:#}"))?
            }
        }
    };
    write_cache(
        &paths,
        &left,
        &right,
        &vocals_l,
        &vocals_r,
        &job.cancel,
        &job.progress,
        shutdown,
    )
    .map_err(|error| format!("{error:#}"))?;
    let paths = StemPaths {
        vocals: paths.vocals,
        instrumental: paths.instrumental,
        frames: left.len().min(u32::MAX as usize) as u32,
    };
    set_progress(&job.progress, 1.0);
    log::info!(
        "Stem: separated {} ({} frames) in {:.2}s",
        job.path.display(),
        paths.frames,
        started.elapsed().as_secs_f64()
    );
    Ok(paths)
}

fn ort_error(error: impl std::fmt::Debug) -> anyhow::Error {
    anyhow!("ONNX Runtime: {error:?}")
}

fn load_session(
    cancel: &AtomicBool,
    progress: &AtomicU32,
    shutdown: &AtomicBool,
    force_cpu: bool,
) -> Result<(Session, bool)> {
    let runtime_dir = find_runtime_dir().ok_or_else(|| {
        anyhow!(
            "не найден runtime ONNX Runtime/DirectML (ожидались onnxruntime.dll и DirectML.dll в assets/ort или WINPLAYER_ORT_DIR)"
        )
    })?;
    let dll = runtime_dir.join("onnxruntime.dll");
    log::info!("Stem: loading ONNX Runtime from {}", dll.display());
    let env = ort::init_from(&dll)
        .map_err(|error| anyhow!("загрузка {}: {error:?}", dll.display()))?
        .build()
        .map_err(ort_error)?;
    set_progress(progress, 0.03);
    check_cancel(cancel, shutdown)?;
    set_progress(progress, 0.04);
    let model_path = ensure_model(cancel, progress, shutdown)?;
    check_cancel(cancel, shutdown)?;
    set_progress(progress, 0.06);
    log::info!("Stem: loading model {}", model_path.display());
    let (session, is_dml) = if force_cpu {
        // Пересборка после смерти устройства DML: сразу CPU-сессия.
        log::info!("Stem: rebuilding session on CPU (DirectML device removed)");
        (
            build_cpu_session(&env, &model_path).context("CPU session")?,
            false,
        )
    } else {
        match build_dml_session(&env, &model_path) {
            Ok(session) => {
                log::info!("Stem: DirectML session ready");
                (session, true)
            }
            Err(error) => {
                log::warn!(
                    "Stem: DirectML unavailable ({error:#}); falling back to CPU (separation will be slow)"
                );
                (
                    build_cpu_session(&env, &model_path).context("CPU session")?,
                    false,
                )
            }
        }
    };
    set_progress(progress, 0.08);
    // Сессия держит копию Environment, поэтому среда живёт столько же,
    // сколько сессия (см. `SharedSessionInner::_environment`).
    Ok((session, is_dml))
}

fn build_dml_session(env: &ort::environment::Environment, model: &Path) -> Result<Session> {
    let provider = DirectML::default().build();
    let mut builder = Session::builder(env)
        .map_err(ort_error)?
        .with_execution_providers([provider])
        .map_err(ort_error)?
        .with_dimension_override("batch_size", 1)
        .map_err(ort_error)?;
    builder.commit_from_file(model).map_err(ort_error)
}

fn build_cpu_session(env: &ort::environment::Environment, model: &Path) -> Result<Session> {
    Session::builder(env)
        .map_err(ort_error)?
        .with_dimension_override("batch_size", 1)
        .map_err(ort_error)?
        .commit_from_file(model)
        .map_err(ort_error)
}

fn find_runtime_dir() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(dir) = std::env::var_os("WINPLAYER_ORT_DIR") {
        candidates.push(PathBuf::from(dir));
    }
    candidates.extend(asset_candidates("ort"));
    candidates
        .into_iter()
        .find(|dir| dir.join("onnxruntime.dll").is_file() && dir.join("DirectML.dll").is_file())
}

/// Пути вида `<root>/assets/<rel>` рядом с exe, в корне проекта и в cwd.
fn asset_candidates(rel: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(root) = std::env::var_os("WINPLAYER_ASSET_ROOT") {
        out.push(PathBuf::from(root).join("assets").join(rel));
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        // Портативная раскладка: exe и assets рядом.
        out.push(dir.join("assets").join(rel));
        // Сборка cargo: target\debug|release\winplayer.exe → корень проекта.
        if let Some(project) = dir.parent().and_then(Path::parent) {
            out.push(project.join("assets").join(rel));
        }
        // Иногда runtime кладут прямо рядом с exe (папка ort).
        out.push(dir.join(rel));
    }
    out.push(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("assets")
            .join(rel),
    );
    if let Ok(cwd) = std::env::current_dir() {
        out.push(cwd.join("assets").join(rel));
        out.push(cwd.join(rel));
    }
    out
}

fn cache_root() -> Result<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    Ok(base.join("Winplayer"))
}

fn ensure_model(
    cancel: &AtomicBool,
    progress: &AtomicU32,
    shutdown: &AtomicBool,
) -> Result<PathBuf> {
    if let Some(explicit) = std::env::var_os("WINPLAYER_STEM_MODEL") {
        let path = PathBuf::from(explicit);
        if !path.is_file() {
            bail!(
                "модель из WINPLAYER_STEM_MODEL не найдена: {}",
                path.display()
            );
        }
        verify_model(&path)?;
        return Ok(path);
    }

    for dir in asset_candidates("models") {
        let candidate = dir.join(MODEL_FILE);
        if candidate.is_file() {
            match verify_model(&candidate) {
                Ok(()) => return Ok(candidate),
                Err(error) => log::warn!("Stem: {}: {error:#}", candidate.display()),
            }
        }
    }

    let cache_dir = cache_root()?.join("models");
    let target = cache_dir.join(MODEL_FILE);
    if target.is_file() {
        match verify_model(&target) {
            Ok(()) => return Ok(target),
            Err(error) => {
                log::warn!("Stem: повреждённая модель в кэше ({error:#}); перекачиваем");
                let _ = fs::remove_file(&target);
            }
        }
    }

    fs::create_dir_all(&cache_dir).with_context(|| format!("создание {}", cache_dir.display()))?;
    let tmp = cache_dir.join(format!("{MODEL_FILE}.part-{}", std::process::id()));
    let _ = fs::remove_file(&tmp);
    log::info!("Stem: downloading model {MODEL_FILE} ({MODEL_SIZE} bytes) from {MODEL_URL}");
    set_progress(progress, 0.045);
    download_model(&tmp, cancel, shutdown).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })?;
    check_cancel(cancel, shutdown)?;
    verify_model(&tmp)?;
    if target.exists() {
        let _ = fs::remove_file(&target);
    }
    fs::rename(&tmp, &target)
        .with_context(|| format!("переименование {} → {}", tmp.display(), target.display()))?;
    log::info!("Stem: model saved to {}", target.display());
    Ok(target)
}

fn verify_model(path: &Path) -> Result<()> {
    let meta = fs::metadata(path).with_context(|| format!("модель {}", path.display()))?;
    if meta.len() != MODEL_SIZE {
        bail!(
            "размер модели {} байт вместо ожидаемых {MODEL_SIZE}",
            meta.len()
        );
    }
    let mut file = File::open(path).with_context(|| format!("открытие {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 256 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    if hex != MODEL_SHA256 {
        bail!("SHA-256 модели не совпал: получено {hex}, ожидалось {MODEL_SHA256}");
    }
    Ok(())
}

fn download_model(destination: &Path, cancel: &AtomicBool, shutdown: &AtomicBool) -> Result<()> {
    let dest = destination
        .to_str()
        .ok_or_else(|| anyhow!("путь загрузки не в UTF-8: {}", destination.display()))?;
    let curl_args = [
        "-L",
        "--fail",
        "--silent",
        "--show-error",
        "--retry",
        "3",
        "-o",
        dest,
        MODEL_URL,
    ];
    match run_download("curl.exe", &curl_args, cancel, shutdown) {
        Ok(()) => return Ok(()),
        Err(error) if error.to_string() == "cancelled" => return Err(error),
        Err(error) => log::warn!("Stem: curl download failed ({error}); trying PowerShell"),
    }
    let script = format!(
        "$ErrorActionPreference='Stop'; Invoke-WebRequest -UseBasicParsing -Uri '{}' -OutFile '{}'",
        MODEL_URL,
        dest.replace('\'', "''")
    );
    let ps_args = [
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-Command",
        &script,
    ];
    run_download("powershell.exe", &ps_args, cancel, shutdown)
}

fn run_download(
    program: &str,
    args: &[&str],
    cancel: &AtomicBool,
    shutdown: &AtomicBool,
) -> Result<()> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command
        .spawn()
        .with_context(|| format!("запуск {program}"))?;
    let status = loop {
        if cancelled(cancel, shutdown) {
            let _ = child.kill();
            let _ = child.wait();
            bail!("cancelled");
        }
        if let Some(status) = child.try_wait().with_context(|| program.to_string())? {
            break status;
        }
        thread::sleep(Duration::from_millis(50));
    };
    if !status.success() {
        bail!("{program} завершился с ошибкой: {status}");
    }
    Ok(())
}

/// Быстрое декодирование WAV 44,1 кГц напрямую через `hound`, без rodio.
///
/// Модель работает именно на 44,1 кГц, поэтому WAV в родной частоте не
/// нужно прогонять через по-сэмпловый `Decoder` rodio и ресемплер: на
/// 3,5-минутном треке это экономит ~18 с из ~27 с фоновой задачи.
/// Поддерживаются mono/stereo и PCM 8/16/24/32 бит и float 32.
///
/// Возвращает `Ok(None)`, если файл не WAV 44,1 кГц или формат необычный:
/// тогда вызывающий идёт общим путём [`AudioPlayer::open_source`].
fn decode_wav_direct(
    path: &Path,
    cancel: &AtomicBool,
    shutdown: &AtomicBool,
) -> Result<Option<(Vec<f32>, Vec<f32>)>> {
    let is_wav = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("wav") || ext.eq_ignore_ascii_case("wave"));
    if !is_wav {
        return Ok(None);
    }
    let file = File::open(path).with_context(|| format!("открытие {}", path.display()))?;
    let reader = match hound::WavReader::new(BufReader::with_capacity(1 << 20, file)) {
        Ok(reader) => reader,
        Err(_) => return Ok(None),
    };
    let spec = reader.spec();
    let supported = matches!(
        (spec.sample_format, spec.bits_per_sample),
        (hound::SampleFormat::Float, 32) | (hound::SampleFormat::Int, 8 | 16 | 24 | 32)
    );
    if spec.sample_rate != SAMPLE_RATE || !supported || !(1..=2).contains(&spec.channels) {
        return Ok(None);
    }
    let started = Instant::now();
    let channels = spec.channels as usize;
    let frames = reader.duration() as usize;
    let mut left = Vec::with_capacity(frames);
    let mut right = Vec::with_capacity(frames);
    match (spec.sample_format, spec.bits_per_sample) {
        (hound::SampleFormat::Float, 32) => read_wav_pairs(
            reader,
            channels,
            cancel,
            shutdown,
            &mut left,
            &mut right,
            |sample: f32| sample,
        )?,
        (hound::SampleFormat::Int, 8) => read_wav_pairs(
            reader,
            channels,
            cancel,
            shutdown,
            &mut left,
            &mut right,
            |sample: i8| f32::from(sample) / 128.0,
        )?,
        (hound::SampleFormat::Int, 16) => read_wav_pairs(
            reader,
            channels,
            cancel,
            shutdown,
            &mut left,
            &mut right,
            |sample: i16| f32::from(sample) / 32_768.0,
        )?,
        (hound::SampleFormat::Int, 24) => read_wav_pairs(
            reader,
            channels,
            cancel,
            shutdown,
            &mut left,
            &mut right,
            |sample: i32| sample as f32 / 8_388_608.0,
        )?,
        (hound::SampleFormat::Int, 32) => read_wav_pairs(
            reader,
            channels,
            cancel,
            shutdown,
            &mut left,
            &mut right,
            |sample: i32| sample as f32 / 2_147_483_648.0,
        )?,
        _ => unreachable!("формат WAV отфильтрован выше"),
    }
    if left.is_empty() {
        bail!("в файле нет декодируемого звука");
    }
    log::info!(
        "Stem: WAV decoded directly — {} frames in {:.2}s",
        left.len(),
        started.elapsed().as_secs_f64()
    );
    Ok(Some((left, right)))
}

/// Читает все сэмплы WAV в два канала, приводя целые к `[-1, 1]`.
///
/// Mono дублируется в оба канала; для stereo кадр — пара соседних сэмплов.
fn read_wav_pairs<S, F>(
    reader: hound::WavReader<BufReader<File>>,
    channels: usize,
    cancel: &AtomicBool,
    shutdown: &AtomicBool,
    left: &mut Vec<f32>,
    right: &mut Vec<f32>,
    convert: F,
) -> Result<()>
where
    S: hound::Sample,
    F: Fn(S) -> f32,
{
    let mut samples = reader.into_samples::<S>();
    loop {
        let first = match samples.next() {
            Some(Ok(sample)) => convert(sample),
            Some(Err(error)) => bail!("чтение WAV: {error}"),
            None => break,
        };
        let second = if channels == 1 {
            first
        } else {
            match samples.next() {
                Some(Ok(sample)) => convert(sample),
                Some(Err(error)) => bail!("чтение WAV: {error}"),
                None => break,
            }
        };
        left.push(first);
        right.push(second);
        if left.len().is_multiple_of(65_536) {
            check_cancel(cancel, shutdown)?;
        }
    }
    Ok(())
}

fn decode_input(
    path: &Path,
    cancel: &AtomicBool,
    shutdown: &AtomicBool,
    progress: &AtomicU32,
) -> Result<(Vec<f32>, Vec<f32>)> {
    set_progress(progress, 0.09);
    if let Some(decoded) = decode_wav_direct(path, cancel, shutdown)? {
        set_progress(progress, 0.10);
        return Ok(decoded);
    }
    let source = AudioPlayer::open_source(path)
        .with_context(|| format!("декодирование {}", path.display()))?;
    let mut source = convert::adapt(source, Some(SAMPLE_RATE));
    if source.sample_rate() != SAMPLE_RATE {
        bail!(
            "не удалось привести частоту {} Гц к {SAMPLE_RATE} Гц",
            source.sample_rate()
        );
    }
    let channels = source.channels().max(1) as usize;
    let hint = source
        .total_duration()
        .map(|duration| (duration.as_secs_f64() * SAMPLE_RATE as f64) as usize)
        .unwrap_or(0);
    let mut left = Vec::with_capacity(hint);
    let mut right = Vec::with_capacity(hint);
    let mut frame = vec![0.0f32; channels];
    loop {
        let mut got = 0usize;
        while got < channels {
            match source.next() {
                Some(sample) => {
                    frame[got] = sample;
                    got += 1;
                }
                None => break,
            }
        }
        if got < channels {
            break;
        }
        left.push(frame[0]);
        right.push(if channels > 1 { frame[1] } else { frame[0] });
        if left.len() % 65_536 == 0 {
            check_cancel(cancel, shutdown)?;
        }
    }
    if left.is_empty() {
        bail!("в файле нет декодируемого звука");
    }
    set_progress(progress, 0.10);
    Ok((left, right))
}

fn demix(
    left: &[f32],
    right: &[f32],
    session: &mut Session,
    cancel: &AtomicBool,
    progress: &AtomicU32,
    shutdown: &AtomicBool,
) -> Result<(Vec<f32>, Vec<f32>)> {
    let stft = Stft::new();
    let t_total = left.len();
    let pad = GEN_SIZE + TRIM - (t_total % GEN_SIZE);
    let mixture_len = TRIM + t_total + pad;
    let read = |channel: &[f32], idx: usize| -> f32 {
        if idx < TRIM {
            0.0
        } else if idx < TRIM + t_total {
            channel[idx - TRIM]
        } else {
            0.0
        }
    };
    let step = ((1.0 - OVERLAP) * CHUNK_SIZE as f32) as usize;
    let mut result_l = vec![0.0f32; mixture_len];
    let mut result_r = vec![0.0f32; mixture_len];
    let mut divider_l = vec![0.0f32; mixture_len];
    let mut divider_r = vec![0.0f32; mixture_len];
    let total_chunks = mixture_len.div_ceil(step).max(1);
    let mut chunk_index = 0usize;
    let mut i = 0usize;
    // Пофазная диагностика: stft / сессия модели / istft+микш — одна строка
    // итогом, чтобы видеть, где на самом деле время (GPU или CPU).
    let mut phase_stft = 0.0f64;
    let mut phase_run = 0.0f64;
    let mut phase_istft = 0.0f64;
    while i < mixture_len {
        check_cancel(cancel, shutdown)?;
        let end = (i + CHUNK_SIZE).min(mixture_len);
        let actual = end - i;
        let mut part_l = vec![0.0f32; CHUNK_SIZE];
        let mut part_r = vec![0.0f32; CHUNK_SIZE];
        for k in 0..actual {
            part_l[k] = read(left, i + k);
            part_r[k] = read(right, i + k);
        }
        let t0 = Instant::now();
        let spek = stft.forward(&part_l, &part_r);
        phase_stft += t0.elapsed().as_secs_f64();
        let t1 = Instant::now();
        let outputs = session
            .run(ort::inputs![
                "input" => TensorRef::from_array_view(&spek).map_err(ort_error)?
            ])
            .map_err(ort_error)?;
        let pred = outputs[0].try_extract_array::<f32>().map_err(ort_error)?;
        let pred_owned = pred
            .to_owned()
            .into_dimensionality::<ndarray::Ix4>()
            .map_err(|error| anyhow!("форма выхода модели: {error}"))?;
        phase_run += t1.elapsed().as_secs_f64();
        let t2 = Instant::now();
        let (out_l, out_r) = stft.inverse(&pred_owned);
        let window = symmetric_hann(actual);
        for k in 0..actual {
            let w = window[k];
            result_l[i + k] += out_l[k] * w;
            result_r[i + k] += out_r[k] * w;
            divider_l[i + k] += w;
            divider_r[i + k] += w;
        }
        phase_istft += t2.elapsed().as_secs_f64();
        chunk_index += 1;
        let fraction = chunk_index as f32 / total_chunks as f32;
        set_progress(progress, 0.10 + 0.87 * fraction);
        i += step;
        // Дыхание для GPU: между чанками рендерер успевает отправить кадр.
        if chunk_index < total_chunks && !shutdown.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(STEM_CHUNK_PAUSE_MS));
        }
    }
    log::info!(
        "Stem: demix phases — stft {:.0} ms, model {:.0} ms, istft {:.0} ms",
        phase_stft * 1000.0,
        phase_run * 1000.0,
        phase_istft * 1000.0
    );
    let mut vocals_l = vec![0.0f32; t_total];
    let mut vocals_r = vec![0.0f32; t_total];
    for k in 0..t_total {
        vocals_l[k] = result_l[TRIM + k] / divider_l[TRIM + k].max(1e-8) * COMPENSATE;
        vocals_r[k] = result_r[TRIM + k] / divider_r[TRIM + k].max(1e-8) * COMPENSATE;
    }
    Ok((vocals_l, vocals_r))
}

#[allow(clippy::too_many_arguments)]
fn write_cache(
    paths: &StemPaths,
    mix_l: &[f32],
    mix_r: &[f32],
    vocals_l: &[f32],
    vocals_r: &[f32],
    cancel: &AtomicBool,
    progress: &AtomicU32,
    shutdown: &AtomicBool,
) -> Result<()> {
    let parent = paths
        .vocals
        .parent()
        .ok_or_else(|| anyhow!("у кэша нет родительского каталога"))?;
    fs::create_dir_all(parent).with_context(|| format!("создание {}", parent.display()))?;
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let tag = format!("{}-{unique}", std::process::id());
    let tmp_vocals = temp_sibling(&paths.vocals, &tag);
    let tmp_inst = temp_sibling(&paths.instrumental, &tag);
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: SAMPLE_RATE,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let write_result = (|| -> Result<()> {
        let mut vocals = hound::WavWriter::create(&tmp_vocals, spec)
            .with_context(|| format!("создание {}", tmp_vocals.display()))?;
        let mut inst = hound::WavWriter::create(&tmp_inst, spec)
            .with_context(|| format!("создание {}", tmp_inst.display()))?;
        for k in 0..mix_l.len() {
            if k % 65_536 == 0 {
                check_cancel(cancel, shutdown)?;
                set_progress(
                    progress,
                    0.97 + 0.025 * (k as f32 / mix_l.len().max(1) as f32),
                );
            }
            let vl = vocals_l[k];
            let vr = vocals_r[k];
            vocals.write_sample(vl)?;
            vocals.write_sample(vr)?;
            inst.write_sample(mix_l[k] - vl)?;
            inst.write_sample(mix_r[k] - vr)?;
        }
        vocals.finalize()?;
        inst.finalize()?;
        Ok(())
    })();
    if let Err(error) = write_result {
        let _ = fs::remove_file(&tmp_vocals);
        let _ = fs::remove_file(&tmp_inst);
        return Err(error);
    }
    set_progress(progress, 0.997);
    check_cancel(cancel, shutdown)?;
    for (tmp, destination) in [
        (&tmp_vocals, &paths.vocals),
        (&tmp_inst, &paths.instrumental),
    ] {
        if destination.exists() {
            let _ = fs::remove_file(destination);
        }
        fs::rename(tmp, destination).with_context(|| {
            format!(
                "переименование {} → {}",
                tmp.display(),
                destination.display()
            )
        })?;
    }
    Ok(())
}

fn temp_sibling(path: &Path, tag: &str) -> PathBuf {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("stem.wav");
    path.with_file_name(format!("{name}.{tag}.tmp"))
}

fn source_fingerprint(path: &Path) -> Result<String> {
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let meta = fs::metadata(path).with_context(|| format!("файл {}", path.display()))?;
    let modified = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|time| (time.as_secs(), time.subsec_nanos()))
        .unwrap_or((0, 0));
    let mut hasher = Sha256::new();
    hasher.update(canonical.to_string_lossy().as_bytes());
    hasher.update(meta.len().to_le_bytes());
    hasher.update(modified.0.to_le_bytes());
    hasher.update(modified.1.to_le_bytes());
    hasher.update(MODEL_SHA256.as_bytes());
    hasher.update(b"stem-cache-v1");
    let digest = hasher.finalize();
    let mut key = String::with_capacity(40);
    for byte in &digest[..20] {
        use std::fmt::Write as _;
        let _ = write!(&mut key, "{byte:02x}");
    }
    Ok(key)
}

fn cache_paths_for(source: &Path) -> Result<StemPaths> {
    let key = source_fingerprint(source)?;
    let dir = cache_root()?.join("stems");
    Ok(StemPaths {
        vocals: dir.join(format!("{key}.vocals.wav")),
        instrumental: dir.join(format!("{key}.instrumental.wav")),
        frames: 0,
    })
}

fn valid_wav_frames(path: &Path) -> Option<u32> {
    let reader = hound::WavReader::open(path).ok()?;
    let spec = reader.spec();
    if spec.channels != 2
        || spec.sample_rate != SAMPLE_RATE
        || spec.bits_per_sample != 32
        || spec.sample_format != hound::SampleFormat::Float
    {
        return None;
    }
    let frames = reader.duration();
    (frames > 0).then_some(frames)
}

/// Проверяет, что оба стема текущего трека уже лежат в кэше.
pub(crate) fn cache_paths(source: &Path) -> Option<StemPaths> {
    let mut paths = cache_paths_for(source).ok()?;
    let vocals = valid_wav_frames(&paths.vocals)?;
    let instrumental = valid_wav_frames(&paths.instrumental)?;
    if vocals != instrumental {
        return None;
    }
    paths.frames = vocals;
    Some(paths)
}

/// Сохраняет обработанные стемы `source` в папку `dir` (обычно «Загрузки»).
///
/// Файлы кэша — уже готовые WAV 44,1 кГц f32 stereo; они копируются под
/// понятными именами `<трек> - вокал.wav` и `<трек> - инструментал.wav`.
/// Существующие файлы не перезаписываются: следующая пара получает суффикс
/// ` (2)`, ` (3)` и т. д. Копия каждого файла пишется во временный файл рядом
/// и переименовывается, поэтому недокачанный файл в папке не появляется.
pub(crate) fn export_to_directory(
    source: &Path,
    paths: &StemPaths,
    dir: &Path,
) -> Result<Vec<PathBuf>> {
    fs::create_dir_all(dir).with_context(|| format!("создание {}", dir.display()))?;
    let base = export_base_name(source);
    let (vocals, instrumental) = export_pair_paths(dir, &base);
    let mut saved = Vec::with_capacity(2);
    for (src, dst) in [
        (&paths.vocals, &vocals),
        (&paths.instrumental, &instrumental),
    ] {
        if let Err(error) = copy_file_atomically(src, dst) {
            for path in &saved {
                let _ = fs::remove_file(path);
            }
            return Err(error);
        }
        saved.push(dst.clone());
    }
    Ok(saved)
}

/// Имя трека для файлов в «Загрузках»: без расширения и недопустимых в
/// имени файла символов; пустое имя заменяется на `track`.
fn export_base_name(source: &Path) -> String {
    let raw = source
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or("track");
    let cleaned: String = raw
        .chars()
        .map(|ch| {
            if ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
            {
                '_'
            } else {
                ch
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_end_matches(['.', ' ']);
    if trimmed.is_empty() {
        "track".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Свободная пара путей для вокала и инструментала в `dir`.
fn export_pair_paths(dir: &Path, base: &str) -> (PathBuf, PathBuf) {
    for index in 1u32..=99_999 {
        let name = if index == 1 {
            base.to_owned()
        } else {
            format!("{base} ({index})")
        };
        let vocals = dir.join(format!("{name} - вокал.wav"));
        let instrumental = dir.join(format!("{name} - инструментал.wav"));
        if !vocals.exists() && !instrumental.exists() {
            return (vocals, instrumental);
        }
    }
    // Практически недостижимо: даже тысячи сохранений одной песни не
    // исчерпают 99999 суффиксов. Крайний случай всё равно не затирает
    // существующие файлы.
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let name = format!("{base} ({unique})");
    (
        dir.join(format!("{name} - вокал.wav")),
        dir.join(format!("{name} - инструментал.wav")),
    )
}

fn copy_file_atomically(src: &Path, dst: &Path) -> Result<()> {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let tmp = temp_sibling(dst, &format!("{}-{unique}", std::process::id()));
    let result = fs::copy(src, &tmp)
        .with_context(|| format!("копирование {} → {}", src.display(), tmp.display()))
        .and_then(|_| {
            fs::rename(&tmp, dst)
                .with_context(|| format!("переименование {} → {}", tmp.display(), dst.display()))
        });
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Источник воспроизведения двух синхронных стемов с плавным переключением.
pub(crate) struct StemSource {
    vocals: hound::WavReader<BufReader<File>>,
    instrumental: hound::WavReader<BufReader<File>>,
    mode: Arc<AtomicU8>,
    voice_gain: f32,
    inst_gain: f32,
    gain_coeff: f32,
    pending: [f32; 2],
    sample_pos: usize,
    total_frames: u32,
    finished: bool,
}

impl StemSource {
    pub(crate) fn open(paths: &StemPaths, mode: Arc<AtomicU8>) -> Result<Self> {
        let vocals = hound::WavReader::open(&paths.vocals)
            .with_context(|| format!("открытие {}", paths.vocals.display()))?;
        let instrumental = hound::WavReader::open(&paths.instrumental)
            .with_context(|| format!("открытие {}", paths.instrumental.display()))?;
        for (name, reader) in [("vocals", &vocals), ("instrumental", &instrumental)] {
            let spec = reader.spec();
            if spec.channels != 2
                || spec.sample_rate != SAMPLE_RATE
                || spec.bits_per_sample != 32
                || spec.sample_format != hound::SampleFormat::Float
            {
                bail!("стем {name} имеет неподдерживаемый формат WAV");
            }
        }
        let total_frames = vocals.duration().min(instrumental.duration());
        if total_frames != vocals.duration() || total_frames != instrumental.duration() {
            bail!("стемы имеют разную длину");
        }
        let current = StemMode::from_bits(mode.load(Ordering::Acquire));
        let (voice_gain, inst_gain) = current.gains();
        let gain_coeff = 1.0 - (-1.0 / (SAMPLE_RATE as f32 * 0.006)).exp();
        Ok(Self {
            vocals,
            instrumental,
            mode,
            voice_gain,
            inst_gain,
            gain_coeff,
            pending: [0.0; 2],
            sample_pos: 2,
            total_frames,
            finished: false,
        })
    }

    fn read_frame(
        reader: &mut hound::WavReader<BufReader<File>>,
    ) -> std::result::Result<Option<(f32, f32)>, hound::Error> {
        let mut samples = reader.samples::<f32>();
        let left = match samples.next() {
            Some(Ok(value)) => value,
            Some(Err(error)) => return Err(error),
            None => return Ok(None),
        };
        let right = match samples.next() {
            Some(Ok(value)) => value,
            Some(Err(error)) => return Err(error),
            None => return Ok(None),
        };
        Ok(Some((left, right)))
    }

    fn apply_target_gains(&mut self) {
        let (voice_gain, inst_gain) =
            StemMode::from_bits(self.mode.load(Ordering::Relaxed)).gains();
        self.voice_gain = voice_gain;
        self.inst_gain = inst_gain;
    }
}

impl Iterator for StemSource {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        if self.sample_pos < 2 {
            let sample = self.pending[self.sample_pos];
            self.sample_pos += 1;
            return Some(sample);
        }
        if self.finished {
            return None;
        }
        let vocals = match Self::read_frame(&mut self.vocals) {
            Ok(Some(frame)) => frame,
            Ok(None) | Err(_) => {
                self.finished = true;
                return None;
            }
        };
        let inst = match Self::read_frame(&mut self.instrumental) {
            Ok(Some(frame)) => frame,
            Ok(None) | Err(_) => {
                self.finished = true;
                return None;
            }
        };
        let (target_v, target_i) = StemMode::from_bits(self.mode.load(Ordering::Relaxed)).gains();
        self.voice_gain += (target_v - self.voice_gain) * self.gain_coeff;
        self.inst_gain += (target_i - self.inst_gain) * self.gain_coeff;
        if (target_v - self.voice_gain).abs() < 1e-6 {
            self.voice_gain = target_v;
        }
        if (target_i - self.inst_gain).abs() < 1e-6 {
            self.inst_gain = target_i;
        }
        self.pending[0] = vocals.0 * self.voice_gain + inst.0 * self.inst_gain;
        self.pending[1] = vocals.1 * self.voice_gain + inst.1 * self.inst_gain;
        self.sample_pos = 1;
        Some(self.pending[0])
    }
}

impl Source for StemSource {
    fn current_frame_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> u16 {
        2
    }

    fn sample_rate(&self) -> u32 {
        SAMPLE_RATE
    }

    fn total_duration(&self) -> Option<Duration> {
        Some(Duration::from_secs_f64(
            self.total_frames as f64 / SAMPLE_RATE as f64,
        ))
    }

    fn try_seek(&mut self, pos: Duration) -> std::result::Result<(), SeekError> {
        let frame = (pos.as_secs_f64() * SAMPLE_RATE as f64).round() as i64;
        let frame = frame.clamp(0, self.total_frames as i64) as u32;
        self.vocals.seek(frame).map_err(|error| {
            SeekError::Other(Box::new(std::io::Error::other(format!(
                "seek vocals: {error}"
            ))))
        })?;
        self.instrumental.seek(frame).map_err(|error| {
            SeekError::Other(Box::new(std::io::Error::other(format!(
                "seek instrumental: {error}"
            ))))
        })?;
        self.sample_pos = 2;
        self.finished = false;
        self.apply_target_gains();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "wp-stem-test-{}-{tag}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_test_stem(path: &Path, left: f32, right: f32, frames: usize) {
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: SAMPLE_RATE,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut writer = hound::WavWriter::create(path, spec).unwrap();
        for _ in 0..frames {
            writer.write_sample(left).unwrap();
            writer.write_sample(right).unwrap();
        }
        writer.finalize().unwrap();
    }

    #[test]
    fn stem_source_crossfades_between_vocals_and_instrumental() {
        let dir = temp_dir("crossfade");
        let vocals = dir.join("v.wav");
        let inst = dir.join("i.wav");
        write_test_stem(&vocals, 1.0, 0.5, 44_100);
        write_test_stem(&inst, 0.25, -0.25, 44_100);
        let paths = StemPaths {
            vocals,
            instrumental: inst,
            frames: 44_100,
        };
        let mode = Arc::new(AtomicU8::new(StemMode::Vocals.bits()));
        let mut source = StemSource::open(&paths, Arc::clone(&mode)).unwrap();
        assert_eq!(source.channels(), 2);
        assert_eq!(source.sample_rate(), SAMPLE_RATE);
        assert_eq!(source.total_duration(), Some(Duration::from_secs(1)));

        // Вокал: левый 1.0, правый 0.5.
        let left = source.next().unwrap();
        let right = source.next().unwrap();
        assert!((left - 1.0).abs() < 1e-6);
        assert!((right - 0.5).abs() < 1e-6);

        // Переключаемся на инструментал: за несколько тысяч кадров гейны
        // плавно сходятся к (0, 1), без ступеньки в первом кадре.
        mode.store(StemMode::Instrumental.bits(), Ordering::Release);
        let first_l = source.next().unwrap();
        assert!(first_l > 0.99, "crossfade must not jump: {first_l}");
        // Три пропуска ставят источник на границу кадра (лево/право
        // чередуются): первый вызов отдал левый канал прочитанного кадра,
        // дальше идут правый и следующий полный кадр — чётное число.
        for _ in 0..3 {
            let _ = source.next().unwrap();
        }
        // Пропускаем ~60 мс, чтобы сглаживание завершилось.
        let mut last_l = 0.0;
        let mut last_r = 0.0;
        for _ in 0..3000 {
            last_l = source.next().unwrap();
            last_r = source.next().unwrap();
        }
        assert!((last_l - 0.25).abs() < 1e-4, "left={last_l}");
        assert!((last_r + 0.25).abs() < 1e-4, "right={last_r}");

        // Микс — сумма стемов: 1.25 и 0.25.
        mode.store(StemMode::Mix.bits(), Ordering::Release);
        for _ in 0..3000 {
            last_l = source.next().unwrap();
            last_r = source.next().unwrap();
        }
        assert!((last_l - 1.25).abs() < 1e-4, "left={last_l}");
        assert!((last_r - 0.25).abs() < 1e-4, "right={last_r}");

        // Перемотка позиционирует оба стема и сбрасывает историю.
        source.try_seek(Duration::from_millis(500)).unwrap();
        let left = source.next().unwrap();
        assert!((left - 1.25).abs() < 1e-4);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn periodic_hann_and_reflection_match_reference_points() {
        let window = periodic_hann(8);
        assert!((window[0]).abs() < 1e-6);
        assert!((window[4] - 1.0).abs() < 1e-6);
        // Отражение как у numpy/torch `pad(mode='reflect')`: без дублирования
        // крайних отсчётов, период 2·(n-1). Эталон — np.pad в mdx_proto.py.
        assert_eq!(reflect_index(-1, 4), 1);
        assert_eq!(reflect_index(4, 4), 2);
        assert_eq!(reflect_index(-5, 4), 1);
        assert_eq!(reflect_index(3, 1), 0);
    }

    #[test]
    fn direct_wav_decode_reads_float_stereo_and_pcm_mono() {
        let dir = temp_dir("wav-direct");
        let cancel = AtomicBool::new(false);
        let shutdown = AtomicBool::new(false);

        // Float 32 stereo: значения переносятся без изменений.
        let stereo = dir.join("float.wav");
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: SAMPLE_RATE,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut writer = hound::WavWriter::create(&stereo, spec).unwrap();
        for frame in 0..4_i32 {
            writer.write_sample(frame as f32 / 8.0).unwrap();
            writer.write_sample(-(frame as f32) / 8.0).unwrap();
        }
        writer.finalize().unwrap();
        let (left, right) = decode_wav_direct(&stereo, &cancel, &shutdown)
            .unwrap()
            .expect("WAV 44,1 кГц должен идти быстрым путём");
        assert_eq!(left.len(), 4);
        for frame in 0..4_i32 {
            assert_eq!(left[frame as usize], frame as f32 / 8.0);
            assert_eq!(right[frame as usize], -(frame as f32) / 8.0);
        }

        // PCM 16 mono: дублируется в оба канала, шкала [-1, 1).
        let mono = dir.join("mono16.wav");
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: SAMPLE_RATE,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(&mono, spec).unwrap();
        for sample in [0_i16, 16_384, -32_768, 8_192] {
            writer.write_sample(sample).unwrap();
        }
        writer.finalize().unwrap();
        let (left, right) = decode_wav_direct(&mono, &cancel, &shutdown)
            .unwrap()
            .unwrap();
        assert_eq!(left, vec![0.0, 0.5, -1.0, 0.25]);
        assert_eq!(left, right);

        // PCM 24 stereo: hound отдаёт знаковое 24-битное значение в i32.
        let pcm24 = dir.join("stereo24.wav");
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: SAMPLE_RATE,
            bits_per_sample: 24,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(&pcm24, spec).unwrap();
        writer.write_sample(4_194_304_i32).unwrap();
        writer.write_sample(-2_097_152_i32).unwrap();
        writer.finalize().unwrap();
        let (left, right) = decode_wav_direct(&pcm24, &cancel, &shutdown)
            .unwrap()
            .unwrap();
        assert_eq!(left, vec![0.5]);
        assert_eq!(right, vec![-0.25]);

        // Другая частота и не-WAV — отдаём общему декодеру.
        let other_rate = dir.join("48k.wav");
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 48_000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut writer = hound::WavWriter::create(&other_rate, spec).unwrap();
        writer.write_sample(0.25_f32).unwrap();
        writer.write_sample(0.25_f32).unwrap();
        writer.finalize().unwrap();
        assert!(
            decode_wav_direct(&other_rate, &cancel, &shutdown)
                .unwrap()
                .is_none()
        );
        let flac = dir.join("track.flac");
        assert!(
            decode_wav_direct(&flac, &cancel, &shutdown)
                .unwrap()
                .is_none()
        );

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn stem_cache_paths_are_created_for_existing_source_and_validated() {
        let dir = temp_dir("cache-paths");
        let source = dir.join("track.wav");
        write_test_stem(&source, 0.1, 0.1, 128);
        let paths = cache_paths_for(&source).unwrap();
        assert_ne!(paths.vocals, paths.instrumental);
        assert!(cache_paths(&source).is_none());
        // Имитируем готовый кэш.
        let cache_dir = paths.vocals.parent().unwrap();
        fs::create_dir_all(cache_dir).unwrap();
        write_test_stem(&paths.vocals, 0.2, 0.2, 128);
        write_test_stem(&paths.instrumental, 0.3, 0.3, 128);
        let found = cache_paths(&source).unwrap();
        assert_eq!(found.frames, 128);
        let _ = fs::remove_file(&paths.vocals);
        let _ = fs::remove_file(&paths.instrumental);
        let _ = fs::remove_dir_all(dir);
    }

    /// Полный путь фонового потока: загрузка runtime/модели, DML-сессия,
    /// разделение и запись кэша. Ручной e2e-тест (нужны трек и `assets/ort`):
    ///
    /// ```text
    /// cargo test -p wp-audio worker_separates -- --ignored --nocapture
    /// ```
    #[test]
    #[ignore = "e2e: нужны трек и runtime ONNX Runtime/DirectML"]
    fn worker_separates_track_end_to_end() {
        let track = std::env::var_os("WINPLAYER_STEM_E2E_TRACK")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/stemtest/test_20s.wav")
            });
        assert!(track.is_file(), "нет тестового трека: {}", track.display());

        let worker = Worker::spawn();
        let cancel = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(AtomicU32::new(0));
        worker
            .submit(1, track.clone(), Arc::clone(&cancel), Arc::clone(&progress))
            .expect("задача принята");

        let deadline = Instant::now() + Duration::from_secs(900);
        let result = loop {
            assert!(
                Instant::now() < deadline,
                "сепарация не завершилась за 15 минут"
            );
            if let Some(result) = worker.try_recv() {
                break result;
            }
            thread::sleep(Duration::from_millis(250));
        };
        let paths = match result.result {
            Ok(paths) => paths,
            Err(error) => panic!("сепарация {} не удалась: {error}", track.display()),
        };
        assert!(paths.vocals.is_file(), "нет кэша вокала");
        assert!(paths.instrumental.is_file(), "нет кэша инструментала");
        assert!(paths.frames > 0);
        // Кэш валидируется и находится по исходному пути трека.
        let found = cache_paths(&track).expect("кэш стемов найден");
        assert_eq!(found.frames, paths.frames);
        // Оба стема декодируются и имеют одинаковую длину.
        for path in [&paths.vocals, &paths.instrumental] {
            assert!(
                valid_wav_frames(path).is_some(),
                "битый кэш {}",
                path.display()
            );
        }
    }

    #[test]
    fn export_stems_copies_both_to_target_without_overwriting() {
        let root = temp_dir("export");
        let source = root.join("Песня: тест.wav");
        let cache = root.join("cache");
        fs::create_dir_all(&cache).unwrap();
        let paths = StemPaths {
            vocals: cache.join("v.wav"),
            instrumental: cache.join("i.wav"),
            frames: 128,
        };
        write_test_stem(&paths.vocals, 0.25, 0.5, 128);
        write_test_stem(&paths.instrumental, -0.25, -0.5, 128);

        let downloads = root.join("Downloads");
        let first = export_to_directory(&source, &paths, &downloads).unwrap();
        assert_eq!(
            first,
            vec![
                downloads.join("Песня_ тест - вокал.wav"),
                downloads.join("Песня_ тест - инструментал.wav"),
            ]
        );
        assert_eq!(
            valid_wav_frames(&first[0]),
            Some(128),
            "вокал сохранился как валидный WAV"
        );
        assert_eq!(
            fs::read(&first[0]).unwrap(),
            fs::read(&paths.vocals).unwrap()
        );
        assert_eq!(
            fs::read(&first[1]).unwrap(),
            fs::read(&paths.instrumental).unwrap()
        );

        // Повторное сохранение не затирает прежнюю пару.
        let second = export_to_directory(&source, &paths, &downloads).unwrap();
        assert_eq!(
            second,
            vec![
                downloads.join("Песня_ тест (2) - вокал.wav"),
                downloads.join("Песня_ тест (2) - инструментал.wav"),
            ]
        );
        assert!(first.iter().all(|path| path.is_file()));
        assert!(second.iter().all(|path| path.is_file()));

        // Ошибка на втором файле откатывает уже скопированный первый.
        fs::remove_file(&paths.instrumental).unwrap();
        assert!(export_to_directory(&source, &paths, &downloads).is_err());
        assert!(!downloads.join("Песня_ тест (3) - вокал.wav").exists());
        assert!(
            !downloads
                .join("Песня_ тест (3) - инструментал.wav")
                .exists()
        );
        assert!(second.iter().all(|path| path.is_file()));

        let _ = fs::remove_dir_all(root);
    }
}
