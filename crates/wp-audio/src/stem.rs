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
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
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
                    let src =
                        reflect_index(start as isize + k as isize - pad as isize, CHUNK_SIZE);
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
                    input[f] = Complex32::new(
                        spec[[0, c * 2, f, t]],
                        spec[[0, c * 2 + 1, f, t]],
                    );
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
        (it.next().expect("left channel"), it.next().expect("right channel"))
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

    pub(crate) fn submit(&self, generation: u64, path: PathBuf, cancel: Arc<AtomicBool>, progress: Arc<AtomicU32>) -> std::result::Result<(), String> {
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
    while let Ok(job) = job_rx.recv() {
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_job(&mut session, &job, &shutdown)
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
    job: &Job,
    shutdown: &AtomicBool,
) -> std::result::Result<StemPaths, String> {
    let started = Instant::now();
    let paths = cache_paths_for(&job.path).map_err(|error| format!("{error:#}"))?;
    set_progress(&job.progress, 0.01);
    check_cancel(&job.cancel, shutdown).map_err(|error| format!("{error:#}"))?;

    if session.is_none() {
        *session = Some(
            load_session(&job.cancel, &job.progress, shutdown).map_err(|e| format!("{e:#}"))?,
        );
    }
    check_cancel(&job.cancel, shutdown).map_err(|error| format!("{error:#}"))?;
    let session = session.as_mut().expect("session loaded above");
    let (left, right) = decode_input(&job.path, &job.cancel, shutdown, &job.progress)
        .map_err(|error| format!("{error:#}"))?;
    let (vocals_l, vocals_r) = demix(
        &left,
        &right,
        session,
        &job.cancel,
        &job.progress,
        shutdown,
    )
    .map_err(|error| format!("{error:#}"))?;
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
) -> Result<Session> {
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
    let session = match build_dml_session(&env, &model_path) {
        Ok(session) => {
            log::info!("Stem: DirectML session ready");
            session
        }
        Err(error) => {
            log::warn!(
                "Stem: DirectML unavailable ({error:#}); falling back to CPU (separation will be slow)"
            );
            build_cpu_session(&env, &model_path).context("CPU session")?
        }
    };
    set_progress(progress, 0.08);
    // Сессия держит копию Environment, поэтому среда живёт столько же,
    // сколько сессия (см. `SharedSessionInner::_environment`).
    Ok(session)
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
    candidates.into_iter().find(|dir| {
        dir.join("onnxruntime.dll").is_file() && dir.join("DirectML.dll").is_file()
    })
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
            bail!("модель из WINPLAYER_STEM_MODEL не найдена: {}", path.display());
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

    fs::create_dir_all(&cache_dir)
        .with_context(|| format!("создание {}", cache_dir.display()))?;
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
        bail!(
            "SHA-256 модели не совпал: получено {hex}, ожидалось {MODEL_SHA256}"
        );
    }
    Ok(())
}

fn download_model(
    destination: &Path,
    cancel: &AtomicBool,
    shutdown: &AtomicBool,
) -> Result<()> {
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
        if let Some(status) = child.try_wait().with_context(|| format!("{program}"))? {
            break status;
        }
        thread::sleep(Duration::from_millis(50));
    };
    if !status.success() {
        bail!("{program} завершился с ошибкой: {status}");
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
    let source = AudioPlayer::open_source(path).with_context(|| format!("декодирование {}", path.display()))?;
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
        let spek = stft.forward(&part_l, &part_r);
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
        let (out_l, out_r) = stft.inverse(&pred_owned);
        let window = symmetric_hann(actual);
        for k in 0..actual {
            let w = window[k];
            result_l[i + k] += out_l[k] * w;
            result_r[i + k] += out_r[k] * w;
            divider_l[i + k] += w;
            divider_r[i + k] += w;
        }
        chunk_index += 1;
        let fraction = chunk_index as f32 / total_chunks as f32;
        set_progress(progress, 0.10 + 0.87 * fraction);
        i += step;
    }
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
                set_progress(progress, 0.97 + 0.025 * (k as f32 / mix_l.len().max(1) as f32));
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
        let (voice_gain, inst_gain) = StemMode::from_bits(self.mode.load(Ordering::Relaxed)).gains();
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
        let (target_v, target_i) =
            StemMode::from_bits(self.mode.load(Ordering::Relaxed)).gains();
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
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../target/stemtest/test_20s.wav")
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
            assert!(valid_wav_frames(path).is_some(), "битый кэш {}", path.display());
        }
    }
}
