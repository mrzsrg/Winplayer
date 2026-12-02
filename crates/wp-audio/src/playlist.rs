//! Плейлист и режимы повтора.

use super::*;

/// Режим повтора, как у кнопки REPEAT.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RepeatMode {
    Off,
    All,
    One,
}

impl RepeatMode {
    /// Следующий режим по клику: выкл → весь список → один трек → выкл.
    pub fn cycle(self) -> Self {
        match self {
            Self::Off => Self::All,
            Self::All => Self::One,
            Self::One => Self::Off,
        }
    }

    pub fn is_on(self) -> bool {
        !matches!(self, Self::Off)
    }
}

/// Запись трека в плейлисте.
#[derive(Clone, Debug)]
pub struct PlaylistEntry {
    pub path: PathBuf,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub duration_secs: f64,
}

impl PlaylistEntry {
    /// Читает запись плейлиста из файла: теги и длительность через lofty.
    ///
    /// Публичная, чтобы тяжёлое чтение метаданных можно было выполнять в
    /// фоновом потоке: цикл событий получает уже готовые записи и только
    /// вставляет их в список.
    pub fn from_path(path: &Path) -> Result<Self> {
        // Файл должен открываться: без этого в плейлист его класть незачем.
        let mut file = std::fs::File::open(path).with_context(|| format!("open {path:?}"))?;
        let fallback_title = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .map(|stem| stem.to_string());
        // Теги — необязательны. У видео без звуковой дорожки lofty
        // возвращает ошибку («no audio tracks»), хотя файл нормально
        // играет картинкой: такой трек должен попасть в плейлист с именем
        // из имени файла. Длительность подставит слой воспроизведения при
        // открытии (у видео — из Media Foundation).
        let Ok(tagged_file) = lofty::read_from(&mut file, true) else {
            return Ok(Self {
                path: path.to_path_buf(),
                title: fallback_title,
                artist: None,
                duration_secs: 0.0,
            });
        };
        let properties = tagged_file.properties();
        let tags = tagged_file.tags();
        let first_tag = tags.first();
        Ok(Self {
            path: path.to_path_buf(),
            title: first_tag
                .and_then(|tag| tag.title())
                .map(|value| value.to_string())
                .or(fallback_title),
            artist: first_tag
                .and_then(|tag| tag.artist())
                .map(|value| value.to_string()),
            duration_secs: properties.duration().as_secs_f64(),
        })
    }

    /// `Исполнитель - Название`, иначе название, иначе имя файла.
    pub fn display_title(&self) -> String {
        match (&self.artist, &self.title) {
            (Some(artist), Some(title)) if !artist.is_empty() && !title.is_empty() => {
                format!("{artist} - {title}")
            }
            (_, Some(title)) if !title.is_empty() => title.clone(),
            _ => self
                .path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or("unknown")
                .to_string(),
        }
    }
}

/// Плейлист аудиотреков.
#[derive(Clone, Debug)]
pub struct AudioPlaylist {
    pub(crate) entries: Vec<PlaylistEntry>,
    pub(crate) current_index: Option<usize>,
    pub(crate) repeat: RepeatMode,
    pub(crate) shuffle: bool,
    pub(crate) rng_state: u64,
}

impl Default for AudioPlaylist {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioPlaylist {
    /// Создаёт пустой плейлист.
    pub fn new() -> Self {
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|value| value.as_nanos() as u64)
            .unwrap_or(0x9e37_79b9_7f4a_7c15);
        Self {
            entries: Vec::new(),
            current_index: None,
            repeat: RepeatMode::Off,
            shuffle: false,
            rng_state: seed | 1,
        }
    }

    /// Количество треков.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Пуст ли плейлист.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Все треки.
    pub fn entries(&self) -> &[PlaylistEntry] {
        &self.entries
    }

    /// Текущий трек.
    pub fn current(&self) -> Option<&PlaylistEntry> {
        self.current_index.and_then(|index| self.entries.get(index))
    }

    /// Индекс текущего трека.
    pub fn current_index(&self) -> Option<usize> {
        self.current_index
    }

    pub fn repeat(&self) -> RepeatMode {
        self.repeat
    }

    pub fn set_repeat(&mut self, repeat: RepeatMode) {
        self.repeat = repeat;
    }

    pub fn shuffle(&self) -> bool {
        self.shuffle
    }

    pub fn set_shuffle(&mut self, shuffle: bool) {
        self.shuffle = shuffle;
    }

    /// Суммарная длительность плейлиста в секундах.
    pub fn total_duration_secs(&self) -> f64 {
        self.entries.iter().map(|entry| entry.duration_secs).sum()
    }

    /// Добавляет трек в плейлист, читая метаданные через lofty.
    /// Возвращает индекс добавленного трека.
    pub fn add(&mut self, path: &Path) -> Result<usize> {
        let entry = PlaylistEntry::from_path(path)?;
        let was_empty = self.entries.is_empty();
        self.entries.push(entry);
        let index = self.entries.len() - 1;
        if was_empty {
            self.current_index = Some(index);
        }
        Ok(index)
    }

    /// Добавляет несколько файлов; возвращает индексы успешно добавленных.
    pub fn add_many(&mut self, paths: &[PathBuf]) -> Vec<usize> {
        let mut indices = Vec::new();
        for path in paths {
            match self.add(path) {
                Ok(index) => indices.push(index),
                Err(error) => log::warn!("Skipping {}: {error:#}", path.display()),
            }
        }
        indices
    }

    /// Добавляет готовые записи, метаданные которых уже прочитаны (например,
    /// в фоновом потоке). Возвращает индексы новых треков.
    pub fn append_entries(&mut self, entries: Vec<PlaylistEntry>) -> Vec<usize> {
        let mut indices = Vec::with_capacity(entries.len());
        for entry in entries {
            let was_empty = self.entries.is_empty();
            self.entries.push(entry);
            let index = self.entries.len() - 1;
            indices.push(index);
            if was_empty {
                self.current_index = Some(index);
            }
        }
        indices
    }

    /// Удаляет трек по индексу.
    pub fn remove(&mut self, index: usize) -> Option<PlaylistEntry> {
        if index >= self.entries.len() {
            return None;
        }
        let removed = self.entries.remove(index);
        match self.current_index {
            Some(current) if current == index => {
                self.current_index = if self.entries.is_empty() {
                    None
                } else {
                    Some(current.min(self.entries.len() - 1))
                };
            }
            Some(current) if current > index => {
                self.current_index = Some(current - 1);
            }
            _ => {}
        }
        Some(removed)
    }

    /// Перемещает трек внутри плейлиста (drag & drop).
    /// Возвращает `false`, если индексы некорректны или перемещение не требуется.
    pub fn move_entry(&mut self, from: usize, to: usize) -> bool {
        if from >= self.entries.len() || to >= self.entries.len() || from == to {
            return false;
        }
        let current_path = self.current().map(|entry| entry.path.clone());
        let entry = self.entries.remove(from);
        self.entries.insert(to, entry);
        self.current_index =
            current_path.and_then(|path| self.entries.iter().position(|entry| entry.path == path));
        true
    }

    /// Удаляет несколько треков; текущий трек отслеживается по пути.
    pub fn remove_many(&mut self, indices: &[usize]) {
        let current_path = self.current().map(|entry| entry.path.clone());
        let mut indices = indices.to_vec();
        indices.sort_unstable();
        indices.dedup();
        for index in indices.into_iter().rev() {
            if index < self.entries.len() {
                self.entries.remove(index);
            }
        }
        self.current_index =
            current_path.and_then(|path| self.entries.iter().position(|entry| entry.path == path));
        if self.entries.is_empty() {
            self.current_index = None;
        }
    }

    /// Выбирает трек по индексу.
    pub fn select(&mut self, index: usize) -> bool {
        if index < self.entries.len() {
            self.current_index = Some(index);
            true
        } else {
            false
        }
    }

    fn random_index(&mut self, exclude: Option<usize>) -> Option<usize> {
        if self.entries.is_empty() {
            return None;
        }
        if self.entries.len() == 1 {
            return Some(0);
        }
        for _ in 0..32 {
            self.rng_state ^= self.rng_state << 13;
            self.rng_state ^= self.rng_state >> 7;
            self.rng_state ^= self.rng_state << 17;
            let index = (self.rng_state % self.entries.len() as u64) as usize;
            if Some(index) != exclude {
                return Some(index);
            }
        }
        Some((exclude.unwrap_or(0) + 1) % self.entries.len())
    }

    /// Следующий трек при автоматическом переходе (учитывает repeat/shuffle).
    pub fn next_auto(&mut self) -> Option<&PlaylistEntry> {
        if self.entries.is_empty() {
            return None;
        }
        let current = self.current_index.unwrap_or(0);
        let next = if self.shuffle {
            self.random_index(Some(current))?
        } else if current + 1 < self.entries.len() {
            current + 1
        } else {
            match self.repeat {
                RepeatMode::All | RepeatMode::One => 0,
                RepeatMode::Off => return None,
            }
        };
        self.current_index = Some(next);
        self.entries.get(next)
    }

    /// Следующий трек по кнопке Next (ручной переход всегда идёт вперёд).
    pub fn next_manual(&mut self) -> Option<&PlaylistEntry> {
        if self.entries.is_empty() {
            return None;
        }
        let current = self.current_index.unwrap_or(0);
        let next = if self.shuffle {
            self.random_index(Some(current))?
        } else if current + 1 < self.entries.len() {
            current + 1
        } else if self.repeat.is_on() {
            0
        } else {
            return None;
        };
        self.current_index = Some(next);
        self.entries.get(next)
    }

    /// Предыдущий трек по кнопке Prev.
    pub fn prev_manual(&mut self) -> Option<&PlaylistEntry> {
        if self.entries.is_empty() {
            return None;
        }
        let current = self.current_index.unwrap_or(0);
        let prev = if self.shuffle {
            self.random_index(Some(current))?
        } else if current > 0 {
            current - 1
        } else if self.repeat.is_on() {
            self.entries.len() - 1
        } else {
            return None;
        };
        self.current_index = Some(prev);
        self.entries.get(prev)
    }

    /// Очищает плейлист.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.current_index = None;
    }
}
