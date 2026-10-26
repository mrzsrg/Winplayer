pub const DESIGN_SCALE: f32 = 4.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowKind {
    Main,
    Equalizer,
    Playlist,
}

impl WindowKind {
    pub const fn base_size(self) -> [f32; 2] {
        match self {
            Self::Main => [752.0, 325.0],
            Self::Equalizer => [746.75, 245.75],
            Self::Playlist => [649.0, 747.5],
        }
    }

    pub const fn title(self) -> &'static str {
        match self {
            Self::Main => "WINPLAYER",
            Self::Equalizer => "WINPLAYER EQUALIZER",
            Self::Playlist => "WINPLAYER PLAYLIST",
        }
    }

    pub const fn background_asset(self) -> &'static str {
        match self {
            Self::Main => "assets/build/backgrounds/main_sliders_clean.png",
            Self::Equalizer => "assets/build/backgrounds/equalizer.png",
            Self::Playlist => "assets/build/backgrounds/playlist_scroll_clean.png",
        }
    }

    pub const fn design_size(self) -> [f32; 2] {
        match self {
            Self::Main => [3008.0, 1300.0],
            Self::Equalizer => [2987.0, 983.0],
            Self::Playlist => [2596.0, 2990.0],
        }
    }
}
