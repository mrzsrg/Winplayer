//! Рендерер окна: wgpu-конвейеры, спрайты, текст и кадры видео.

use super::*;

mod audio;
mod construct;
mod kassette;
mod layout;
mod nota;
mod paint;
mod playlist;
mod pointer;
mod power;
mod text;
mod video;
mod vinyl;
mod window;

/// Пояснение в видеополе, когда кадр показать нельзя.
///
/// Сейчас используется для файлов, которые Media Foundation не может
/// декодировать без системного кодека (HEVC/H.265): вместо пустого поля
/// показывается заголовок и подсказка, что установить.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VideoNotice {
    /// Что произошло.
    pub title: String,
    /// Что сделать пользователю.
    pub hint: String,
}

pub struct Renderer {
    kind: WindowKind,
    buttons: &'static [ButtonSpec],
    pressed_button: Option<usize>,
    /// Кнопка под курсором: её «лампочка» (`backlighting_on`) подсвечивается.
    hovered_button: Option<usize>,
    drag: Option<DragTarget>,
    /// Смещение курсора внутри бегунка скролла в момент захвата
    /// (design-единицы): бегунок не «прыгает» под курсор, а тянется за ним.
    scroll_grab: f32,
    playback: PlaybackState,
    surface: Option<wgpu::Surface<'static>>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    /// Вывод кадра через слоистое окно (`UpdateLayeredWindow`): swapchain нет,
    /// кадр рисуется в текстуру и копируется в память. Так «Нота» получает
    /// попиксельную прозрачность на системах без premultiplied alpha.
    layered: Option<LayeredTarget>,
    pipeline: wgpu::RenderPipeline,
    bind_group: wgpu::BindGroup,
    size: PhysicalSize<u32>,
    design_size: [f32; 2],
    /// Поверхность композитится с premultiplied alpha: форму окна задаёт
    /// альфа-канал фона, оконный регион не нужен.
    alpha_premultiplied: bool,
    /// Силуэт окна для систем без premultiplied alpha (см. [`ShapeMask`]).
    shape_mask: Option<ShapeMask>,
    /// Силуэт «Ноты» без катушек: на пустом магнитофоне их нет, и оконный
    /// регион не должен оставлять под ними невидимые «уши» (см.
    /// [`Renderer::set_nota_tracks`]). У остальных окон `None`.
    shape_mask_plain: Option<ShapeMask>,
    sprite_pipeline: wgpu::RenderPipeline,
    sprite_buffer: wgpu::Buffer,
    sprite_sampler: wgpu::Sampler,
    sprites: HashMap<String, SpriteTexture>,
    sprite_draws: Vec<SpriteDraw>,
    sprite_vertices: u32,
    /// Сколько первых `sprite_draws` рисовать ДО полноэкранного фона.
    ///
    /// Это ленты и кадр счётчика «Ноты»: в фоне прорезано окно, и фон должен
    /// лечь поверх них, обрезав по кромке. У остальных окон здесь 0.
    sprite_underlay_draws: usize,
    /// Фоновая сепарация стемов («1-4»/«3-2» на «Ноте»): катушки «кассеты»
    /// замирают на время подготовки, чтобы рендерер не грузил GPU каждый
    /// кадр (см. `set_stem_preparing`).
    stem_preparing: bool,
    display: DisplayState,
    /// В видеополе главного окна сейчас выводится видео: чёрная подложка
    /// `video_window` перекрывает «призраки» ЖК-дисплея, а сегменты, надписи,
    /// индикаторы и бегущая строка, попадающие в [`VIDEO_RECT`], не рисуются.
    video_active: bool,
    /// Кадр видео временно скрыт (пользователь крутит громкость/баланс):
    /// текстура и квад остаются, но не рисуются, а показания ЖК-дисплея
    /// возвращаются на экран.
    video_suppressed: bool,
    /// Пояснение в видеополе вместо кадра (нет декодера HEVC и т.п.).
    video_notice: Option<VideoNotice>,
    /// Текстура текущего кадра видео и её bind group. Пересоздаются только при
    /// смене разрешения; сами пиксели обновляются `write_texture`.
    video_texture: Option<wgpu::Texture>,
    video_bind_group: Option<wgpu::BindGroup>,
    /// Квад кадра (6 вершин, letterbox внутри [`VIDEO_RECT`]).
    video_buffer: wgpu::Buffer,
    video_vertices: u32,
    /// Номер последнего загруженного кадра: одинаковые кадры не переливаются.
    video_seq: u64,
    /// Размер текстуры, под который создан `video_bind_group`.
    video_dims: (u32, u32),
    ticker_pipeline: wgpu::RenderPipeline,
    ticker_buffer: wgpu::Buffer,
    ticker_vertices: u32,
    ticker: Option<Ticker>,

    // Текстовый слой (TTF) поверх спрайтов.
    font: Option<Font>,
    italic_font: Option<Font>,
    text_pipeline: wgpu::RenderPipeline,
    text_buffer: wgpu::Buffer,
    text_vertices: u32,
    text_layout: wgpu::BindGroupLayout,
    text_layer: TextLayer,
    text_dirty: bool,
    /// Текстовый квад выведен в натуральном масштабе ([`Renderer::resize_live`])
    /// и ждёт пересборки текста под новый размер окна.
    text_quad_natural: bool,
    /// Геометрия, под которую растеризован текст окна со списком. Нужна,
    /// чтобы при перетаскивании нижней грани дорисовывать только изменившуюся
    /// часть списка, а не перерисовывать все надписи (`None` — слой ещё не
    /// растеризован или окно без списка).
    text_list_layout: Option<ListTextLayout>,

    // Плейлист.
    playlist_rows: Vec<PlaylistRow>,
    playlist_scroll: usize,
    playlist_selected: Vec<usize>,
    playlist_current: Option<usize>,
    playlist_total_secs: f64,
    /// Длительность текущего трека (для панели времени плейлиста).
    playlist_current_secs: f64,
    /// Статус фонового поиска папок в окне библиотеки.
    library_status: String,
    library_scanning: bool,
    /// Полный путь папки, выбранной кликом в библиотеке. Пока он задан,
    /// нижняя панель показывает его вместо общей подсказки.
    library_detail: Option<String>,
    row_activation: Option<usize>,
    /// Куда будет вставлена перетаскиваемая строка (для подсветки).
    playlist_drop: Option<usize>,
    /// Готовое перемещение строки: (откуда, куда). Забирает приложение.
    row_move: Option<(usize, usize)>,
    seek_dirty: bool,
    /// Включён ли случайный порядок воспроизведения (кнопка RANDOM).
    shuffle: bool,
    /// Открыт ли плейлист и включён ли кассетный режим: по этим флагам
    /// подсвечиваются кнопки PLAYLIST и KASSETTE главного окна.
    playlist_visible: bool,
    kassette_mode: bool,
    /// Скины кассет и текущее состояние минималистичного окна.
    kassette: Option<KassetteState>,
    /// Состояние окна «Нота-202» (катушки, питание, скорость).
    nota: Option<NotaState>,
    /// Регулятор «Ноты», который сейчас тянут левой клавишей.
    nota_grab: Option<NotaKnobGrab>,
    /// Состояние окна «винил» (вращение пластинки, тонарм, питание).
    vinyl: Option<VinylState>,
    /// Бегунок громкости «винила», который сейчас тянут левой клавишей.
    vinyl_volume_drag: bool,
    /// Ручка строуба «винила», которую сейчас тянут левой клавишей.
    vinyl_pitch_grab: Option<VinylPitchGrab>,
    /// Состояние питания главного окна и таймер текущего перехода.
    power: PowerState,
    power_t: f32,
    /// Показание стрелок в момент выключения: прибор «замирает» плавно,
    /// а не обрывает движение мгновенно.
    power_vu: f32,
    /// Кэш видимости ЖК-дисплея: по его смене пересобирается текстовый слой.
    power_lcd_on: bool,
    /// Накопленное время мигания двоеточий ЖК-дисплея, секунды. Сбрасывается
    /// при включении прибора, чтобы двоеточия вспыхнули сразу.
    lcd_blink_t: f32,
}

impl Renderer {}
