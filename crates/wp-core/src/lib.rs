/// Захват мьютекса, устойчивый к отравлению.
///
/// Паника одного потока (например, декодера) не должна ронять UI: данные,
/// защищённые таким мьютексом (скаляры, слоты, очереди, кэши), как правило
/// остаются согласованными и после `into_inner`. Поэтому общий код крейтов
/// вместо `.lock().unwrap()` использует этот метод.
pub trait LockExt<T> {
    fn lock_ok(&self) -> std::sync::MutexGuard<'_, T>;
}

impl<T> LockExt<T> for std::sync::Mutex<T> {
    fn lock_ok(&self) -> std::sync::MutexGuard<'_, T> {
        self.lock().unwrap_or_else(|error| error.into_inner())
    }
}

pub const DESIGN_SCALE: f32 = 4.0;

/// Сколько строк плейлиста помещается в окне.
pub const PL_VISIBLE_ROWS: usize = 14;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowKind {
    Main,
    Playlist,
    Kassette,
    /// Катушечный магнитофон «Нота-203 стерео» — второй вид мини-режима.
    /// Открывается правым кликом по пластинке «винила», возврат — правым
    /// кликом по логотипу «НОТА».
    Nota,
    /// Проигрыватель виниловых дисков — третий вид мини-режима: цепочка
    /// «кассета → винил → нота». Открывается правым кликом по кассете,
    /// переход дальше — правым кликом по опорному диску.
    Vinyl,
    /// Второе окно «винила» — DJ-пластинка рядом с основным проигрывателем:
    /// транспорт и синхронизация общие, ручное вращение даёт эффект «вжух»
    /// поверх трека, не сбивая его позицию.
    VinylDj,
    /// Библиотека папок с аудиофайлами. Использует раскладку и спрайты
    /// плейлиста, но со своим фоном и списком каталогов.
    Library,
}

impl WindowKind {
    /// Окна со списком строк и общей прокруткой (плейлист и библиотека).
    pub const fn is_list(self) -> bool {
        matches!(self, Self::Playlist | Self::Library)
    }

    pub const fn base_size(self) -> [f32; 2] {
        match self {
            Self::Main => [751.75, 297.25],
            // 2590×2981 (полотно PSD playlist.psd) / DESIGN_SCALE.
            Self::Playlist | Self::Library => [647.5, 745.25],
            // У кассеты размер зависит от выбранного спрайта (canvas / 4).
            // Это значение — запасное, приложение уточняет его из рендерера.
            Self::Kassette => [376.0, 252.0],
            // Полотно PSD «Нота-203» 2564×2656 / 5.
            Self::Nota => [512.8, 531.2],
            // Полотно PSD «винила» 2338×1940 / DESIGN_SCALE.
            Self::Vinyl | Self::VinylDj => [584.5, 485.0],
        }
    }

    pub const fn title(self) -> &'static str {
        match self {
            Self::Main => "WINPLAYER",
            Self::Playlist => "WINPLAYER PLAYLIST",
            Self::Kassette => "WINPLAYER CASSETTE",
            Self::Nota => "WINPLAYER NOTA-203",
            Self::Vinyl => "WINPLAYER VINYL",
            Self::VinylDj => "WINPLAYER VINYL DJ",
            Self::Library => "WINPLAYER LIBRARY",
        }
    }

    pub const fn background_asset(self) -> &'static str {
        match self {
            Self::Main => "assets/sprites/main_window/main_background.png",
            Self::Playlist => "assets/sprites/playlist/playlist_background.png",
            // Библиотека использует ту же сетку, что и плейлист, но без
            // запечённого заголовка и подписей кнопок.
            Self::Library => "assets/sprites/library/library_background.png",
            // У кассеты нет единого фона: оболочка рисуется спрайтом,
            // чтобы колёса могли быть под ней.
            Self::Kassette => "",
            // Корпус «Ноты» запечён в PNG, динамические узлы — спрайты.
            Self::Nota => "assets/sprites/nota_203/nota_background.png",
            // Панель «винила» — слой `vinyl_background` PSD, динамические узлы — спрайты.
            Self::Vinyl => "assets/sprites/vinyl_record_player/vinyl_background.png",
            // DJ-вертушка — отдельный экспорт из `vinyl_dj_player.psd`.
            Self::VinylDj => "assets/sprites/vinyl_dj_player/vinyl_background.png",
        }
    }

    pub const fn design_size(self) -> [f32; 2] {
        match self {
            Self::Main => [3007.0, 1189.0],
            // Совпадает с полотном playlist.psd и playlist_background.png.
            Self::Playlist | Self::Library => [2590.0, 2981.0],
            // Уточняется из выбранного спрайта кассеты.
            Self::Kassette => [1504.0, 1008.0],
            // Непрозрачная часть полотна nota.psd после обрезки полей.
            Self::Nota => [2564.0, 2656.0],
            // Полотно PSD vinyl_record_player.psd целиком.
            Self::Vinyl | Self::VinylDj => [2338.0, 1940.0],
        }
    }
}
