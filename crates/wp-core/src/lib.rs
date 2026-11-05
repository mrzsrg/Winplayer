pub const DESIGN_SCALE: f32 = 4.0;

/// Сколько строк плейлиста помещается в окне.
pub const PL_VISIBLE_ROWS: usize = 14;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowKind {
    Main,
    Playlist,
    Kassette,
}

impl WindowKind {
    pub const fn base_size(self) -> [f32; 2] {
        match self {
            Self::Main => [751.75, 297.5],
            // 2590×2981 (полотно PSD playlist.psd) / DESIGN_SCALE.
            Self::Playlist => [647.5, 745.25],
            // У кассеты размер зависит от выбранного спрайта (canvas / 4).
            // Это значение — запасное, приложение уточняет его из рендерера.
            Self::Kassette => [376.0, 252.0],
        }
    }

    pub const fn title(self) -> &'static str {
        match self {
            Self::Main => "WINPLAYER",
            Self::Playlist => "WINPLAYER PLAYLIST",
            Self::Kassette => "WINPLAYER CASSETTE",
        }
    }

    pub const fn background_asset(self) -> &'static str {
        match self {
            Self::Main => "assets/sprites/main_window/main_background.png",
            Self::Playlist => "assets/sprites/playlist/playlist_background.png",
            // У кассеты нет единого фона: оболочка рисуется спрайтом,
            // чтобы колёса могли быть под ней.
            Self::Kassette => "",
        }
    }

    pub const fn design_size(self) -> [f32; 2] {
        match self {
            Self::Main => [3007.0, 1190.0],
            // Совпадает с полотном playlist.psd и playlist_background.png.
            Self::Playlist => [2590.0, 2981.0],
            // Уточняется из выбранного спрайта кассеты.
            Self::Kassette => [1504.0, 1008.0],
        }
    }
}
