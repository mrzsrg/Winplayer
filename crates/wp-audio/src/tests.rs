use super::*;

/// Общее состояние обязано быть `Send + Sync` без ручных `unsafe impl`:
/// его делят UI-поток и аудиопоток, а `OutputStream` живёт только
/// внутри `AudioPlayer` в аудиопотоке.
#[test]
fn shared_state_is_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<AudioState>();
    assert_send_sync::<AudioReader>();
}

#[test]
fn media_extensions_are_lowercase_and_unique() {
    let mut seen = std::collections::HashSet::new();
    for extension in MEDIA_EXTENSIONS {
        assert_eq!(*extension, extension.to_ascii_lowercase());
        assert!(seen.insert(*extension), "duplicate extension: {extension}");
    }
}

#[test]
fn direct_containers_are_declared_media() {
    // Любой контейнер, который открывается напрямую, обязан быть в общем
    // списке: иначе файл отфильтруется ещё до диалога/плейлиста.
    for extension in MEDIA_EXTENSIONS {
        if is_direct_container(extension) {
            assert!(
                MEDIA_EXTENSIONS.contains(extension),
                "{extension} is missing from MEDIA_EXTENSIONS"
            );
        }
    }
}

#[test]
fn unsupported_codecs_stay_out_of_the_playlist() {
    for extension in ["ape", "wv", "m4p"] {
        assert!(
            !MEDIA_EXTENSIONS.contains(&extension),
            "unsupported {extension} must not be offered"
        );
        assert!(!is_direct_container(extension));
    }
}

#[test]
fn lock_ext_recovers_from_poison() {
    let mutex = Arc::new(Mutex::new(7));
    let poisoned = Arc::clone(&mutex);
    let _ = std::panic::catch_unwind(move || {
        let _guard = poisoned.lock_ok();
        panic!("poison this mutex");
    });
    assert!(mutex.is_poisoned());
    assert_eq!(*mutex.lock_ok(), 7);
}

fn entry(name: &str) -> PlaylistEntry {
    PlaylistEntry {
        path: PathBuf::from(name),
        title: Some(name.to_owned()),
        artist: None,
        duration_secs: 1.0,
    }
}

fn playlist(names: &[&str]) -> AudioPlaylist {
    let entries = names.iter().map(|name| entry(name)).collect();
    AudioPlaylist {
        entries,
        current_index: Some(0),
        repeat: RepeatMode::Off,
        shuffle: false,
        rng_state: 1,
    }
}

#[test]
fn automatic_advance_stops_at_the_end_without_repeat() {
    let mut list = playlist(&["a", "b"]);
    assert_eq!(list.current_index(), Some(0));
    assert_eq!(
        list.next_auto().map(|entry| entry.title.clone()),
        Some(Some("b".into()))
    );
    assert_eq!(list.current_index(), Some(1));
    assert!(list.next_auto().is_none());
    // Конец без повтора не сбрасывает текущий трек и не зацикливает.
    assert_eq!(list.current_index(), Some(1));
}

#[test]
fn repeat_all_wraps_automatic_and_manual_navigation() {
    let mut list = playlist(&["a", "b"]);
    list.set_repeat(RepeatMode::All);
    assert_eq!(
        list.next_auto().map(|entry| entry.title.clone()),
        Some(Some("b".into()))
    );
    assert_eq!(
        list.next_auto().map(|entry| entry.title.clone()),
        Some(Some("a".into()))
    );

    list.select(0);
    assert!(list.prev_manual().is_some());
    assert_eq!(list.current_index(), Some(1));
}

#[test]
fn manual_next_without_repeat_stops_at_the_end() {
    let mut list = playlist(&["a", "b"]);
    assert!(list.next_manual().is_some());
    assert!(list.next_manual().is_none());
    assert_eq!(list.current_index(), Some(1));
}

#[test]
fn shuffle_never_repeats_the_current_track() {
    let mut list = playlist(&["a", "b", "c"]);
    list.set_shuffle(true);
    for _ in 0..64 {
        let before = list.current_index().unwrap();
        list.next_auto().expect("shuffle has a next track");
        assert_ne!(list.current_index(), Some(before));
    }
}

#[test]
fn remove_many_keeps_the_current_track_by_path() {
    let mut list = playlist(&["a", "b", "c"]);
    list.select(2);
    list.remove_many(&[0, 1]);
    assert_eq!(list.len(), 1);
    assert_eq!(
        list.current().map(|entry| entry.path.clone()),
        Some(PathBuf::from("c"))
    );
}

#[test]
fn move_entry_keeps_the_current_track_selected() {
    let mut list = playlist(&["a", "b", "c"]);
    list.select(1);
    assert!(list.move_entry(1, 2));
    assert_eq!(
        list.current().map(|entry| entry.path.clone()),
        Some(PathBuf::from("b"))
    );
    assert_eq!(list.current_index(), Some(2));
}

#[test]
fn append_entries_selects_the_first_track_in_an_empty_list() {
    let mut list = AudioPlaylist::new();
    let indices = list.append_entries(vec![entry("a"), entry("b")]);
    assert_eq!(indices, vec![0, 1]);
    assert_eq!(list.current_index(), Some(0));
    // Повторная вставка не переключает текущий трек.
    let indices = list.append_entries(vec![entry("c")]);
    assert_eq!(indices, vec![2]);
    assert_eq!(list.current_index(), Some(0));
}
