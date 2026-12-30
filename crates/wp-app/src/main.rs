#![windows_subsystem = "windows"] // никакого консольного окна терминала при запуске

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use winit::application::ApplicationHandler;
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::window::{CursorIcon, Fullscreen, Window, WindowId};

// Оконные атрибуты Windows: перетаскивание файлов на окно (OLE drag-and-drop)
// по умолчанию выключено и включается отдельным флагом.
use winit::platform::windows::WindowAttributesExtWindows;

use wp_audio::{
    AudioDriver, AudioPlaylist, PlaybackState as AudioPlaybackState, PlaylistEntry, RepeatMode,
    StemMode, StemStatus,
};
use wp_core::WindowKind;
use wp_ui::{
    ButtonAction, GpuContext, NotaKey, NotaPress, NotaStatus, NotaStem, NotaTransport, PlaylistRow,
    PowerState, RenderError, Renderer, VINYL_DISK_SPEED, VideoControlHit, VideoNotice,
    VideoSurface,
};
use wp_video::VideoPlayer;

mod event;
mod kassette;
mod layout;
mod library;
mod library_ui;
mod nota;
mod playback;
mod session;
mod single_instance;
mod smtc;
mod video;
mod vinyl;
mod win32;
mod window;

use session::{Session, load_session};
use smtc::Smtc;

pub(crate) use layout::{
    SNAP_DISTANCE, asset_root, downloads_dir, pin_window_origin, recordings_dir, resize_zone,
    show_message, snap_candidates, sprite_dir, video_controls_dir, window_layout,
};
pub(crate) use library::{
    LibraryFolder, expand_media_paths, is_media_path, load_library_cache, music_folder,
    save_library_cache, scan_library,
};
pub(crate) use win32::{
    LayeredWindow, apply_window_shape, capture_cursor, disable_dwm_frame, ensure_layered_window,
    global_cursor_position, make_layered_window, monitor_work_area, move_window,
    raise_window_topmost, refresh_nota_shape, window_hwnd, window_rect,
};

#[cfg(test)]
mod tests;

const TICKER_INTERVAL: Duration = Duration::from_millis(400);
/// Кадр анимации питания (включение/выключение прибора).
const POWER_FRAME: Duration = Duration::from_millis(16);
const SPECTRUM_INTERVAL: Duration = Duration::from_millis(30);
const CLOCK_INTERVAL: Duration = Duration::from_millis(250);
/// Период выборки кадров видео: 60 Гц хватает для любого контента, а
/// повторный кадр в рендер не заливается (`set_video_frame` сверяет `seq`).
const VIDEO_INTERVAL: Duration = Duration::from_millis(16);
/// Окно распознавания двойного клика мышью (winit не сообщает click count).
const DOUBLE_CLICK_DELAY: Duration = Duration::from_millis(400);
/// Допустимое смещение курсора между кликами двойного клика, физические px.
const DOUBLE_CLICK_DISTANCE: f64 = 6.0;
/// Сколько кадр видео уступает место показаниям при регулировке громкости
/// и баланса.
const VIDEO_PEEK: Duration = Duration::from_secs(1);
/// Через сколько после последнего движения мыши прячется управление
/// полноэкранного видео. Короткая пауза (1,5 с) — как в плеерах, где
/// управление убирается быстро, как только курсор остановился.
const FULLSCREEN_CONTROLS_HIDE: Duration = Duration::from_millis(1500);
/// Кадр анимации всплывания/скрытия управления полноэкранного видео.
const FULLSCREEN_CONTROLS_FRAME: Duration = Duration::from_millis(16);
/// Нижняя зона окна (доля высоты), движение в которой «поднимает» управление.
const FULLSCREEN_CONTROLS_ZONE: f64 = 0.80;
const DROP_DELAY: Duration = Duration::from_millis(120);
const SEEK_THROTTLE: Duration = Duration::from_millis(100);

/// Скретч «винила»: как часто позиция уходит в аудиодвижок в запасном пути
/// через seek (без готового буфера, длинный трек). Звук с готовым буфером
/// ведёт переменный голос, а этот интервал ограничивает только далёкие
/// уточняющие seek'и. Паритет: `VINYL_SCRATCH_SEEK_MS` в
/// `mobile/nota/src/vinyl.ts`.
const VINYL_SCRATCH_SEEK_INTERVAL: Duration = Duration::from_millis(25);
/// Скретч «винила»: постоянная сглаживания скорости руки, с. Паритет:
/// `VINYL_SCRATCH_RATE_TAU` в `mobile/nota/src/vinyl.ts`.
const VINYL_SCRATCH_RATE_TAU: f64 = 0.025;
/// Скретч «винила»: предел скорости руки относительно 1× в обе стороны.
/// Паритет: `VINYL_SCRATCH_RATE_MAX` в `mobile/nota/src/vinyl.ts`.
const VINYL_SCRATCH_RATE_MAX: f32 = 8.0;
/// Скретч «винила»: порог нулевой скорости — ниже него рука считается
/// замершей, чтобы звук не тянулся на остатках фильтра. Паритет:
/// `VINYL_SCRATCH_RATE_EPS` в `mobile/nota/src/vinyl.ts`.
const VINYL_SCRATCH_RATE_EPS: f64 = 0.02;
/// Скретч «винила»: рука замерла дольше этого — позиция закрепляется
/// (столл): звук так же замирает, как пластинка под рукой. Паритет:
/// `VINYL_SCRATCH_STALL_MS` в `mobile/nota/src/vinyl.ts`.
const VINYL_SCRATCH_STALL_DELAY: Duration = Duration::from_millis(120);
/// Скретч «винила»: отступ от конца ленты, чтобы дотягивание руки до самого
/// конца не обрывало трек посреди скретча — конец придёт после отпускания.
const VINYL_SCRATCH_END_MARGIN: f64 = 0.01;
/// Скретч «винила»: период тика скорости руки. Индикаторы «Ноты» и «винила»
/// идут раз в 30 мс, но скорость голоса должна следовать за рукой гладко
/// (~60 Гц, как кадр на iPhone): иначе «вжух-вжух» ступенится по 30 мс.
const VINYL_SCRATCH_FRAME: Duration = Duration::from_millis(16);
/// Период кадра, пока счётчик «Ноты» ведёт обратный отсчёт подготовки стемов:
/// одометр должен ехать плавно, а не рывками общего тика индикаторов.
const NOTA_STEM_FRAME: Duration = Duration::from_millis(16);

/// Шаг громкости: одна цифра индикатора «VOL LVL» (0..10).
const VOLUME_STEP: f32 = 0.1;
/// Шаг баланса: одна из девяти рисок шкалы (4 шага в каждую сторону от центра).
const BALANCE_STEP: f32 = 0.125;
/// Шаг изменения bass/treble в дБ.
const TONE_STEP_DB: f32 = 2.0;
/// Задержка перед автоповтором удержания кнопки-регулятора.
const HOLD_DELAY: Duration = Duration::from_millis(320);
/// Период автоповтора: удержание VOL/BALANCE/BASS/TREBLE «крутит» ручку.
const HOLD_REPEAT: Duration = Duration::from_millis(60);
/// Шаг перемотки при удержании NEXT/PREV (в секундах за одно срабатывание).
const SEEK_HOLD_STEP_SECS: f64 = 1.0;
/// Период автоповтора перемотки: удержание NEXT/PREV тянет позицию трека.
const SEEK_HOLD_REPEAT: Duration = Duration::from_millis(100);
/// Минимальный интервал между применениями размера при перетаскивании угла.
///
/// События мыши приходят с частотой 125–1000 Гц, и без ограничения каждое из
/// них давало бы `SetWindowPos` + перестройку геометрии. Промежуточные шаги
/// мельче пикселя курсора не нужны, поэтому 4 мс (≈250 шагов/с) — это уже
/// «пиксель в пиксель», но очередь событий не забивается.
const RESIZE_STEP: Duration = Duration::from_millis(4);

/// Как часто во время перетаскивания перерисовывается содержимое окна.
///
/// Кадр нельзя запрашивать на каждый шаг мыши: `WM_PAINT` приходит на каждое
/// изменение размера окна, а полный кадр стоит пересоздания swapchain'а
/// (`Renderer::sync_target`), отрисовки и `present`. Замеры на 150 % DPI:
/// без ограничения цикл обрабатывает ~34 движения мыши за 0,4 с, с шагом
/// 16 мс — ~54. Шаг 16 мс оставляет содержимое плавным (кадр на каждый
/// интервал вертикальной синхронизации), а размер окна применяется чаще:
/// ~120 раз в секунду вместо ~110. Более редкие кадры (33–100 мс) дают ещё
/// десяток шагов, но картинка начинает заметно отставать от курсора.
const RESIZE_FRAME: Duration = Duration::from_millis(16);

/// Порог ротации `winplayer.log` при следующем запуске (1 МБ).
///
/// Лог открывается в режиме append и не затирает историю предыдущих
/// запусков: при разборе «чужих» машин это часто единственный след
/// падения. Проверка и ротация происходят только на старте: если файл
/// уже больше порога, он уезжает в `winplayer.old.log`
/// (перезаписывается), а новый начинается чистым. Жёсткого максимума
/// нет: за одну долгую сессию лог может вырасти сильнее.
const LOG_MAX_BYTES: u64 = 1024 * 1024;

/// Звуки «Ноты» лежат рядом со спрайтами, в отдельной папке.
const NOTA_AUDIO_DIR: &str = "assets/sprites/audio_nota_203";
/// Звук нажатия кнопок панели «винила».
const VINYL_AUDIO_DIR: &str = "assets/sprites/audio_vinyl";
/// Скорость быстрой перемотки «Ноты» относительно реального времени:
/// за секунду удержания Prev/Next плёнка проходит 16 секунд записи.
const NOTA_REWIND_SPEED: f64 = 16.0;

/// Что делать с файлами, выбранными в диалоге.
///
/// Диалоги открываются из разных мест, и раньше это различие выражалось
/// булевым `autoplay_first`, из-за чего кнопка EJECT/OPEN просто дописывала
/// выбранный трек в конец плейлиста: в «деке» оставался прежний файл, и Play
/// играл его вместо только что выбранного.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FileIntent {
    /// Только добавить в плейлист: текущий трек и «дека» не меняются
    /// (перетаскивание файлов, «Добавить треки», папки из библиотеки).
    AddOnly,
    /// Загрузить первый выбранный файл в «деку» — он становится текущим,
    /// звук пойдёт по кнопке Play (кнопка EJECT/OPEN в главном окне).
    LoadFirst,
}

/// Что восстановить после фонового чтения сессии.
#[derive(Clone, Debug)]
struct RestoreSelection {
    /// Путь текущего трека в прошлой сессии.
    current: Option<PathBuf>,
    /// Позиция текущего трека в секундах.
    position_secs: f64,
}

/// События из фоновых потоков (диалоги выбора файлов).
#[derive(Debug)]
enum AppEvent {
    /// Пользователь выбрал файлы и указал, что с ними делать.
    FilesChosen {
        paths: Vec<PathBuf>,
        intent: FileIntent,
    },
    /// Выбран сохранённый плейлист (M3U/M3U8) для добавления в текущий.
    PlaylistChosen(PathBuf),
    /// Выбран путь для сохранения текущего плейлиста.
    PlaylistSavePath(PathBuf),
    /// Прогресс фонового поиска папок с музыкой (окно библиотеки).
    LibraryScanProgress { found: usize, scanned: usize },
    /// Поиск завершён: найденные папки с числом аудиофайлов.
    LibraryScanDone { folders: Vec<LibraryFolder> },
    /// Метаданные добавленных файлов прочитаны в фоне, записи готовы к вставке.
    TracksPrepared {
        entries: Vec<PlaylistEntry>,
        intent: FileIntent,
        from_drop: bool,
        /// Сессия: какой трек сделать текущим и с какой позиции продолжить.
        restore: Option<RestoreSelection>,
    },
    /// Прогресс чтения метаданных при добавлении файлов.
    TracksAddProgress { done: usize, total: usize },
    /// Диалог закрыт без выбора.
    DialogClosed,
    /// Команда из системного оверлея Windows (SMTC): кнопки и перемотка.
    MediaControl(MediaControl),
}

/// Действие, пришедшее из системного оверлея мультимедиа.
#[derive(Clone, Copy, Debug)]
pub(crate) enum MediaControl {
    Play,
    /// Только пауза: если трек уже стоит, команда ничего не меняет.
    Pause,
    Stop,
    Next,
    Previous,
    /// Абсолютная позиция в секундах (полоса перемотки оверлея).
    Seek(f64),
}

/// Форматы, которые плеер умеет открыть в плейлисте.
///
/// Помимо музыки сюда входят видео-контейнеры: картинку декодирует Media
/// Foundation (`wp-video`), звук — Symphonia или тоже Media Foundation
/// (`wp-audio`). Поэтому `.mov`, `.mkv`, `.avi`, `.wmv` и т.п. ведут себя как
/// обычные треки: их можно перетащить, добавить через диалог и включить в
/// плейлист.
///
/// Список живёт в `wp-audio`: это единственное место, которое знает, что
/// реально умеет открыть. `.ape`, `.wv` и `.m4p` сюда не входят — первые два
/// не поддерживает ни Symphonia, ни Media Foundation, а `.m4p` защищён DRM.
/// Файл с таким расширением не должен появляться в плейлисте и «молча не
/// открываться».
pub use wp_audio::MEDIA_EXTENSIONS;

// §5.1: масштаб окна s в диапазоне 0.5..3.0; зона захвата нижнего правого
// угла ("болтика") — max(16 * s * dpi_scale, 14) physical px.
const SCALE_MIN: f64 = 0.5;
const SCALE_MAX: f64 = 3.0;

struct App {
    states: Vec<WindowState>,
    next_ticker: Instant,
    next_spectrum: Instant,
    /// Момент последнего тика индикаторов: по нему считается `dt`, поэтому
    /// анимация не замедляется, если цикл проснулся позже срока.
    last_spectrum_tick: Instant,
    next_clock: Instant,
    modifiers: ModifiersState,
    audio: AudioDriver,
    playlist: AudioPlaylist,
    /// Системный оверлей Windows (System Media Transport Controls).
    ///
    /// `None` — WinRT/SMTC недоступны или окно ещё не создано: плеер работает
    /// без оверлея и мультимедийных клавиш.
    smtc: Option<Smtc>,
    pending_drops: Vec<PathBuf>,
    drop_deadline: Option<Instant>,
    /// Пути из командной строки, добавляются после создания окон.
    startup_paths: Vec<PathBuf>,
    /// Прошлая сессия: настройки применяются сразу, плейлист — после
    /// создания окон и в фоновом потоке.
    pending_restore: Option<Session>,
    last_seek: Instant,
    last_logged_path: Option<PathBuf>,
    /// Какие окна были видимы до перехода в режим кассеты.
    kassette_hidden: Vec<WindowKind>,
    /// Защита от быстрых повторных кликов в режиме кассеты.
    last_track_change: Instant,
    /// Кнопка, которую пользователь держит нажатой (автоповтор/перемотка).
    hold: Option<HoldRepeat>,
    /// Результат нажатия клавиши «Ноты», сыгранный на pointer_down
    /// (`nota_press_down`): при отпускании `handle_nota_action` берёт защёлки
    /// и звуки отсюда, чтобы щелчок не ждал конца удержания кнопки.
    nota_pending_press: Option<(ButtonAction, NotaPress)>,
    /// Активная перемотка «Ноты» (Prev/Next) по общему таймлайну плейлиста.
    nota_rewind: Option<NotaRewind>,
    /// Корень ресурсов (каталог, внутри которого лежит `assets`).
    assets: PathBuf,
    /// Открыт ли сейчас диалог выбора файлов (второй не запускаем).
    dialog_open: bool,
    /// Последняя папка, выбранная в диалогах этой сессии. Нужна, чтобы
    /// проводник не открывался в случайном месте, запомненном Windows.
    dialog_dir: Option<PathBuf>,
    /// Прокси event loop: диалоги работают в фоновом потоке и возвращают
    /// результат событием, не блокируя отрисовку и закрытие окон.
    proxy: EventLoopProxy<AppEvent>,
    /// Общий GPU-контекст (Instance, Adapter, Device, Queue) на все окна.
    gpu: GpuContext,
    /// Момент прошлого шага анимации питания (включение/выключение прибора).
    last_power_tick: Instant,
    /// Найденные папки с аудиофайлами для окна библиотеки.
    library: Vec<LibraryFolder>,
    /// Идёт ли сейчас фоновый обход дисков.
    library_scanning: bool,
    /// Сколько папок уже найдено в текущем обходе (для строки статуса).
    library_found: usize,
    /// Сколько каталогов уже просмотрено в текущем обходе.
    library_scanned: usize,
    /// Сколько фоновых задач добавления файлов сейчас выполняется.
    add_pending: usize,
    /// Сколько файлов уже обработано в последней задаче добавления.
    add_done: usize,
    /// Сколько всего файлов в последней задаче добавления (0 — ещё считаем).
    add_total: usize,
    /// Декодер видеопотока текущего файла (Media Foundation).
    video: VideoPlayer,
    /// Главное окно сейчас показывает видео: показания ЖК-дисплея в поле
    /// погашены, а подложка `video_window` стала чёрным экраном.
    video_active: bool,
    /// В видеополе висит баннер «нет декодера» (HEVC/H.265 без системного
    /// расширения). Флаг хранит последнее применённое состояние, чтобы не
    /// пересобирать текстовый слой на каждый тик.
    video_notice: bool,
    /// Номер последнего кадра, отданного в рендер.
    video_seq: u64,
    /// Последнее залогированное состояние видеополя `(активно, скрыто, кадр)`.
    /// Пишем строку только при изменении, чтобы журнал не забивался.
    last_video_state: Option<(bool, bool, bool)>,
    /// Когда в следующий раз забрать кадр из декодера.
    next_video: Instant,
    /// Полноэкранное окно видео (открывается двойным кликом в видеополе).
    video_fullscreen: Option<FullscreenVideo>,
    /// Время и позиция последнего левого клика по видеополю: по паре
    /// кликов распознаётся двойной (winit не отдаёт click count).
    video_click: Option<(Instant, PhysicalPosition<f64>)>,
    /// Время и позиция последнего левого клика в полноэкранном окне видео.
    fullscreen_click: Option<(Instant, PhysicalPosition<f64>)>,
    /// Курсор в полноэкранном окне (для распознавания двойного клика).
    fullscreen_cursor: PhysicalPosition<f64>,
    /// Курсор полноэкранного окна сейчас виден. Держим состояние сами,
    /// чтобы не дёргать `set_cursor_visible` на каждое движение мыши.
    fullscreen_cursor_visible: bool,
    /// До какого момента показывать управление полноэкранного видео.
    /// `None` — управление спрятано (или курсор держит его открытым).
    fullscreen_controls_until: Option<Instant>,
    /// Тянется ли сейчас ползунок шкалы в полноэкранном окне.
    fullscreen_seeking: bool,
    /// Тянется ли сейчас ползунок громкости в полноэкранном окне.
    fullscreen_volume_dragging: bool,
    /// Прошлый тик анимации всплывания управления (для плавного шага по dt).
    last_fullscreen_tick: Instant,
    /// До какого момента кадр видео скрыт, чтобы показать громкость/баланс.
    video_peek_until: Option<Instant>,
    /// Трек открывали на воспроизведение, но звука в файле может не быть
    /// (видео без аудиодорожки). Флаг переживает неудачное открытие звука:
    /// когда `refresh_video` подставит тишину, трек сразу запустится.
    silent_autoplay: bool,
    /// Тишина для текущего видео уже запрошена. Защищает от повторной
    /// отправки `OpenSilence` на каждый тик, пока аудиопоток её открывает.
    silence_requested: bool,
    /// Запуск «винила» поставлен в очередь: тонарм едет на пластинку, а звук
    /// начнётся только после того, как игла коснётся диска (см.
    /// `cue_vinyl_start` и `pump_vinyl_pending_start`).
    vinyl_pending_start: bool,
    /// Скретч «винила»: пластинка в руке левой кнопки — угол диска и позиция
    /// звука идут за курсором (см. `start_vinyl_scratch`). `None` — пластинка
    /// не в руке.
    vinyl_scratch: Option<VinylScratch>,
    /// Ручное вращение DJ-пластинки: угол диска и скорость голоса DJ. Позиция и
    /// вывод основного трека при этом не трогаются.
    vinyl_dj_scratch: Option<VinylDjScratch>,
    /// Кнопка «ЗАПИСЬ» нажата и команда запуска записи уже отправлена, но
    /// аудиопоток мог её ещё не обработать. Нужно, чтобы Stop/выключение
    /// питания не потерялись из-за гонки с запуском.
    record_requested: bool,
    /// Сколько запусков записи ещё не прислали свой `RecordingResult`:
    /// отложенный результат прошлой записи не должен снимать защёлку REC
    /// у уже начатой следующей.
    record_outstanding: usize,
    /// Намерение «поставить деку на паузу ради сепарации»: нажата «1-4»/«3-2»,
    /// тиковый синхронизатор подтвердит паузу, как только движок заявит
    /// `Preparing` (команда `SetStemMode` ещё могла не дойти до потока).
    stem_holds_playback: bool,
    /// Деку фактически поставила на паузу сепарация: по готовности
    /// (`Ready`/`Failed`) её нужно снова запустить.
    stem_paused_deck: bool,
    /// Момент перехода движка в `Preparing` — по нему тиковый синхронизатор
    /// оценивает остаток сепарации для обратного отсчёта счётчика «Ноты».
    stem_job_started: Option<Instant>,
    /// Последние применённые громкость и баланс — по их изменению включается
    /// временный показ показаний. `None` до первой синхронизации.
    last_volume: Option<f64>,
    last_balance: Option<f64>,
}

/// Состояние удержания кнопки (автоповтор регулятора или перемотка).
#[derive(Clone, Copy, Debug)]
struct HoldRepeat {
    action: ButtonAction,
    window: WindowId,
    /// Момент следующего срабатывания автоповтора. `None` — повтор больше
    /// не нужен (например, удержание дошло до конца плейлиста), но кнопка
    /// ещё нажата: отпускание не должно выполнить действие второй раз.
    next: Option<Instant>,
    /// Был ли уже хотя бы один автоповтор (тогда клик при отпускании не считается).
    repeated: bool,
}

/// Состояние пластинки «винила» в руке («диджейский» скретч): левая кнопка
/// взяла бороздки, и угол диска с позицией звука следуют за курсором.
#[derive(Clone, Copy, Debug)]
struct VinylScratch {
    /// Угол курсора в момент захвата (рад): точка отсчёта для развёртки.
    last_angle: f32,
    /// Накопленный поворот руки относительно точки захвата (рад): на столько
    /// же повёрнута пластинка и на столько же сдвинута позиция звука.
    accumulated: f32,
    /// Угол пластинки в момент захвата (рад): к нему прибавляется поворот руки.
    disc_angle: f32,
    /// Позиция трека в момент захвата (с): к ней прибавляется поворот руки,
    /// переведённый в секунды через скорость пластинки.
    base_position: f64,
    /// Последняя вычисленная позиция: уходит в аудиодвижок на тике (при
    /// движении или при замершей руке — столл).
    pending: f64,
    /// Позиция, последний раз отправленная в аудиодвижок: пока она не изменилась
    /// и рука не замерла, досылать нечего.
    last_sent: f64,
    /// Момент последнего движения руки: замерла дольше
    /// `VINYL_SCRATCH_STALL_DELAY` — начинается столл.
    last_move: Instant,
    /// Момент последней отправки позиции: отправки троттлятся
    /// `VINYL_SCRATCH_SEEK_INTERVAL`.
    last_seek: Instant,
    /// Столл уже закреплён: рука замерла, позиция дослана один раз, а вывод
    /// заморожен (запасной путь без голоса). Повторные seek'и идут только
    /// после нового движения руки. Паритет: `stalled` в `mobile/nota/src/app.ts`.
    stalled: bool,
    /// Вывод сейчас заморожен нашим `SetScratchFreeze(true)` — его нужно
    /// разморозить при движении руки или отпускании пластинки.
    frozen: bool,
    /// Сглаженная скорость руки (секунд трека за секунду, знак — направление):
    /// каждый тик уходит в голос скретча, как `scratchRate` на iPhone.
    rate: f32,
    /// Момент предыдущего тика оценки скорости руки.
    last_tick: Instant,
    /// Позиция звука на предыдущем тике (для производной скорости).
    last_tick_position: f64,
    /// Звук ведёт переменный голос `ScratchVoice` (буфер трека готов в
    /// движке). `false` — запасной путь через seek и заморозку вывода.
    voice: bool,
}

/// Состояние ручного вращения DJ-пластинки: угол диска, скорость руки и
/// признак готовности независимого голоса скретча текущего трека. Позиция
/// основного трека здесь не хранится — её голос DJ не сбивает.
#[derive(Clone, Copy, Debug)]
struct VinylDjScratch {
    /// Угол курсора в момент захвата (рад).
    last_angle: f32,
    /// Накопленный поворот руки (рад).
    accumulated: f32,
    /// Угол DJ-диска в момент захвата (рад).
    disc_angle: f32,
    /// Сглаженная скорость руки (оборотов в секунду относительно 33⅓).
    rate: f32,
    /// Момент предыдущего тика оценки скорости.
    last_tick: Instant,
    /// Накопленный угол на предыдущем тике.
    last_tick_angle: f32,
    /// Звучит ли уже отдельный голос DJ-скретча (буфер трека готов).
    voice: bool,
}

impl HoldRepeat {
    /// Повторяются только ступенчатые регуляторы (громкость/баланс/тембр).
    fn is_repeatable(action: ButtonAction) -> bool {
        matches!(
            action,
            ButtonAction::VolumeUp
                | ButtonAction::VolumeDown
                | ButtonAction::BalanceLeft
                | ButtonAction::BalanceRight
                | ButtonAction::BassUp
                | ButtonAction::BassDown
                | ButtonAction::TrebleUp
                | ButtonAction::TrebleDown
        )
    }

    /// Удержание NEXT/PREV включает перемотку вместо переключения трека.
    fn is_seek(action: ButtonAction) -> bool {
        matches!(action, ButtonAction::Next | ButtonAction::Previous)
    }

    /// Кнопки, для которых удержание имеет собственное действие.
    fn is_holdable(action: ButtonAction) -> bool {
        Self::is_repeatable(action) || Self::is_seek(action)
    }
}

/// Куда ведёт очередной шаг перемотки удержанием NEXT/PREV.
#[derive(Clone, Copy, Debug, PartialEq)]
enum SeekHoldStep {
    /// Новая позиция в текущем треке.
    Within(f64),
    /// Текущий трек пройден до конца; значение — перелёт за конец, секунды.
    NextTrack(f64),
    /// Начало текущего трека пройдено; значение — недостача до начала, секунды.
    PreviousTrack(f64),
}

/// Выбирает шаг перемотки: остаться в треке или перейти на соседний.
///
/// Удержание NEXT/PREV не должно упираться в границу файла: когда стрелка
/// проходит конец трека, перемотка продолжается уже в следующем (для PREV —
/// в предыдущем), пока кнопка остаётся нажатой. Поэтому граница не просто
/// обрезается по `duration`/нулю, а сообщает вызывающему коду о переходе.
fn seek_hold_step(position: f64, duration: f64, direction: f64, step_secs: f64) -> SeekHoldStep {
    let target = position + direction * step_secs;
    if direction > 0.0 && target >= duration {
        SeekHoldStep::NextTrack((target - duration).max(0.0))
    } else if direction < 0.0 && target < 0.0 {
        SeekHoldStep::PreviousTrack((-target).max(0.0))
    } else {
        SeekHoldStep::Within(target.clamp(0.0, duration))
    }
}

/// Активная перемотка «Ноты».
///
/// Prev/Next — не переключение трека, а быстрая перемотка плёнки: позиция
/// двигается по общему таймлайну плейлиста, а при пересечении границы трека
/// открывается соседний файл и ставится на нужное место.
struct NotaRewind {
    /// `+1` — вперёд (Next), `-1` — назад (Prev).
    direction: i8,
    /// Позиция от начала плейлиста, секунды.
    position: f64,
}

struct WindowState {
    kind: WindowKind,
    window: Arc<Window>,
    renderer: Renderer,
    cursor: PhysicalPosition<f64>,
    scale: f64,
    /// Логический размер окна (у кассеты зависит от выбранного скина).
    base_size: [f32; 2],
    drag: Option<WindowDrag>,
    resize: Option<WindowResize>,
    /// Зона изменения размера под курсором (угол или нижняя грань).
    resize_hover: Option<ResizeEdge>,
    /// Слоистое окно «Ноты» (`None` — кадр идёт через swapchain).
    layered: Option<LayeredWindow>,
    /// Когда окно рисовало кадр в последний раз (троттлинг живого ресайза).
    last_frame: Instant,
}

impl WindowState {
    /// Рисует кадр и, если окно слоистое, отдаёт его системе.
    ///
    /// Для слоистого окна пиксели кадра копируются в DIB-секцию и уходят в
    /// `UpdateLayeredWindow` — это единственный путь получить попиксельную
    /// прозрачность там, где поверхность умеет только `Opaque`.
    fn render_frame(&mut self) -> Result<(), RenderError> {
        self.renderer.render()?;
        let Some((pixels, size)) = self.renderer.layered_frame() else {
            return Ok(());
        };
        let Some(hwnd) = window_hwnd(&self.window) else {
            return Ok(());
        };
        // winit пересобирает `GWL_EXSTYLE` из своих флагов при каждом
        // `set_visible`: стиль возвращается перед каждым кадром, иначе
        // `UpdateLayeredWindow` отвечает 87 и окно остаётся пустым.
        ensure_layered_window(&self.window);
        let matches = self
            .layered
            .as_ref()
            .is_some_and(|layered| layered.width == size.width && layered.height == size.height);
        if !matches {
            self.layered = LayeredWindow::new(hwnd, size.width, size.height);
            if self.layered.is_none() {
                log::warn!(
                    "layered window: не удалось создать DIB {}x{}",
                    size.width,
                    size.height
                );
                return Ok(());
            }
        }
        if let Some(layered) = self.layered.as_ref() {
            layered.present(pixels);
        }
        Ok(())
    }
}

/// Полноэкранное окно видео. Живёт отдельно от [`WindowState`]: у него нет
/// спрайтов и png-фона, только поверхность с кадром.
struct FullscreenVideo {
    window: Arc<Window>,
    surface: VideoSurface,
    /// Номер кадра, уже загруженного в `surface`.
    seq: u64,
}

#[derive(Clone)]
struct WindowDrag {
    last_cursor: PhysicalPosition<i32>,
    attached: Vec<WindowKind>,
    moved: bool,
}

/// За какую грань тянется окно.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResizeEdge {
    /// Правый нижний угол: пропорциональное масштабирование (соотношение сторон).
    Corner,
    /// Нижняя грань: меняется только высота, ширина остаётся прежней.
    Bottom,
}

#[derive(Clone)]
struct WindowResize {
    edge: ResizeEdge,
    start_cursor: PhysicalPosition<i32>,
    start_outer: PhysicalPosition<i32>,
    start_size: PhysicalSize<u32>,
    attached: Vec<(WindowKind, PhysicalPosition<i32>)>,
    /// Когда размер применялся в последний раз (троттлинг живого ресайза).
    last_apply: Instant,
}

impl App {
    fn new(startup_paths: Vec<PathBuf>, gpu: GpuContext, proxy: EventLoopProxy<AppEvent>) -> Self {
        let now = Instant::now();
        let audio = AudioDriver::new();
        let mut playlist = AudioPlaylist::new();
        // Настройки применяем сразу: они не зависят от окон. Плейлист и
        // позиция ждут создания окон и читаются в фоне (см. `resumed`).
        let pending_restore = load_session();
        if let Some(session) = &pending_restore {
            if let Some(volume) = session.volume {
                audio.set_volume(volume);
            }
            if let Some(balance) = session.balance {
                audio.set_balance(balance);
            }
            audio.set_tone(
                session.bass_db.unwrap_or(0.0),
                session.treble_db.unwrap_or(0.0),
            );
            if let Some(repeat) = session.repeat {
                playlist.set_repeat(repeat);
            }
            if let Some(shuffle) = session.shuffle {
                playlist.set_shuffle(shuffle);
            }
        }
        Self {
            states: Vec::new(),
            next_ticker: now + TICKER_INTERVAL,
            next_spectrum: now + SPECTRUM_INTERVAL,
            last_spectrum_tick: now,
            next_clock: now + CLOCK_INTERVAL,
            modifiers: ModifiersState::default(),
            audio,
            playlist,
            smtc: None,
            pending_drops: Vec::new(),
            drop_deadline: None,
            startup_paths,
            pending_restore,
            last_seek: Instant::now(),
            last_logged_path: None,
            kassette_hidden: Vec::new(),
            last_track_change: Instant::now(),
            hold: None,
            nota_pending_press: None,
            nota_rewind: None,
            assets: asset_root(),
            dialog_open: false,
            dialog_dir: None,
            proxy,
            gpu,
            last_power_tick: now,
            library: load_library_cache(),
            library_scanning: false,
            library_found: 0,
            library_scanned: 0,
            add_pending: 0,
            add_done: 0,
            add_total: 0,
            video: VideoPlayer::new(),
            video_active: false,
            video_notice: false,
            video_seq: 0,
            last_video_state: None,
            next_video: now,
            video_fullscreen: None,
            video_click: None,
            fullscreen_click: None,
            fullscreen_cursor: PhysicalPosition::new(0.0, 0.0),
            fullscreen_cursor_visible: true,
            fullscreen_controls_until: None,
            fullscreen_seeking: false,
            fullscreen_volume_dragging: false,
            last_fullscreen_tick: now,
            video_peek_until: None,
            silent_autoplay: false,
            silence_requested: false,
            vinyl_pending_start: false,
            vinyl_scratch: None,
            vinyl_dj_scratch: None,
            record_requested: false,
            record_outstanding: 0,
            stem_holds_playback: false,
            stem_paused_deck: false,
            stem_job_started: None,
            last_volume: None,
            last_balance: None,
        }
    }

    fn state_mut(&mut self, window_id: WindowId) -> Option<&mut WindowState> {
        self.states
            .iter_mut()
            .find(|state| state.window.id() == window_id)
    }

    fn state_index(&self, window_id: WindowId) -> Option<usize> {
        self.states
            .iter()
            .position(|state| state.window.id() == window_id)
    }

    fn main_mut(&mut self) -> Option<&mut WindowState> {
        self.states
            .iter_mut()
            .find(|state| state.kind == WindowKind::Main)
    }

    /// Нужен ли цикл на каждый тик индикаторов ([`SPECTRUM_INTERVAL`]).
    ///
    /// Пока идёт воспроизведение или стрелки затухают, окно будится 33 раза в
    /// секунду; в тишине (пауза, стоп, погашенный прибор) — нет.
    fn spectrum_active(&self) -> bool {
        if self.audio.state() == AudioPlaybackState::Playing
            || self.nota_rewind.is_some()
            || self.audio.is_recording()
            || self.record_requested
        {
            return true;
        }
        self.states
            .iter()
            .filter(|state| state.window.is_visible() == Some(true))
            .any(|state| !state.renderer.indicators_idle())
    }

    fn handle_button_action(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        action: ButtonAction,
    ) {
        match action {
            ButtonAction::Close => {
                let main = self
                    .states
                    .iter()
                    .any(|state| state.window.id() == window_id && state.kind == WindowKind::Main);
                if main {
                    event_loop.exit();
                } else if let Some(state) = self.state_mut(window_id) {
                    state.window.set_visible(false);
                }
            }
            ButtonAction::TogglePlaylist => self.toggle_window(event_loop, WindowKind::Playlist),
            ButtonAction::ToggleKassette => self.toggle_kassette_mode(event_loop),
            // Механические клавиши «Ноты»: защёлки, звуки, аудио и перемотка.
            ButtonAction::NotaPower
            | ButtonAction::NotaRecord
            | ButtonAction::NotaSpeed9
            | ButtonAction::NotaSpeed19
            | ButtonAction::NotaKey(_)
            | ButtonAction::NotaCounterReset
            | ButtonAction::NotaStop
            | ButtonAction::NotaPrev
            | ButtonAction::NotaPlay
            | ButtonAction::NotaNext
            | ButtonAction::NotaPause
            | ButtonAction::NotaNoise => self.handle_nota_action(window_id, action),
            ButtonAction::Power => {
                // Питание прибора целиком (стрелки, дисплей, спектр, лампочка
                // кнопки) — та же сеть, что у клавиши «СЕТЬ» магнитофона.
                // Нажатие во время анимации разворачивает её обратно.
                // Кнопка питания есть у главного окна и у «винила»; состояние
                // сети хранит главное окно — «винил» щёлкает ту же сеть.
                if let Some(on) = self
                    .states
                    .iter()
                    .find(|state| state.kind == WindowKind::Main)
                    .map(|state| {
                        !matches!(
                            state.renderer.power_state(),
                            PowerState::On | PowerState::Booting
                        )
                    })
                {
                    self.set_app_power(on);
                }
            }
            ButtonAction::ToggleShuffle => {
                self.toggle_shuffle();
                if let Some(state) = self.state_mut(window_id) {
                    state.window.request_redraw();
                }
            }
            ButtonAction::Play => self.play_current(),
            ButtonAction::Pause => self.toggle_pause(),
            ButtonAction::TogglePlayPause => self.toggle_pause(),
            ButtonAction::Stop => self.stop_playback(),
            ButtonAction::StopEject => {
                if self.audio.state() == AudioPlaybackState::Stopped {
                    self.eject_file();
                } else {
                    self.stop_playback();
                }
            }
            ButtonAction::Previous => self.previous_track(),
            ButtonAction::Next => self.next_track(),
            ButtonAction::Eject => self.eject_file(),
            ButtonAction::VolumeUp
            | ButtonAction::VolumeDown
            | ButtonAction::BalanceLeft
            | ButtonAction::BalanceRight
            | ButtonAction::BassUp
            | ButtonAction::BassDown
            | ButtonAction::TrebleUp
            | ButtonAction::TrebleDown => {
                self.step_control(window_id, action);
            }
            ButtonAction::PlAddTracks => self.open_library(event_loop),
            ButtonAction::PlAdd => self.load_playlist_async(),
            ButtonAction::PlSaveAs => self.save_playlist_async(),
            ButtonAction::PlClear => self.clear_playlist(),
            ButtonAction::LibAddSelected => self.add_library_selection(),
            // Системный обход каталогов остаётся запасным вариантом: он
            // добавляет треки сразу, минуя библиотеку.
            ButtonAction::LibBrowse => self.pick_folders_async(),
            ButtonAction::LibRefresh => self.start_library_scan(true),
        }
        for state in &self.states {
            state.window.request_redraw();
        }
    }

    /// Один шаг ступенчатого регулятора (громкость, баланс, bass, treble)
    /// и сразу же отправка значения в аудиодвижок.
    ///
    /// Используется и одиночным кликом, и автоповтором удержания кнопки,
    /// поэтому шаг везде одинаковый: громкость — 0.1 (одна цифра «VOL LVL»),
    /// баланс — 1/8 (одна риска шкалы), тембр — 2 дБ.
    fn step_control(&mut self, window_id: WindowId, action: ButtonAction) {
        let Some(state) = self.state_mut(window_id) else {
            return;
        };
        match action {
            ButtonAction::VolumeUp => state.renderer.nudge_volume(VOLUME_STEP),
            ButtonAction::VolumeDown => state.renderer.nudge_volume(-VOLUME_STEP),
            ButtonAction::BalanceLeft => state.renderer.nudge_balance(-BALANCE_STEP),
            ButtonAction::BalanceRight => state.renderer.nudge_balance(BALANCE_STEP),
            ButtonAction::BassUp => state.renderer.nudge_bass(TONE_STEP_DB),
            ButtonAction::BassDown => state.renderer.nudge_bass(-TONE_STEP_DB),
            ButtonAction::TrebleUp => state.renderer.nudge_treble(TONE_STEP_DB),
            ButtonAction::TrebleDown => state.renderer.nudge_treble(-TONE_STEP_DB),
            _ => return,
        }
        self.sync_ui_to_audio(window_id, false);
    }

    /// Применяет изменения UI к аудиодвижку (громкость, баланс, seek, тембр).
    fn sync_ui_to_audio(&mut self, window_id: WindowId, force_seek: bool) {
        let can_seek = force_seek || self.last_seek.elapsed() >= SEEK_THROTTLE;
        let (kind, volume, balance, seek, bass, treble, pitch, pitch_level) = {
            let Some(state) = self.state_mut(window_id) else {
                return;
            };
            let kind = state.kind;
            let volume = state.renderer.volume() as f64;
            let balance = (state.renderer.balance() as f64 - 0.5) * 2.0;
            let seek = if can_seek {
                state.renderer.take_seek()
            } else {
                None
            };
            let bass = state.renderer.bass_db() as f64;
            let treble = state.renderer.treble_db() as f64;
            // Темп «винила»: множитель ручки строуба. Для остальных окон он
            // равен 1.0 (ручки там нет).
            let pitch = state.renderer.vinyl_pitch();
            let pitch_level = state.renderer.vinyl_pitch_level();
            (
                kind,
                volume,
                balance,
                seek,
                bass,
                treble,
                pitch,
                pitch_level,
            )
        };
        match kind {
            WindowKind::Main => {
                self.audio.set_volume(volume);
                self.audio.set_balance(balance);
                self.audio.set_tone(bass as f32, treble as f32);
                // Регулировка громкости/баланса прячет кадр на секунду:
                // иначе поле видео закрывает именно те показания, по которым
                // пользователь выставляет уровень.
                let changed = self
                    .last_volume
                    .is_some_and(|last| (last - volume).abs() > 1e-4)
                    || self
                        .last_balance
                        .is_some_and(|last| (last - balance).abs() > 1e-4);
                self.last_volume = Some(volume);
                self.last_balance = Some(balance);
                if changed {
                    self.peek_video();
                }
                if let Some(seek) = seek {
                    let duration = self.audio.duration_secs();
                    let target = seek as f64 * duration;
                    self.audio.seek_secs(target);
                    self.video.seek(target);
                    self.last_seek = Instant::now();
                }
            }
            WindowKind::Playlist | WindowKind::Library => {}
            WindowKind::Kassette => {}
            WindowKind::Vinyl | WindowKind::VinylDj => {
                // У «винила» два регулятора: бегунок громкости и ручка
                // строуба. Баланс и тембр здесь не трогаем, иначе положение
                // ручек главного окна сбрасывалось бы дефолтами.
                //
                // Громкость у окон независимая: основной «винил» ведёт
                // громкость трека, DJ-вертушка — громкость своего голоса,
                // поэтому ручка DJ не глушит музыку, а ручка основного окна
                // не меняет эффект.
                if kind == WindowKind::Vinyl {
                    self.audio.set_volume(volume);
                } else {
                    self.audio.set_dj_volume(volume);
                }
                // Скорость пластинки и звука — один и тот же множитель:
                // ±8 % как у Technics SL-1210 MK7.
                self.audio.set_speed(pitch);
                // Ручка строуба остаётся одной на обе вертушки.
                for state in &mut self.states {
                    if state.kind != kind
                        && matches!(state.kind, WindowKind::Vinyl | WindowKind::VinylDj)
                        && state.renderer.set_vinyl_pitch_level(pitch_level)
                    {
                        state.window.request_redraw();
                    }
                }
            }
            WindowKind::Nota => {
                // Регуляторы «СПРОИЗВЕДЕНИЕ» магнитофона — уровни каналов
                // поверх общей громкости. В кортеже выше их нет (там ручки
                // главного окна), поэтому забираем отдельно.
                let (levels, record_levels, noise) = self
                    .states
                    .iter()
                    .find(|state| state.window.id() == window_id)
                    .map(|state| {
                        (
                            state.renderer.nota_play_levels(),
                            state.renderer.nota_record_levels(),
                            state.renderer.nota_noise(),
                        )
                    })
                    .unwrap_or(([1.0, 1.0], [1.0, 1.0], (false, 0.0)));
                self.audio
                    .set_channel_levels(levels[0] as f64, levels[1] as f64);
                // Регуляторы «ЗАПИСЬ» меняют усиление микрофона на лету.
                self.audio
                    .set_record_levels(record_levels[0] as f64, record_levels[1] as f64);
                // Клавиша СШП и регулятор глубины — в тот же DSP-тракт:
                // уровень ручки меняется прямо во время перетаскивания.
                self.audio.set_noise_reduction(noise.0, f64::from(noise.1));
            }
        }
    }

    /// Синхронизирует тембр из аудиодвижка обратно в UI.
    ///
    /// Возвращает `true`, если обновились показания на табло: смена пути
    /// означает новые метаданные, тикер и позицию, то есть нужен кадр.
    /// Тихое обновление тембра само по себе ничего не рисует — значения
    /// забирает [`Self::bass_db`]/[`Self::treble_db`] при отрисовке.
    fn sync_audio_to_ui(&mut self) -> bool {
        let (bass, treble) = self.audio.tone_snapshot();
        for state in &mut self.states {
            if state.kind == WindowKind::Main {
                state
                    .renderer
                    .set_tone_from_audio(bass as f64, treble as f64);
            }
        }

        // Асинхронный open() означает, что track_info ещё недоступен сразу.
        // Логируем метаданные, когда путь сменится, и синхронизируем UI
        // (тикер/название/позиция) — sync_track_ui проверяет изменение пути
        // и не перестраивает лишний раз, поэтому безопасно вызвать каждые 250 мс.
        let mut changed = false;
        if self.audio.has_track() && !self.playlist.is_empty() {
            let new_path = self.audio.current_path();
            if new_path != self.last_logged_path {
                self.last_logged_path = new_path.clone();
                if let Some(path) = &new_path {
                    let info = self.audio.track_info();
                    log::info!(
                        "Opened: {} ({} kbps, {} Hz, {} ch, {})",
                        path.display(),
                        info.bitrate_kbps,
                        info.sample_rate_hz,
                        info.channels,
                        info.format.to_uppercase(),
                    );
                }
                // Путь сменился — обновляем бегущую строку и метаданные
                // (track_info становится доступным после асинхронного open()).
                self.sync_track_ui();
                changed = true;
            }
        }
        changed
    }
}

fn create_state(
    event_loop: &ActiveEventLoop,
    gpu: &GpuContext,
    kind: WindowKind,
) -> Result<WindowState> {
    let (position, size) = window_layout(kind);
    let attributes = Window::default_attributes()
        .with_title(kind.title())
        .with_inner_size(size)
        .with_position(position)
        .with_resizable(false)
        .with_decorations(false)
        .with_transparent(true) // фон с альфа-каналом: уголки окон прозрачные
        // Без этого флага winit не регистрирует OLE-приёмник, и брошенные на
        // окно файлы молча игнорируются (даже `DroppedFile` не приходит).
        .with_drag_and_drop(true)
        .with_visible(false);
    let window = Arc::new(
        event_loop
            .create_window(attributes)
            .with_context(|| format!("create {} window", kind.title()))?,
    );
    // Отключаем DWM-скругление и рамку: форму окна задаёт альфа-канал
    // фонового спрайта, иначе DWM рисует серую кайму по периметру.
    disable_dwm_frame(&window);
    let assets = asset_root();
    let background = assets.join(kind.background_asset());
    let sprites = assets.join(sprite_dir(kind));
    let renderer = Renderer::new(
        gpu,
        window.clone(),
        kind,
        &background,
        &sprites,
        window.inner_size(),
    )?;
    log::info!("{} ready: {}", kind.title(), background.display());
    // Вычисляем масштаб на основе фактического inner_size
    let dpi = window.scale_factor();
    let mut base = kind.base_size();
    let mut actual_scale = window.inner_size().width as f64 / (base[0] as f64 * dpi);
    if kind == WindowKind::Kassette {
        // Размер кассеты зависит от случайно выбранного скина.
        if let Some(cassette_base) = renderer.kassette_base_size() {
            base = cassette_base;
            let size = PhysicalSize::new(
                (base[0] as f64 * dpi).round().max(1.0) as u32,
                (base[1] as f64 * dpi).round().max(1.0) as u32,
            );
            let _ = window.request_inner_size(size);
        }
        actual_scale = 1.0;
    }
    let mut state = WindowState {
        kind,
        window,
        renderer,
        cursor: PhysicalPosition::new(0.0, 0.0),
        scale: 1.0,
        base_size: base,
        drag: None,
        resize: None,
        resize_hover: None,
        layered: None,
        last_frame: Instant::now(),
    };
    state.scale = actual_scale;
    state.renderer.set_scale(actual_scale);
    // «Нота» на системах без premultiplied alpha выводится слоистым окном:
    // оконный регион тут не поможет — прозрачные окна катушек лежат внутри
    // силуэта. Окно помечается слоистым до первого кадра.
    if state.renderer.is_layered() {
        make_layered_window(&state.window);
    }
    // Форма окна: на системах без premultiplied alpha её нужно задать
    // регионом, иначе прозрачные уголки фона выводятся чёрными. У слоистого
    // окна силуэт задаёт альфа-канал кадра, регион ему не нужен.
    if let Some(spans) = state.renderer.window_shape() {
        apply_window_shape(&state.window, &spans, true);
    }
    Ok(state)
}

/// Точка входа: любая фатальная ошибка показывается окном сообщения.
///
/// Сборка идёт как GUI-приложение (`#![windows_subsystem = "windows"]`), консоли
/// нет: `Error: ...` из `main` уходил бы в никуда, и, например, запуск с флешки
/// без папки `assets` выглядел бы как «двойной клик — ничего не происходит».
fn main() {
    if let Err(error) = run() {
        report_fatal(&error);
    }
}

/// Показывает фатальную ошибку пользователю: лог, stderr и окно сообщения.
fn report_fatal(error: &anyhow::Error) {
    let chain = format!("{error:#}");
    log::error!("fatal: {chain}");
    eprintln!("WINPLAYER: {chain}");
    rfd::MessageDialog::new()
        .set_level(rfd::MessageLevel::Error)
        .set_title("WINPLAYER")
        .set_description(chain)
        .set_buttons(rfd::MessageButtons::Ok)
        .show();
}

/// Перехватывает паники и записывает их в журнал.
///
/// Сборка идёт как GUI-приложение без консоли: стандартное сообщение паники
/// уходит в никуда, и приложение просто исчезает. Свой hook фиксирует место и
/// причину в `winplayer.log`, а затем вызывает стандартный обработчик — он
/// печатает backtrace при `RUST_BACKTRACE=1`.
fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let message = if let Some(text) = info.payload().downcast_ref::<&str>() {
            (*text).to_string()
        } else if let Some(text) = info.payload().downcast_ref::<String>() {
            text.clone()
        } else {
            String::from("неизвестная причина")
        };
        let location = info
            .location()
            .map(|location| {
                format!(
                    "{}:{}:{}",
                    location.file(),
                    location.line(),
                    location.column()
                )
            })
            .unwrap_or_else(|| String::from("неизвестное место"));
        log::error!("PANIC {location}: {message}");
        if std::env::var_os("RUST_BACKTRACE").is_some() {
            log::error!("{}", std::backtrace::Backtrace::force_capture());
        }
        previous(info);
    }));
}

fn run() -> Result<()> {
    // Один экземпляр: проверяем до открытия журнала, чтобы второй запуск не
    // обрезал лог уже работающего плеера. Дескриптор мьютекса живёт до конца
    // `run`, иначе следующий запуск снова посчитает себя первым.
    let instance = match single_instance::acquire() {
        single_instance::Acquire::Primary(guard) => Some(guard),
        single_instance::Acquire::AlreadyRunning => {
            // Логгер ещё не поднят: второй экземпляр только активирует окно
            // первого и сразу завершается.
            single_instance::activate_existing();
            return Ok(());
        }
        single_instance::Acquire::Unavailable => None,
    };

    // Логирование в файл winplayer.log и в консоль.
    use std::io::Write;
    // Пытаемся создать лог рядом с exe, иначе — в temp.
    let log_file = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("winplayer.log")))
        .unwrap_or_else(|| std::env::temp_dir().join("winplayer.log"));

    // Ротация на старте: слишком большой лог уходит в `winplayer.old.log`,
    // текущий начинается заново. Ошибка rename (файл занят, нет прав) не
    // мешает запуску: просто дописываем в существующий файл.
    if let Ok(meta) = std::fs::metadata(&log_file)
        && meta.len() > LOG_MAX_BYTES
    {
        let old = log_file.with_file_name("winplayer.old.log");
        let _ = std::fs::rename(&log_file, &old);
    }

    // Пробуем создать логгер, пишущий и в файл, и в stdout. Append —
    // чтобы журнал переживал перезапуски (см. `LOG_MAX_BYTES`).
    let log_target = match std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_file)
    {
        Ok(mut file) => {
            let _ = writeln!(file, "=== winplayer started ===");
            let _ = writeln!(file, "Log file: {}", log_file.display());
            env_logger::Target::Pipe(Box::new(file))
        }
        Err(e) => {
            eprintln!("Cannot create log file {log_file:?}: {e}, logging to stdout only");
            env_logger::Target::Stdout
        }
    };

    env_logger::Builder::from_env(
        // `winplayer` — имя бинаря (модуль `crates/wp-app/src/main.rs`):
        // без него сообщения самого приложения (корень ассетов, фатальные
        // ошибки) отсекались бы фильтром `wp*` и лог оставался пустым.
        env_logger::Env::default()
            .default_filter_or("wp=info,wp_ui=debug,wp_app=info,winplayer=info"),
    )
    .target(log_target)
    .init();

    // Паники должны попадать в файл: консоли у GUI-сборки нет.
    install_panic_hook();

    log::info!("=== winplayer started ===");
    log::info!("Log file: {}", log_file.display());
    if instance.is_none() {
        log::warn!("single instance: проверка недоступна, продолжаю запуск");
    }

    // Event loop с пользовательскими событиями: диалоги выбора файлов работают
    // в фоновом потоке и возвращают результат через AppEvent, не блокируя
    // отрисовку и закрытие окон.
    let event_loop = EventLoop::<AppEvent>::with_user_event()
        .build()
        .context("create event loop")?;
    event_loop.set_control_flow(ControlFlow::Wait);
    let proxy = event_loop.create_proxy();

    // Единый GPU-контекст для всех окон: Instance, Adapter, Device, Queue
    // создаются один раз, чтобы не дублировать дорогую инициализацию WGPU.
    let gpu = {
        // `WP_BACKEND=vulkan|dx12|gl` — отладочный выбор бэкенда: на разных
        // драйверах поверхность окна рекламирует разные режимы композитинга
        // (см. `Renderer::new`), и без принудительного выбора это не проверить.
        let mut instance_descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        if let Ok(value) = std::env::var("WP_BACKEND") {
            instance_descriptor.backends = match value.trim().to_ascii_lowercase().as_str() {
                "vulkan" | "vk" => wgpu::Backends::VULKAN,
                "dx12" | "d3d12" => wgpu::Backends::DX12,
                "gl" | "gles" | "opengl" => wgpu::Backends::GL,
                _ => wgpu::Backends::all(),
            };
            log::info!(
                "instance backends forced to {:?}",
                instance_descriptor.backends
            );
        }
        let instance = wgpu::Instance::new(instance_descriptor);
        // compatible_surface: None — адаптер общий для всех окон,
        // поверхность для каждого окна создаётся отдельно в Renderer::new.
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: None,
            force_fallback_adapter: false,
            apply_limit_buckets: false,
        }))
        .or_else(|error| {
            // На чужой машине аппаратного DX12/Vulkan может не оказаться
            // (старый ноутбук, отсутствующий драйвер). Тогда работаем на
            // программном адаптере WARP: плеер рисует всего три небольших окна,
            // и софтверный растеризатор вполне успевает.
            log::warn!("hardware adapter unavailable ({error}), trying software adapter");
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::LowPower,
                compatible_surface: None,
                force_fallback_adapter: true,
                apply_limit_buckets: false,
            }))
        })
        .context("request wgpu adapter")?;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("WINPLAYER device"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::default(),
            memory_hints: wgpu::MemoryHints::Performance,
            trace: wgpu::Trace::Off,
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
        }))
        .context("request wgpu device")?;
        let info = adapter.get_info();
        log::info!(
            "GPU context ready: adapter={:?} backend={:?} device_type={:?}",
            info.name,
            info.backend,
            info.device_type
        );
        GpuContext {
            instance,
            adapter,
            device,
            queue,
        }
    };

    let startup_paths: Vec<PathBuf> = std::env::args_os()
        .skip(1)
        .map(PathBuf::from)
        .filter(|path| path.exists())
        .collect();
    let mut app = App::new(startup_paths, gpu, proxy);
    event_loop.run_app(&mut app).context("run event loop")?;
    Ok(())
}
