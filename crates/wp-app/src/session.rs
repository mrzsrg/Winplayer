//! Сохранение сессии: плейлист, позиция и настройки между запусками.
//!
//! Файл лежит рядом с кешем библиотеки — в `%LOCALAPPDATA%\WINPLAYER`.
//! Формат простой (`ключ<TAB>значение`), как у `library.txt`: без внешних
//! зависимостей и с терпимостью к неизвестным/отсутствующим полям. Пути
//! Windows не содержат табов и переводов строк, поэтому формат однозначен.

use super::*;

/// Заголовок файла: версия формата. Строка игнорируется парсером.
const SESSION_HEADER: &str = "winplayer-session\t1";

/// Восстановленное между запусками состояние.
#[derive(Clone, Debug, Default)]
pub(crate) struct Session {
    /// Треки плейлиста в исходном порядке (только пути: метаданные
    /// перечитываются в фоне при восстановлении).
    pub(crate) tracks: Vec<PathBuf>,
    /// Путь текущего трека. Путь, а не индекс: если часть файлов исчезла,
    /// индекс сдвинулся бы, а путь позволяет найти оставшийся трек.
    pub(crate) current: Option<PathBuf>,
    /// Позиция текущего трека в секундах.
    pub(crate) position_secs: f64,
    pub(crate) volume: Option<f64>,
    pub(crate) balance: Option<f64>,
    pub(crate) bass_db: Option<f32>,
    pub(crate) treble_db: Option<f32>,
    pub(crate) repeat: Option<RepeatMode>,
    pub(crate) shuffle: Option<bool>,
    /// Был ли открыт плейлист в прошлый раз.
    pub(crate) playlist_visible: Option<bool>,
}

/// Файл сессии: `%LOCALAPPDATA%\WINPLAYER\session.txt`.
fn session_path() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(base).join("WINPLAYER").join("session.txt"))
}

/// Читает сессию; `None`, если файла ещё нет или он недоступен.
pub(crate) fn load_session() -> Option<Session> {
    let path = session_path()?;
    let text = std::fs::read_to_string(&path).ok()?;
    let session = parse_session(&text);
    log::info!(
        "Session: {} track(s), position {:.1}s from {}",
        session.tracks.len(),
        session.position_secs,
        path.display()
    );
    Some(session)
}

/// Сохраняет сессию атомарно: сначала во временный файл, затем переименование.
///
/// Так обрыв питания/падение посреди записи не оставит половину сессии:
/// старый файл останется целым до успешного `rename`.
pub(crate) fn save_session_file(session: &Session) {
    let Some(path) = session_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let text = format_session(session);
    let temporary = path.with_extension("txt.tmp");
    let result = std::fs::write(&temporary, text).and_then(|()| std::fs::rename(&temporary, &path));
    match result {
        Ok(()) => log::info!("Session saved: {} track(s)", session.tracks.len()),
        Err(error) => {
            let _ = std::fs::remove_file(&temporary);
            log::warn!("Failed to save session {}: {error}", path.display());
        }
    }
}

fn parse_session(text: &str) -> Session {
    let mut session = Session::default();
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('\t') else {
            continue;
        };
        match key {
            "track" if !value.is_empty() => session.tracks.push(PathBuf::from(value)),
            "current" if !value.is_empty() => session.current = Some(PathBuf::from(value)),
            "position" => session.position_secs = value.parse().unwrap_or(0.0),
            "volume" => session.volume = value.parse().ok(),
            "balance" => session.balance = value.parse().ok(),
            "bass" => session.bass_db = value.parse().ok(),
            "treble" => session.treble_db = value.parse().ok(),
            "repeat" => {
                session.repeat = match value {
                    "all" => Some(RepeatMode::All),
                    "one" => Some(RepeatMode::One),
                    "off" => Some(RepeatMode::Off),
                    _ => None,
                };
            }
            "shuffle" => session.shuffle = Some(matches!(value, "1" | "true")),
            "playlist_visible" => {
                session.playlist_visible = Some(matches!(value, "1" | "true"));
            }
            // Заголовок версии и незнакомые поля игнорируются: старые
            // сессии остаются читаемыми после добавления новых ключей.
            _ => {}
        }
    }
    session
}

fn format_session(session: &Session) -> String {
    let mut text = String::new();
    text.push_str(SESSION_HEADER);
    text.push('\n');
    for track in &session.tracks {
        text.push_str("track\t");
        text.push_str(&track.to_string_lossy());
        text.push('\n');
    }
    if let Some(current) = &session.current {
        text.push_str("current\t");
        text.push_str(&current.to_string_lossy());
        text.push('\n');
    }
    text.push_str(&format!("position\t{:.3}\n", session.position_secs));
    if let Some(volume) = session.volume {
        text.push_str(&format!("volume\t{volume:.6}\n"));
    }
    if let Some(balance) = session.balance {
        text.push_str(&format!("balance\t{balance:.6}\n"));
    }
    if let Some(bass_db) = session.bass_db {
        text.push_str(&format!("bass\t{bass_db:.3}\n"));
    }
    if let Some(treble_db) = session.treble_db {
        text.push_str(&format!("treble\t{treble_db:.3}\n"));
    }
    if let Some(repeat) = session.repeat {
        text.push_str("repeat\t");
        text.push_str(match repeat {
            RepeatMode::Off => "off",
            RepeatMode::All => "all",
            RepeatMode::One => "one",
        });
        text.push('\n');
    }
    if let Some(shuffle) = session.shuffle {
        text.push_str("shuffle\t");
        text.push_str(if shuffle { "1" } else { "0" });
        text.push('\n');
    }
    if let Some(visible) = session.playlist_visible {
        text.push_str("playlist_visible\t");
        text.push_str(if visible { "1" } else { "0" });
        text.push('\n');
    }
    text
}

impl App {
    /// Снимает текущее состояние в файл сессии.
    ///
    /// Пропускаем сохранение, пока идёт фоновое добавление: плейлист ещё не
    /// полон, и запись затёрла бы прошлую сессию недоделанной. Так же не
    /// сохраняем, если окна ещё не созданы (ранний выход после ошибки GPU).
    pub(crate) fn save_session(&self) {
        if self.states.is_empty() || self.add_pending > 0 {
            log::info!("Session: skip saving (no windows or background add in progress)");
            return;
        }
        let (bass_db, treble_db) = self.audio.tone_snapshot();
        let session = Session {
            tracks: self
                .playlist
                .entries()
                .iter()
                .map(|entry| entry.path.clone())
                .collect(),
            current: self.playlist.current().map(|entry| entry.path.clone()),
            position_secs: if self.audio.has_track() {
                self.audio.position_secs()
            } else {
                0.0
            },
            volume: Some(self.audio.volume()),
            balance: Some(self.audio.balance()),
            bass_db: Some(bass_db),
            treble_db: Some(treble_db),
            repeat: Some(self.playlist.repeat()),
            shuffle: Some(self.playlist.shuffle()),
            playlist_visible: Some(self.states.iter().any(|state| {
                state.kind == WindowKind::Playlist && state.window.is_visible() == Some(true)
            })),
        };
        save_session_file(&session);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_round_trips_tracks_and_settings() {
        let session = Session {
            tracks: vec![
                PathBuf::from(r"C:\Music\a.mp3"),
                PathBuf::from(r"C:\Music\b.flac"),
            ],
            current: Some(PathBuf::from(r"C:\Music\b.flac")),
            position_secs: 42.5,
            volume: Some(0.7),
            balance: Some(-0.25),
            bass_db: Some(3.0),
            treble_db: Some(-1.5),
            repeat: Some(RepeatMode::All),
            shuffle: Some(true),
            playlist_visible: Some(false),
        };
        let parsed = parse_session(&format_session(&session));
        assert_eq!(parsed.tracks, session.tracks);
        assert_eq!(parsed.current, session.current);
        assert!((parsed.position_secs - 42.5).abs() < 1e-6);
        assert_eq!(parsed.volume, session.volume);
        assert_eq!(parsed.balance, session.balance);
        assert_eq!(parsed.bass_db, session.bass_db);
        assert_eq!(parsed.treble_db, session.treble_db);
        assert_eq!(parsed.repeat, session.repeat);
        assert_eq!(parsed.shuffle, session.shuffle);
        assert_eq!(parsed.playlist_visible, session.playlist_visible);
    }

    #[test]
    fn missing_and_unknown_fields_keep_defaults() {
        let parsed = parse_session("winplayer-session\t1\ntrack\tC:\\a.mp3\nfuture\tvalue\n");
        assert_eq!(parsed.tracks, vec![PathBuf::from(r"C:\a.mp3")]);
        assert_eq!(parsed.current, None);
        assert_eq!(parsed.volume, None);
        assert_eq!(parsed.repeat, None);
    }
}
