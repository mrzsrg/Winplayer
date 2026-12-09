//! Декодирование видеопотока через Windows Media Foundation.
//!
//! Аудио в приложении по-прежнему декодирует `wp-audio` (symphonia): это
//! сохраняет тембр, лимитер и VU-метры. Этот крейт отвечает только за
//! картинку: фоновый поток открывает файл через `IMFSourceReader`, выбирает
//! первый видеопоток, просит у Media Foundation кадры в `RGB32` и складывает
//! их в небольшую очередь. UI-поток забирает кадр, ближайший к текущей позиции
//! аудио, и отдаёт его в [`wp_ui::Renderer`].
//!
//! Media Foundation сам подбирает декодер (H.264/HEVC/MPEG-4 и т.д.) и при
//! необходимости вставляет Video Processor MFT для конвертации в RGB32,
//! поэтому отдельные кодеки в поставку не входят: всё уже есть в Windows 10.
//!
//! Поток-воркер не знает о реальном времени: он декодирует «вперёд» не больше
//! чем на [`AHEAD_SECS`] секунд от часов, которые ему передаёт приложение.
//! Часы — это позиция аудиодвижка (`AudioPlayer::position_secs`), поэтому
//! картинка и звук не расходятся. Перемотка очищает очередь и переставляет
//! SourceReader.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use wp_core::LockExt;

/// Сколько секунд видео разрешено декодировать вперёд от текущей позиции.
/// Больше — лишняя память, меньше — риск пропусков, если декодер не успевает.
const AHEAD_SECS: f64 = 0.5;
/// Бюджет памяти на очередь кадров.
///
/// Кадр 1080p в BGRA занимает ~8 МБ, а 4K — ~33 МБ. Фиксированное число
/// кадров означало бы либо слишком маленький буфер для HD, либо сотни
/// мегабайт для 4K, поэтому число кадров считается от размера кадра.
const FRAME_BUDGET_BYTES: usize = 96 * 1024 * 1024;
/// Верхний предел кадров в очереди: для маленьких роликов хватает и этого.
const MAX_FRAMES: usize = 24;
/// Длинная сторона кадра, которую отдаёт Media Foundation.
///
/// Декодирование 4K занимает миллисекунды (обычно аппаратное), а вот
/// конвертация в RGB32, копирование и установка альфы у кадра 2160×3840 —
/// около 20 мс. Для видео 60 fps это максимум ~46 кадров/с: картинка
/// отстаёт от звука и выглядит замедленной. Видеополе главного окна
/// (1212×564 design-пикселя) и полноэкранный режим на обычном мониторе
/// не нуждаются в 4K: кадр уменьшается до 1920 по длинной стороне, и
/// конвертация укладывается в бюджет 60 fps. Декодер при этом по-прежнему
/// работает с исходным потоком — страдает только лишняя детализация.
const MAX_VIDEO_SIDE: u32 = 1920;
/// Насколько часто воркер просыпается, когда очередь заполнена.
const IDLE_WAIT: Duration = Duration::from_millis(8);

/// Расширения файлов с изображениями, которые плеер показывает в видеополе.
///
/// Картинка — это неподвижный видеофайл из одной секунды... точнее из одного
/// кадра: воркер декодирует её крейтом `image` и кладёт в ту же очередь
/// кадров, что и Media Foundation. Плейлист, диалоги и обход папок берут
/// список расширений из `wp_audio::MEDIA_EXTENSIONS`, куда они включены.
pub const IMAGE_EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "png", "gif", "webp", "bmp", "tif", "tiff", "ico", "avif",
];

/// Похоже ли расширение файла на изображение из [`IMAGE_EXTENSIONS`].
///
/// GIF проигрывается только первым кадром: анимация пока не поддерживается.
pub fn is_image_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            IMAGE_EXTENSIONS
                .iter()
                .any(|known| known.eq_ignore_ascii_case(extension))
        })
}

/// Сколько секунд «играет» изображение.
///
/// У картинки нет собственных часов: слой беззвучного воспроизведения
/// (`open_silence`) подставляет тишину длиной с видео, поэтому изображению
/// нужна фиктивная длительность — по её истечении плеер переключает трек,
/// как в конце видео без звуковой дорожки.
pub const IMAGE_TRACK_SECS: f64 = 10.0;

/// Один декодированный кадр.
#[derive(Clone)]
pub struct VideoFrame {
    /// Ширина в пикселях.
    pub width: u32,
    /// Высота в пикселях.
    pub height: u32,
    /// Сквозной номер кадра: рендер по нему понимает, что текстуру пора
    /// обновлять, и не переливает один и тот же кадр каждый тик. Номер
    /// уникален в пределах плеера и растёт от файла к файлу: иначе два
    /// изображения подряд (у каждого кадр один и `seq` 1) слились бы в
    /// «уже показанный» кадр, и второе не появилось бы на экране.
    pub seq: u64,
    /// Время кадра от начала файла, секунды.
    pub pts_secs: f64,
    /// Пиксели BGRA сверху вниз, плотно, `width * height * 4` байт.
    pub pixels: Arc<Vec<u8>>,
}

/// Параметры видеопотока текущего файла.
#[derive(Clone, Copy, Debug)]
pub struct VideoInfo {
    pub width: u32,
    pub height: u32,
    /// Кадров в секунду (0, если контейнер не сообщил).
    pub fps: f64,
    /// Длительность файла в секундах (0, если контейнер не сообщил).
    pub duration_secs: f64,
}

/// Плеер видеопотока. Все методы можно вызывать с UI-потока, они не блокируют
/// рендер: работа с Media Foundation идёт в отдельном потоке.
pub struct VideoPlayer {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Default for VideoPlayer {
    fn default() -> Self {
        Self::new()
    }
}

impl VideoPlayer {
    pub fn new() -> Self {
        let shared = Arc::new(Shared::default());
        let worker = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name("wp-video".to_owned())
            .spawn(move || Worker::run(worker))
            .ok();
        Self { shared, thread }
    }

    /// Открывает файл. Возврат мгновенный: поток откроет его в фоне.
    pub fn open(&self, path: &Path) {
        self.shared.pending.store(true, Ordering::Relaxed);
        self.shared.begin_seek(0.0);
        // Ошибка прошлого файла не должна мигать на новом: воркер сбросит
        // её ещё раз при обработке команды, но UI успеет прочитать состояние
        // до этого.
        {
            let mut inner = self.shared.inner.lock_ok();
            inner.error = None;
            inner.codec_missing = false;
        }
        self.shared.push(Command::Open(path.to_path_buf()));
    }

    /// Открытие ещё не завершилось (файл в очереди или SourceReader
    /// инициализируется). Позволяет UI не показывать «пустое» видеополе,
    /// пока старый кадр уже убран, а новый ещё не готов.
    pub fn pending(&self) -> bool {
        self.shared.pending.load(Ordering::Relaxed)
    }

    /// Ставит/снимает паузу декодирования (не воспроизведения звука).
    pub fn set_playing(&self, playing: bool) {
        if self.shared.playing.swap(playing, Ordering::Relaxed) != playing {
            self.shared.wake.notify_all();
        }
    }

    /// Текущая позиция звука; воркер декодирует вперёд от неё.
    pub fn set_clock(&self, secs: f64) {
        self.shared
            .clock_bits
            .store(secs.max(0.0).to_bits(), Ordering::Relaxed);
    }

    /// Перемотка: очередь очищается, SourceReader переставляется на `secs`.
    pub fn seek(&self, secs: f64) {
        self.shared.begin_seek(secs);
        self.shared.push(Command::Seek(secs.max(0.0)));
    }

    /// Остановка: очередь сбрасывается, текущий кадр остаётся на экране.
    pub fn stop(&self) {
        self.shared.begin_seek(0.0);
        self.shared.push(Command::Stop);
    }

    /// Есть ли в текущем файле видеопоток. Становится `true` асинхронно,
    /// после того как фоновый поток откроет файл.
    pub fn has_video(&self) -> bool {
        self.shared.inner.lock_ok().info.is_some()
    }

    /// Параметры видеопотока (ширина/высота/fps).
    pub fn info(&self) -> Option<VideoInfo> {
        self.shared.inner.lock_ok().info
    }

    /// Текст последней ошибки открытия/декодирования.
    pub fn error(&self) -> Option<String> {
        self.shared.inner.lock_ok().error.clone()
    }

    /// Media Foundation не нашла декодер для видеопотока.
    ///
    /// Самый частый случай — HEVC/H.265 без системного расширения
    /// `HEVC Video Extensions`: контейнер открывается, звук играет, а кадров
    /// нет. Приложение показывает в видеополе подсказку вместо пустого экрана.
    pub fn codec_missing(&self) -> bool {
        self.shared.inner.lock_ok().codec_missing
    }

    /// Кадр для текущей позиции. Возвращает последний кадр, время которого
    /// ещё не превысило `clock_secs`; кадры до него уже не нужны и удаляются.
    pub fn frame_at(&self, clock_secs: f64) -> Option<Arc<VideoFrame>> {
        let mut inner = self.shared.inner.lock_ok();
        if inner.frames.is_empty() {
            return None;
        }
        let mut chosen: Option<usize> = None;
        for (index, frame) in inner.frames.iter().enumerate() {
            if frame.pts_secs <= clock_secs + 0.005 {
                chosen = Some(index);
            } else {
                break;
            }
        }
        // Перемотка вперёд: следующего кадра ещё нет — показываем первый
        // декодированный, иначе поле осталось бы с прошлой картинкой.
        let index = chosen.unwrap_or(0);
        let frame = Arc::clone(&inner.frames[index]);
        inner.frames.drain(0..index);
        inner.presented = frame.pts_secs;
        inner.last = Some(Arc::clone(&frame));
        Some(frame)
    }

    /// Последний показанный кадр — даже если очередь уже опустела.
    ///
    /// Нужен, когда новых кадров нет: конец файла, пауза, только что
    /// выполненная перемотка. Полноэкранное окно показывает его вместо
    /// чёрного экрана, пока не придёт следующий кадр.
    pub fn last_frame(&self) -> Option<Arc<VideoFrame>> {
        self.shared.inner.lock_ok().last.as_ref().map(Arc::clone)
    }

    /// Длительность текущего файла в секундах, если контейнер её сообщил.
    pub fn duration_secs(&self) -> Option<f64> {
        let seconds = self.shared.inner.lock_ok().info?.duration_secs;
        (seconds.is_finite() && seconds > 0.0).then_some(seconds)
    }

    /// Время последнего отданного кадра.
    pub fn position_secs(&self) -> f64 {
        self.shared.inner.lock_ok().presented
    }

    /// Сколько секунд осталось до следующего ещё не показанного кадра.
    ///
    /// Приложение по этому значению решает, когда проснуться, чтобы отдать
    /// кадр ровно к его времени. Фиксированный шаг 16 мс не совпадает с
    /// периодом 59,94 fps (16,68 мс), и раз в несколько кадров картинка
    /// дёргается. Кадры, которые уже можно показать (их время не больше
    /// текущих часов), пропускаются: обычно это только что отданный кадр,
    /// который `frame_at` оставляет в очереди. `None` — новых кадров пока
    /// нет, декодер ещё не успел: тогда вызывающий использует обычный
    /// интервал опроса.
    pub fn next_frame_delay(&self) -> Option<f64> {
        let inner = self.shared.inner.lock_ok();
        let clock = self.shared.clock_secs();
        let next = inner
            .frames
            .iter()
            .find(|frame| frame.pts_secs > clock + 0.005)?;
        Some((next.pts_secs - clock).max(0.0))
    }

    /// Декодер дошёл до конца файла.
    pub fn ended(&self) -> bool {
        self.shared.inner.lock_ok().ended
    }
}

impl Drop for VideoPlayer {
    fn drop(&mut self) {
        self.shared.push(Command::Quit);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[derive(Clone, Debug)]
enum Command {
    Open(PathBuf),
    Seek(f64),
    Stop,
    Quit,
}

struct Inner {
    commands: VecDeque<Command>,
    frames: VecDeque<Arc<VideoFrame>>,
    /// Последний выданный кадр: очередь может опустеть (конец файла, пауза,
    /// только что сделанная перемотка), а показать хоть что-то нужно.
    last: Option<Arc<VideoFrame>>,
    info: Option<VideoInfo>,
    error: Option<String>,
    /// Ошибка открытия означает отсутствие декодера (`MF_E_TOPO_CODEC_NOT_FOUND`).
    codec_missing: bool,
    presented: f64,
    ended: bool,
}

struct Shared {
    inner: Mutex<Inner>,
    wake: Condvar,
    playing: AtomicBool,
    clock_bits: AtomicU64,
    /// Счётчик перемоток/переоткрытий: кадр, декодированный до команды,
    /// не должен попасть в очередь после неё.
    epoch: AtomicU64,
    /// `VideoPlayer::open` вызван, но воркер ещё не закончил открытие.
    pending: AtomicBool,
}

impl Default for Shared {
    fn default() -> Self {
        Self {
            inner: Mutex::new(Inner {
                commands: VecDeque::new(),
                frames: VecDeque::new(),
                last: None,
                info: None,
                error: None,
                codec_missing: false,
                presented: 0.0,
                ended: false,
            }),
            wake: Condvar::new(),
            playing: AtomicBool::new(false),
            clock_bits: AtomicU64::new(0.0f64.to_bits()),
            epoch: AtomicU64::new(0),
            pending: AtomicBool::new(false),
        }
    }
}

impl Shared {
    fn push(&self, command: Command) {
        self.inner.lock_ok().commands.push_back(command);
        self.wake.notify_all();
    }

    fn clock_secs(&self) -> f64 {
        f64::from_bits(self.clock_bits.load(Ordering::Relaxed))
    }

    /// Очищает очередь и помечает все кадры «в полёте» устаревшими.
    fn begin_seek(&self, position: f64) {
        self.epoch.fetch_add(1, Ordering::Relaxed);
        let mut inner = self.inner.lock_ok();
        inner.frames.clear();
        inner.presented = position;
        inner.ended = false;
    }

    fn playing(&self) -> bool {
        self.playing.load(Ordering::Relaxed)
    }
}

struct Worker {
    shared: Arc<Shared>,
    /// Инициализирован ли Media Foundation в этом потоке.
    mf_ready: bool,
    /// Сквозной счётчик кадров. Рендер пропускает кадр, если его `seq`
    /// совпал с последним показанным, а счётчик `Reader` начинается с нуля
    /// для каждого файла: у двух картинок подряд `seq` всегда бы 1, и вторая
    /// картинка никогда бы не появилась на экране. Поэтому номер выдаёт
    /// воркер — по одному уникальному `seq` на каждый кадр за всю сессию.
    frame_seq: u64,
}

impl Worker {
    fn run(shared: Arc<Shared>) {
        let _com = ComGuard::init();
        let mut worker = Self {
            shared,
            mf_ready: false,
            frame_seq: 0,
        };
        worker.main();
    }

    /// Следующий уникальный номер кадра (никогда не повторяется, стартует с 1).
    fn next_seq(&mut self) -> u64 {
        self.frame_seq += 1;
        self.frame_seq
    }

    fn main(&mut self) {
        let mut reader: Option<Reader> = None;
        loop {
            let commands: Vec<Command> = {
                let mut inner = self.shared.inner.lock_ok();
                inner.commands.drain(..).collect()
            };
            let mut quit = false;
            for command in commands {
                match command {
                    Command::Quit => quit = true,
                    Command::Open(path) => {
                        reader = None;
                        self.open(&path, &mut reader);
                    }
                    Command::Seek(secs) => {
                        if let Some(reader) = reader.as_mut() {
                            reader.seek(secs);
                        }
                        let mut inner = self.shared.inner.lock_ok();
                        inner.frames.clear();
                        inner.presented = secs;
                        inner.ended = false;
                    }
                    Command::Stop => {
                        if let Some(reader) = reader.as_mut() {
                            reader.seek(0.0);
                        }
                        let mut inner = self.shared.inner.lock_ok();
                        inner.frames.clear();
                        inner.presented = 0.0;
                        inner.ended = false;
                    }
                }
            }
            if quit {
                break;
            }

            let Some(reader) = reader.as_mut() else {
                self.wait(20);
                continue;
            };

            if !self.mf_ready || reader.finished {
                self.wait(20);
                continue;
            }

            let clock = self.shared.clock_secs();
            let playing = self.shared.playing();
            let (len, ahead) = {
                let inner = self.shared.inner.lock_ok();
                let ahead = inner
                    .frames
                    .back()
                    .map(|frame| frame.pts_secs - clock)
                    .unwrap_or(f64::NEG_INFINITY);
                (inner.frames.len(), ahead)
            };
            // Сколько кадров влезает в бюджет памяти. Для 1080p это ~11
            // кадров (около 0,18 с при 60 fps) — достаточно, чтобы пережить
            // короткие подвисания чтения с флешки; для 4K, если масштабирование
            // не поддержано, остаются хотя бы два кадра.
            let frame_bytes = reader.width as usize * reader.height as usize * 4;
            let max_frames = (FRAME_BUDGET_BYTES / frame_bytes.max(1)).clamp(2, MAX_FRAMES);
            // На паузе держим ровно один кадр (чтобы поле не осталось пустым),
            // при воспроизведении — не больше max_frames и AHEAD_SECS вперёд.
            let want_more = if playing {
                len < max_frames && ahead < AHEAD_SECS
            } else {
                len == 0
            };
            if !want_more {
                self.wait(IDLE_WAIT.as_millis() as u64);
                continue;
            }

            let epoch = self.shared.epoch.load(Ordering::Relaxed);
            match reader.next_frame() {
                Ok(Decoded::Frame(mut frame)) => {
                    // Перемотка могла прийти, пока кадр декодировался: такой
                    // кадр уже не относится к текущей позиции.
                    if self.shared.epoch.load(Ordering::Relaxed) != epoch {
                        continue;
                    }
                    // Локальный счётчик `Reader` обнуляется на каждом файле:
                    // первый кадр нового видео тоже имеет `seq` 1, и рендер
                    // пропустил бы его как «уже показанный». Переназначаем
                    // сквозной номер воркера.
                    frame.seq = self.next_seq();
                    let mut inner = self.shared.inner.lock_ok();
                    inner.frames.push_back(Arc::new(frame));
                }
                Ok(Decoded::End) => {
                    let mut inner = self.shared.inner.lock_ok();
                    inner.ended = true;
                    reader.finished = true;
                }
                Ok(Decoded::Gap) => self.wait(5),
                Err(error) => {
                    log::warn!("video: decode error: {error}");
                    let mut inner = self.shared.inner.lock_ok();
                    inner.error = Some(format!("{error}"));
                    inner.info = None;
                    reader.finished = true;
                    self.shared.wake.notify_all();
                }
            }
        }

        if self.mf_ready {
            unsafe {
                let _ = windows::Win32::Media::MediaFoundation::MFShutdown();
            }
        }
    }

    fn wait(&self, millis: u64) {
        let guard = self.shared.inner.lock_ok();
        let _ = self
            .shared
            .wake
            .wait_timeout(guard, Duration::from_millis(millis));
    }

    fn open(&mut self, path: &Path, slot: &mut Option<Reader>) {
        log::info!("video: opening {}", path.display());
        {
            let mut inner = self.shared.inner.lock_ok();
            inner.info = None;
            inner.error = None;
            inner.codec_missing = false;
            inner.frames.clear();
            inner.last = None;
            inner.presented = 0.0;
            inner.ended = false;
        }

        // Изображения декодирует крейт `image`, Media Foundation для них
        // ничего не умеет: один кадр с нулевым PTS и фиктивная длительность
        // [`IMAGE_TRACK_SECS`], чтобы тишина-часы и переключение трека
        // работали как у видео без звука.
        if is_image_path(path) {
            match decode_image(path) {
                Ok(frame) => {
                    let mut frame = frame;
                    frame.seq = self.next_seq();
                    let frame = Arc::new(frame);
                    log::info!(
                        "video: image {}x{} ({}), showing for {IMAGE_TRACK_SECS:.0}s",
                        frame.width,
                        frame.height,
                        path.display()
                    );
                    let mut inner = self.shared.inner.lock_ok();
                    inner.info = Some(VideoInfo {
                        width: frame.width,
                        height: frame.height,
                        fps: 0.0,
                        duration_secs: IMAGE_TRACK_SECS,
                    });
                    inner.frames.push_back(Arc::clone(&frame));
                    inner.last = Some(frame);
                }
                Err(error) => {
                    log::warn!("video: cannot decode image {}: {error}", path.display());
                    self.shared.inner.lock_ok().error = Some(format!("{error}"));
                }
            }
            self.shared.pending.store(false, Ordering::Relaxed);
            self.shared.wake.notify_all();
            return;
        }

        if !self.mf_ready {
            match mf_startup() {
                Ok(()) => self.mf_ready = true,
                Err(error) => {
                    let message = format!("MFStartup: {error}");
                    log::error!("video: {message}");
                    self.shared.inner.lock_ok().error = Some(message);
                    self.shared.pending.store(false, Ordering::Relaxed);
                    return;
                }
            }
        }

        match Reader::open(path) {
            Ok(Some(reader)) => {
                let info = VideoInfo {
                    width: reader.width,
                    height: reader.height,
                    fps: reader.fps,
                    duration_secs: reader.duration_secs,
                };
                log::info!(
                    "video: {}x{} {:.3} fps, {:.2}s, stride {}",
                    reader.width,
                    reader.height,
                    reader.fps,
                    reader.duration_secs,
                    reader.stride
                );
                let mut inner = self.shared.inner.lock_ok();
                inner.info = Some(info);
                *slot = Some(reader);
            }
            Ok(None) => {
                log::info!("video: no video stream in {}", path.display());
            }
            Err(error) => {
                log::warn!("video: cannot open {}: {error}", path.display());
                let codec_missing = is_codec_missing(&error);
                let mut inner = self.shared.inner.lock_ok();
                inner.error = Some(format!("{error}"));
                inner.codec_missing = codec_missing;
            }
        }
        self.shared.pending.store(false, Ordering::Relaxed);
        self.shared.wake.notify_all();
    }
}

/// `CoInitializeEx`/`CoUninitialize` для потока-воркера.
struct ComGuard {
    /// Удалось ли инициализировать COM именно на этом потоке.
    ///
    /// `CoUninitialize` должен вызываться только в паре с успешным
    /// `CoInitializeEx`: при `RPC_E_CHANGED_MODE` поток уже принадлежит
    /// другому апартаменту, и разбалансировка счётчика ломает COM.
    initialized: bool,
}

impl ComGuard {
    fn init() -> Self {
        // S_FALSE (уже MTA) — тоже успех.
        let initialized = unsafe {
            windows::Win32::System::Com::CoInitializeEx(
                None,
                windows::Win32::System::Com::COINIT_MULTITHREADED,
            )
            .is_ok()
        };
        Self { initialized }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.initialized {
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        }
    }
}

/// Декодирует изображение в один кадр [`VideoFrame`].
///
/// Формат определяется по содержимому (`with_guessed_format`), а не по
/// расширению: плеер должен открывать файл и с незнакомым суффиксом. Как и
/// видеопоток, картинка уменьшается до [`MAX_VIDEO_SIDE`] по длинной стороне,
/// приводится к BGRA и становится непрозрачной — пайплайн спрайтов рисует
/// кадр с alpha blending.
fn decode_image(path: &Path) -> image::ImageResult<VideoFrame> {
    let decoded = image::ImageReader::open(path)?
        .with_guessed_format()?
        .decode()?;
    let longest = decoded.width().max(decoded.height());
    let decoded = if longest > MAX_VIDEO_SIDE {
        decoded.resize(
            MAX_VIDEO_SIDE,
            MAX_VIDEO_SIDE,
            image::imageops::FilterType::Lanczos3,
        )
    } else {
        decoded
    };
    let mut pixels = decoded.to_rgba8().into_raw();
    // RGBA -> BGRA и альфа в 255: Media Foundation отдаёт RGB32 без альфы,
    // и рендер ожидает тот же порядок байт.
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
        pixel[3] = 255;
    }
    Ok(VideoFrame {
        width: decoded.width(),
        height: decoded.height(),
        seq: 1,
        pts_secs: 0.0,
        pixels: Arc::new(pixels),
    })
}

fn mf_startup() -> windows::core::Result<()> {
    use windows::Win32::Media::MediaFoundation::{MF_VERSION, MFSTARTUP_LITE, MFStartup};
    unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) }
}

/// Media Foundation не нашла подходящий декодер для видеопотока.
///
/// `MF_E_TOPO_CODEC_NOT_FOUND` — единственная ошибка, по которой приложение
/// показывает подсказку об установке системного кодека, а не просто пишет
/// строку в журнал.
fn is_codec_missing(error: &windows::core::Error) -> bool {
    error.code() == MF_E_TOPO_CODEC_NOT_FOUND
}

enum Decoded {
    Frame(VideoFrame),
    End,
    Gap,
}

/// Аппаратное декодирование через D3D11.
///
/// Media Foundation отдаёт кадры в GPU-памяти, если при создании SourceReader
/// передать ей `IMFDXGIDeviceManager`. Тогда декодер и цветовая конвертация
/// работают на видеокарте: для 4K HEVC это разница между 30–40 мс
/// программного декодирования и долями миллисекунды на кадр. Кадр приходит
/// текстурой DXGI; чтобы отдать его в программный рендер, копируем её в
/// staging-текстуру и читаем построчно (на 1080p — около 5 мс).
///
/// Если устройство или менеджер создать не удалось, плеер молча работает
/// программным путём, как раньше. То же самое происходит, если декодер вообще
/// не отдаёт DXGI-кадры: проверка делается на первом сэмпле.
struct GpuContext {
    #[allow(dead_code)]
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    /// Должен жить столько же, сколько SourceReader: декодер держится за него.
    #[allow(dead_code)]
    manager: IMFDXGIDeviceManager,
    staging: Option<StagingTexture>,
}

/// Staging-текстура под текущий размер кадра, из которой читает CPU.
struct StagingTexture {
    texture: ID3D11Texture2D,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
}

impl GpuContext {
    /// Создаёт D3D11-устройство с поддержкой видео и менеджер для MF.
    /// `None` — аппаратный путь недоступен, используем программный.
    fn create() -> Option<Self> {
        unsafe {
            let mut device: Option<ID3D11Device> = None;
            let mut context: Option<ID3D11DeviceContext> = None;
            if let Err(error) = D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            ) {
                log::debug!("video: D3D11 device unavailable ({error}); software decoding");
                return None;
            }
            let (Some(device), Some(context)) = (device, context) else {
                return None;
            };
            // Декодер работает в своих потоках: без этой защиты D3D11 может
            // уронить процесс при одновременном доступе к контексту.
            if let Ok(multithread) = device.cast::<ID3D11Multithread>() {
                let _ = multithread.SetMultithreadProtected(true);
            }
            let mut token = 0u32;
            let mut manager: Option<IMFDXGIDeviceManager> = None;
            if let Err(error) = MFCreateDXGIDeviceManager(&mut token, &mut manager) {
                log::debug!("video: MFCreateDXGIDeviceManager failed ({error})");
                return None;
            }
            let manager = manager?;
            if let Err(error) = manager.ResetDevice(&device, token) {
                log::debug!("video: DXGI device manager ResetDevice failed ({error})");
                return None;
            }
            Some(Self {
                device,
                context,
                manager,
                staging: None,
            })
        }
    }

    /// Копирует DXGI-текстуру кадра в системную память.
    fn copy_frame(
        &mut self,
        resource: &ID3D11Texture2D,
        subresource: u32,
        width: usize,
        height: usize,
        pixels: &mut [u8],
    ) -> windows::core::Result<()> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { resource.GetDesc(&mut desc) };
        // Кадр должен быть ровно того размера, который мы просили у MF.
        // Если драйвер отдал меньше — копируем пересечение, остальное
        // останется чёрным; больше — лишние строки просто не нужны.
        let copy_width = width.min(desc.Width as usize);
        let copy_height = height.min(desc.Height as usize);
        if copy_width == 0 || copy_height == 0 {
            return Ok(());
        }

        let needs_new = self.staging.as_ref().is_none_or(|staging| {
            staging.width != desc.Width
                || staging.height != desc.Height
                || staging.format != desc.Format
        });
        if needs_new {
            let texture_desc = D3D11_TEXTURE2D_DESC {
                Width: desc.Width,
                Height: desc.Height,
                MipLevels: 1,
                ArraySize: 1,
                Format: desc.Format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut texture: Option<ID3D11Texture2D> = None;
            unsafe {
                self.device
                    .CreateTexture2D(&texture_desc, None, Some(&mut texture))?
            };
            let texture = texture.ok_or_else(|| {
                windows::core::Error::from_hresult(windows::Win32::Foundation::E_POINTER)
            })?;
            self.staging = Some(StagingTexture {
                texture,
                width: desc.Width,
                height: desc.Height,
                format: desc.Format,
            });
        }
        let staging = self.staging.as_ref().expect("staging texture");
        unsafe {
            self.context.CopySubresourceRegion(
                &staging.texture,
                0,
                0,
                0,
                0,
                resource,
                subresource,
                None,
            );
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&staging.texture, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            if !mapped.pData.is_null() {
                let row = width * 4;
                let pitch = mapped.RowPitch as usize;
                // RGB32 всегда 4 байта на пиксель. Если драйвер отдал другой
                // формат (например, NV12), построчное копирование испортило бы
                // картинку — лучше оставить кадр чёрным и не падать.
                if pitch >= row {
                    let source_row = copy_width * 4;
                    for y in 0..copy_height {
                        let source = (mapped.pData as *const u8).add(y * pitch);
                        let target = pixels.as_mut_ptr().add(y * row);
                        std::ptr::copy_nonoverlapping(source, target, source_row);
                    }
                } else {
                    log::debug!("video: unexpected DXGI frame pitch {pitch} for width {width}");
                }
            }
            self.context.Unmap(&staging.texture, 0);
        }
        Ok(())
    }

    /// Достаёт текстуру из DXGI-буфера MF и копирует её в `pixels`.
    fn read_into(
        &mut self,
        buffer: &IMFDXGIBuffer,
        width: usize,
        height: usize,
        pixels: &mut [u8],
    ) -> windows::core::Result<()> {
        let mut resource = std::ptr::null_mut();
        unsafe { buffer.GetResource(&ID3D11Texture2D::IID, &mut resource)? };
        let texture = unsafe { ID3D11Texture2D::from_raw(resource) };
        let subresource = unsafe { buffer.GetSubresourceIndex() }.unwrap_or(0);
        self.copy_frame(&texture, subresource, width, height, pixels)
    }
}

/// Открытый видеопоток: SourceReader + параметры текущего выходного формата.
struct Reader {
    reader: IMFSourceReader,
    stream: u32,
    width: u32,
    height: u32,
    /// Шаг строки из `MF_MT_DEFAULT_STRIDE`; отрицательный — кадр снизу вверх.
    stride: i32,
    fps: f64,
    /// Длительность контейнера в секундах (0, если MF её не сообщил).
    duration_secs: f64,
    seq: u64,
    finished: bool,
    /// Аппаратный путь; `None` — программное декодирование.
    gpu: Option<GpuContext>,
    /// Диагностическая строка про GPU-кадры печатается один раз.
    gpu_frame_logged: bool,
}

use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
    D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread,
    ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
use windows::Win32::Media::MediaFoundation::{
    IMFAttributes, IMFDXGIBuffer, IMFDXGIDeviceManager, IMFSourceReader, MF_E_TOPO_CODEC_NOT_FOUND,
    MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE,
    MF_PD_DURATION, MF_SOURCE_READER_ALL_STREAMS, MF_SOURCE_READER_D3D_MANAGER,
    MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, MF_SOURCE_READER_FIRST_VIDEO_STREAM,
    MF_SOURCE_READER_MEDIASOURCE, MF_SOURCE_READERF_ENDOFSTREAM, MFCreateAttributes,
    MFCreateDXGIDeviceManager, MFCreateMediaType, MFCreateSourceReaderFromURL, MFMediaType_Video,
    MFVideoFormat_RGB32,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Variant::{VT_I8, VT_UI8};
use windows::core::{GUID, Interface, PCWSTR};

impl Reader {
    fn open(path: &Path) -> windows::core::Result<Option<Self>> {
        use std::os::windows::ffi::OsStrExt;
        // Media Foundation ждёт URL/абсолютный путь: относительный аргумент
        // командной строки иначе может не открыться. `canonicalize` не
        // используем — префикс `\\?\` MF не понимает.
        let path = if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()
                .map(|cwd| cwd.join(path))
                .unwrap_or_else(|_| path.to_path_buf())
        };
        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        // Для аудиофайлов (а их в плейлисте большинство) незачем поднимать
        // D3D11-устройство: проверяем наличие видеопотока обычным SourceReader.
        if !Self::has_video_stream(&wide)? {
            return Ok(None);
        }

        // Сначала пробуем аппаратный путь: он снимает основную нагрузку с CPU
        // на 4K HEVC/H.264. Если D3D11-устройство недоступно или декодер
        // отказался открыться в этом режиме — повторяем открытие программно.
        let gpu = GpuContext::create();
        let hardware = gpu.is_some();
        match Self::open_with(&wide, gpu) {
            Ok(reader) => Ok(reader),
            Err(error) if hardware => {
                log::warn!(
                    "video: hardware decoding unavailable ({error}); using software decoder"
                );
                Self::open_with(&wide, None)
            }
            Err(error) => Err(error),
        }
    }

    /// Есть ли в файле видеопоток.
    ///
    /// Открывает контейнер без D3D11 и сразу закрывает: полноценный Reader
    /// создаётся отдельно. Так музыка не трогает видеокарту.
    fn has_video_stream(wide: &[u16]) -> windows::core::Result<bool> {
        let mut attributes = None;
        unsafe { MFCreateAttributes(&mut attributes, 1)? };
        let attributes = attributes.ok_or_else(|| {
            windows::core::Error::from_hresult(windows::Win32::Foundation::E_POINTER)
        })?;
        unsafe {
            attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
        }
        let reader: IMFSourceReader =
            unsafe { MFCreateSourceReaderFromURL(PCWSTR(wide.as_ptr()), &attributes)? };
        let stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
        let all = MF_SOURCE_READER_ALL_STREAMS.0 as u32;
        unsafe {
            let _ = reader.SetStreamSelection(all, false);
            Ok(reader.SetStreamSelection(stream, true).is_ok()
                && reader.GetNativeMediaType(stream, 0).is_ok())
        }
    }

    /// Открывает поток с готовым (или отключённым) GPU-контекстом.
    ///
    /// Атрибут advanced processing должен быть установлен ДО создания
    /// SourceReader: иначе Video Processor MFT не вставляется и запрос
    /// RGB32 у H.264-декодера (он отдаёт только NV12) падает с
    /// MF_E_INVALIDMEDIATYPE. Менеджер DXGI, наоборот, включает аппаратный
    /// декодер: кадры остаются в GPU-памяти, а цветовую конвертацию делает
    /// видеокарта.
    fn open_with(wide: &[u16], gpu: Option<GpuContext>) -> windows::core::Result<Option<Self>> {
        let mut attribute_store = None;
        unsafe { MFCreateAttributes(&mut attribute_store, 3)? };
        let attribute_store = attribute_store.ok_or_else(|| {
            windows::core::Error::from_hresult(windows::Win32::Foundation::E_POINTER)
        })?;
        unsafe {
            attribute_store.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
            if let Some(gpu) = gpu.as_ref() {
                attribute_store.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, &gpu.manager)?;
            }
        }
        let reader: IMFSourceReader =
            unsafe { MFCreateSourceReaderFromURL(PCWSTR(wide.as_ptr()), &attribute_store)? };
        let stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
        let all = MF_SOURCE_READER_ALL_STREAMS.0 as u32;

        unsafe {
            let _ = reader.SetStreamSelection(all, false);
            // Нет видеопотока (обычный аудиофайл) — Select падает или не
            // находится native-тип; это не ошибка, просто видео не будет.
            if reader.SetStreamSelection(stream, true).is_err()
                || reader.GetNativeMediaType(stream, 0).is_err()
            {
                return Ok(None);
            }

            let output = MFCreateMediaType()?;
            output.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            output.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
            // Просим Media Foundation уменьшить кадр: см. [`MAX_VIDEO_SIDE`].
            // Декодер по-прежнему разбирает исходный поток, но RGB32-кадр
            // получается меньше, и его конвертация не съедает бюджет кадра.
            let mut scaled = false;
            if let Ok(native) = reader.GetNativeMediaType(stream, 0)
                && let Ok(packed) = native.GetUINT64(&MF_MT_FRAME_SIZE)
            {
                let native_width = (packed >> 32) as u32;
                let native_height = (packed & 0xFFFF_FFFF) as u32;
                if native_width > 0 && native_height > 0 {
                    let scale =
                        (MAX_VIDEO_SIDE as f64 / native_width.max(native_height) as f64).min(1.0);
                    // Чётные размеры: к RGB32 это не обязательно, но Video
                    // Processor MFT исторически капризен к нечётным высотам.
                    let width = (((native_width as f64) * scale).round() as u32).max(2) & !1;
                    let height = (((native_height as f64) * scale).round() as u32).max(2) & !1;
                    if width != native_width || height != native_height {
                        output
                            .SetUINT64(&MF_MT_FRAME_SIZE, ((width as u64) << 32) | height as u64)?;
                        scaled = true;
                        log::info!(
                            "video: output scaled {native_width}x{native_height} -> {width}x{height}"
                        );
                    }
                }
            }
            if let Err(error) = reader.SetCurrentMediaType(stream, None, &output) {
                if !scaled {
                    return Err(error);
                }
                // Не все декодеры/Video Processor MFT умеют менять размер
                // выходного кадра. Тогда открываем поток как раньше, в
                // исходном разрешении: лучше замедленное видео, чем его
                // отсутствие.
                log::debug!("video: scaled output rejected ({error}); retrying with native size");
                let fallback = MFCreateMediaType()?;
                fallback.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                fallback.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
                reader.SetCurrentMediaType(stream, None, &fallback)?;
            }

            let current = reader.GetCurrentMediaType(stream)?;
            let attributes: IMFAttributes = current.cast()?;
            let packed = attributes.GetUINT64(&MF_MT_FRAME_SIZE)?;
            let width = (packed >> 32) as u32;
            let height = (packed & 0xFFFF_FFFF) as u32;
            if width == 0 || height == 0 {
                return Ok(None);
            }
            let stride = attributes
                .GetUINT32(&MF_MT_DEFAULT_STRIDE)
                .map(|value| value as i32)
                .unwrap_or(0);
            let fps = attributes
                .GetUINT64(&MF_MT_FRAME_RATE)
                .map(|packed| {
                    let numerator = (packed >> 32) as f64;
                    let denominator = (packed & 0xFFFF_FFFF) as f64;
                    if denominator > 0.0 {
                        numerator / denominator
                    } else {
                        0.0
                    }
                })
                .unwrap_or(0.0);

            // Длительность нужна, чтобы сыграть видео без звуковой дорожки:
            // тишина-часы должна кончиться ровно вместе с картинкой.
            // Презентационный атрибут источника отдаётся в 100-нс тиках.
            let duration_secs = reader
                .GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
                .ok()
                .and_then(|value| {
                    let inner = &value.Anonymous.Anonymous;
                    if inner.vt != VT_UI8 {
                        return None;
                    }
                    let seconds = inner.Anonymous.uhVal as f64 / 10_000_000.0;
                    (seconds.is_finite() && seconds > 0.0).then_some(seconds)
                })
                .unwrap_or(0.0);

            Ok(Some(Self {
                reader,
                stream,
                width,
                height,
                stride,
                fps,
                duration_secs,
                seq: 0,
                finished: false,
                gpu,
                gpu_frame_logged: false,
            }))
        }
    }

    fn seek(&mut self, secs: f64) {
        let mut value = PROPVARIANT::default();
        unsafe {
            // PROPVARIANT с типом VT_I8: время в единицах по 100 нс.
            let inner = &mut value.Anonymous.Anonymous;
            inner.vt = VT_I8;
            inner.Anonymous.hVal = (secs * 10_000_000.0).round() as i64;
            if let Err(error) = self.reader.SetCurrentPosition(&GUID::zeroed(), &value) {
                log::warn!("video: seek to {secs:.3}s failed: {error}");
            }
        }
        self.finished = false;
    }

    fn next_frame(&mut self) -> windows::core::Result<Decoded> {
        let mut flags = 0u32;
        let mut timestamp = 0i64;
        let mut sample = None;
        unsafe {
            self.reader.ReadSample(
                self.stream,
                0,
                None,
                Some(&mut flags),
                Some(&mut timestamp),
                Some(&mut sample),
            )?;
        }
        if flags & (MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
            return Ok(Decoded::End);
        }
        let Some(sample) = sample else {
            return Ok(Decoded::Gap);
        };

        let pts_secs = if timestamp >= 0 {
            timestamp as f64 / 10_000_000.0
        } else {
            unsafe {
                sample
                    .GetSampleTime()
                    .map(|time| time as f64 / 10_000_000.0)
                    .unwrap_or(0.0)
            }
        };

        let width = self.width as usize;
        let height = self.height as usize;
        let row = width * 4;
        let mut pixels = vec![0u8; row * height];

        // Аппаратный декодер отдаёт кадр текстурой DXGI: в системную память
        // его можно получить только через staging-текстуру. Если буфер
        // оказался обычным, работаем по старому пути.
        let mut gpu_frame = false;
        if let Some(gpu) = self.gpu.as_mut() {
            let buffer = unsafe { sample.GetBufferByIndex(0)? };
            if let Ok(dxgi) = buffer.cast::<IMFDXGIBuffer>() {
                if !self.gpu_frame_logged {
                    self.gpu_frame_logged = true;
                    log::info!("video: frames arrive as DXGI textures (hardware decoding)");
                }
                match gpu.read_into(&dxgi, width, height, &mut pixels) {
                    Ok(()) => gpu_frame = true,
                    Err(error) => {
                        log::warn!(
                            "video: GPU frame copy failed ({error}); retrying in system memory"
                        );
                    }
                }
            }
        }

        if !gpu_frame {
            let buffer = unsafe { sample.ConvertToContiguousBuffer()? };
            let mut ptr: *mut u8 = std::ptr::null_mut();
            let mut length = 0u32;
            unsafe { buffer.Lock(&mut ptr, None, Some(&mut length))? };
            if length == 0 {
                length = unsafe { buffer.GetCurrentLength().unwrap_or(0) };
            }
            if !ptr.is_null() && length as usize > 0 {
                let data = unsafe { std::slice::from_raw_parts(ptr, length as usize) };
                let abs_stride = self.stride.unsigned_abs() as usize;
                let strided = abs_stride >= row
                    && length as usize >= abs_stride * height.saturating_sub(1).max(1);
                if strided {
                    for y in 0..height {
                        // Отрицательный stride — кадр хранится снизу вверх.
                        let source_row = if self.stride < 0 { height - 1 - y } else { y };
                        let offset = source_row * abs_stride;
                        let end = (offset + row).min(data.len());
                        if offset < end {
                            let count = end - offset;
                            pixels[y * row..y * row + count]
                                .copy_from_slice(&data[offset..offset + count]);
                        }
                    }
                } else if data.len() >= row * height {
                    pixels.copy_from_slice(&data[..row * height]);
                }
            }
            let _ = unsafe { buffer.Unlock() };
        }

        // RGB32 от Media Foundation обычно приходит с нулевым четвёртым
        // байтом (X, а не альфа). Принудительно делаем кадр непрозрачным,
        // иначе sprite-пайплайн с alpha blending нарисует пустоту.
        for index in (3..pixels.len()).step_by(4) {
            pixels[index] = 255;
        }

        self.seq += 1;
        Ok(Decoded::Frame(VideoFrame {
            width: self.width,
            height: self.height,
            seq: self.seq,
            pts_secs,
            pixels: Arc::new(pixels),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use windows::Win32::Media::MediaFoundation::MF_E_UNSUPPORTED_BYTESTREAM_TYPE;

    #[test]
    fn image_extensions_are_lowercase_unique_and_recognized() {
        let mut seen = std::collections::HashSet::new();
        for extension in IMAGE_EXTENSIONS {
            assert_eq!(*extension, extension.to_ascii_lowercase());
            assert!(seen.insert(*extension), "duplicate extension: {extension}");
        }
        assert!(is_image_path(Path::new("cover.PNG")));
        assert!(is_image_path(Path::new("photo.Jpg")));
        assert!(is_image_path(Path::new("sprite.webp")));
        assert!(!is_image_path(Path::new("movie.mp4")));
        assert!(!is_image_path(Path::new("notes.txt")));
        assert!(!is_image_path(Path::new("without-extension")));
        // TIFF живёт на `tif`/`tiff`, а не на `ts` (там MPEG-TS).
        assert!(is_image_path(Path::new("scan.tiff")));
        assert!(!is_image_path(Path::new("clip.ts")));
    }

    /// Пишет в `dir` красный PNG 20×10 и отдаёт путь.
    fn write_red_png(dir: &Path) -> PathBuf {
        write_png(dir, "red.png", image::Rgba([255, 0, 0, 255]))
    }

    /// Пишет в `dir` PNG 20×10 заданного цвета и отдаёт путь.
    fn write_png(dir: &Path, name: &str, rgba: image::Rgba<u8>) -> PathBuf {
        let path = dir.join(name);
        let image = image::RgbaImage::from_pixel(20, 10, rgba);
        image::DynamicImage::ImageRgba8(image)
            .save(&path)
            .expect("save test png");
        path
    }

    #[test]
    fn decode_image_converts_rgba_to_bgra_and_keeps_alpha() {
        let dir = std::env::temp_dir().join(format!("wp-video-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let path = write_red_png(&dir);

        let frame = decode_image(&path).expect("decode png");
        assert_eq!((frame.width, frame.height), (20, 10));
        assert_eq!(frame.pts_secs, 0.0);
        // Красный R=255 в BGRA: первый байт — синий (0), третий — красный (255),
        // альфа — 255 (sprite-пайплайн рисует кадр с alpha blending).
        for pixel in frame.pixels.as_chunks::<4>().0 {
            assert_eq!([pixel[0], pixel[1], pixel[2], pixel[3]], [0, 0, 255, 255]);
        }
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn player_shows_image_as_single_frame() {
        let dir = std::env::temp_dir().join(format!("wp-video-image-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let path = write_red_png(&dir);

        let player = VideoPlayer::new();
        player.open(&path);
        // Открытие асинхронное: ждём кадр не дольше пары секунд.
        let deadline = Instant::now() + Duration::from_secs(5);
        while !player.has_video() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(player.has_video(), "image must report a video stream");
        assert_eq!(player.duration_secs(), Some(IMAGE_TRACK_SECS));
        let frame = player.frame_at(0.0).expect("first frame");
        assert_eq!((frame.width, frame.height), (20, 10));
        // Кадр тот же и через пять секунд «проигрывания».
        let same = player.frame_at(5.0).expect("still frame");
        assert_eq!(frame.seq, same.seq);
        assert!(player.last_frame().is_some());

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn missing_codec_is_recognized() {
        let error = windows::core::Error::from_hresult(MF_E_TOPO_CODEC_NOT_FOUND);
        assert!(is_codec_missing(&error));
    }

    /// Две картинки подряд (кнопка Next в плейлисте из изображений): у каждой
    /// ровно один кадр, и рендер пропускает кадр с уже показанным `seq`.
    /// Номер обязан быть уникальным на весь плеер, иначе вторая картинка
    /// никогда бы не появилась на экране.
    #[test]
    fn consecutive_images_get_unique_frame_seq() {
        let dir = std::env::temp_dir().join(format!("wp-video-two-images-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let first_path = write_png(&dir, "first.png", image::Rgba([255, 0, 0, 255]));
        let second_path = write_png(&dir, "second.png", image::Rgba([0, 0, 255, 255]));

        let player = VideoPlayer::new();
        player.open(&first_path);
        let deadline = Instant::now() + Duration::from_secs(5);
        let first = loop {
            if let Some(frame) = player.frame_at(0.0) {
                break frame;
            }
            assert!(Instant::now() < deadline, "first image frame timed out");
            thread::sleep(Duration::from_millis(20));
        };

        player.open(&second_path);
        let deadline = Instant::now() + Duration::from_secs(5);
        let second = loop {
            if let Some(frame) = player.frame_at(0.0)
                && frame.seq != first.seq
            {
                break frame;
            }
            assert!(Instant::now() < deadline, "second image frame timed out");
            thread::sleep(Duration::from_millis(20));
        };

        assert!(second.seq > first.seq);
        // Синий B=255 в BGRA: первый байт — синий (255), красный — 0.
        for pixel in second.pixels.as_chunks::<4>().0 {
            assert_eq!([pixel[0], pixel[2]], [255, 0]);
        }

        let _ = std::fs::remove_file(first_path);
        let _ = std::fs::remove_file(second_path);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn other_open_errors_are_not_missing_codec() {
        let error = windows::core::Error::from_hresult(MF_E_UNSUPPORTED_BYTESTREAM_TYPE);
        assert!(!is_codec_missing(&error));
    }
}
