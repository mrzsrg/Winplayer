//! Аудиопоток: канал команд, драйвер и обработчик.

use super::*;

/// Команды для отдельного аудиопотока. Все изменяющие операции
/// (open, play, pause, stop, seek, тембр) отправляются через канал,
/// чтобы не блокировать UI‑поток. Состояние чтения (позиция, спектр,
/// VU‑метры, метаданные) доступно через `AudioDriver::state()`.
#[derive(Debug)]
pub enum AudioCmd {
    /// Открыть файл (асинхронно, не блокирует UI).
    Open(PathBuf),
    /// Открыть видео без аудиодорожки как тишину длительности видео.
    OpenSilence { path: PathBuf, duration_secs: f64 },
    /// Начать/продолжить воспроизведение.
    Play,
    /// Пауза.
    Pause,
    /// Остановить и сбросить позицию.
    Stop,
    /// Полностью выгрузить текущий трек.
    Unload,
    /// Перезапустить текущий трек с начала.
    Restart,
    /// Перемотать на `secs` секунд.
    SeekSecs(f64),
    /// Проиграть короткий эффект (Nota). `looped` — перемотка.
    Effect { path: PathBuf, looped: bool },
    /// Убрать все эффекты.
    ClearEffects,
    /// Убрать только зацикленные эффекты (перемотку).
    ClearLoopedEffects,
    /// Установить громкость (0.0..1.0).
    SetVolume(f32),
    /// Установить темп протяжки (1.0 — обычная скорость, 0.5 — 9,53 см/с).
    SetSpeed(f32),
    /// Установить баланс (-1.0..=1.0).
    SetBalance(f32),
    /// Установить усиление баса в дБ.
    SetBass(f32),
    /// Установить усиление высоких в дБ.
    SetTreble(f32),
    /// Установить обе ручки тембра одной командой.
    SetTone(f32, f32),
    /// Сбросить тембр в нейтраль (0 дБ).
    ToneResetFlat,
    /// Выбрать режим стемов (микс/только вокал/только инструментал).
    /// Для вокала/инструментала при отсутствии кэша запускается фоновая
    /// подготовка, а воспроизведение до её конца идёт миксов.
    SetStemMode(StemMode),
    /// Отменить активную задачу разделения (выход из режима «Ноты»).
    CancelStemJob,
    /// Сохранить обработанные стемы текущего трека (вокал и инструментал)
    /// в папку `dir` (обычно «Загрузки»). Если разделение ещё не готово,
    /// задача запускается/продолжается, а файлы сохраняются автоматически
    /// по её окончании.
    ExportStems { dir: PathBuf },
    /// Заморозить/разморозить вывод на время скретча «винила» (запасной путь
    /// без декодированного буфера): поток вывода встаёт на паузу, транспорт
    /// остаётся играющим, чтобы отпускание продолжило трек с той же позиции.
    SetScratchFreeze(bool),
    /// Взять пластинку рукой: запустить голос скретча с `position` и
    /// скоростью `rate`, поставив основной вывод на паузу.
    ScratchBegin { position: f64, rate: f32 },
    /// Скорость руки во время скретча (секунд трека за секунду, знак —
    /// направление): уходит в голос каждый кадр.
    ScratchSetRate(f32),
    /// Отпустить пластинку: снять голос (короткое затухание), при `seek`
    /// перевести основной вывод на позицию (с «склейкой», если голос рядом)
    /// и возобновить воспроизведение.
    ScratchEnd { position: f64, seek: bool },
    /// Взять DJ-пластинку рукой: запустить отдельный голос скретча с
    /// позиции `position` текущего трека и скоростью `rate`, не трогая
    /// основной вывод.
    DjScratchStart { position: f64, rate: f32 },
    /// Скорость руки DJ-пластинки для её голоса скретча.
    DjScratchSetRate(f32),
    /// Отпустить DJ-пластинку: её голос коротко затухает.
    DjScratchEnd,
    /// Начать запись с микрофона в папку `dir`.
    StartRecording { dir: PathBuf },
    /// Остановить запись и сохранить файл.
    StopRecording,
    /// Завершить аудиопоток (graceful shutdown).
    Shutdown,
}

/// Аудиодрайвер с вынесенным в отдельный поток `AudioPlayer`.
///
/// UI‑поток читает состояние через `state()` (`Arc<AudioState>`) и отправляет
/// изменяющие команды через канал `cmd_tx`. Это предотвращает блокировку
/// UI на время загрузки файла, перемотки и других тяжёлых операций.
pub struct AudioDriver {
    /// Читатель общего состояния — без устройства и без `!Send` полей.
    reader: AudioReader,
    /// Канал команд к аудиопотоку.
    cmd_tx: mpsc::Sender<AudioCmd>,
    /// Хэндл потока (хранится для жизни потока до Drop).
    thread: Option<JoinHandle<()>>,
}

impl AudioDriver {
    /// Создаёт драйвер и запускает аудиопоток.
    ///
    /// Общее состояние создаётся до потока, а плеер с устройством — уже
    /// внутри него: `OutputStream` не `Send`. Поэтому UI сразу получает
    /// читателя состояния и запуск не может зависнуть в ожидании
    /// инициализации. Если поток не удалось создать, драйвер продолжает
    /// работать как «тихий»: состояние читается, команды игнорируются,
    /// приложение открывается и без звука.
    pub fn new() -> Self {
        let state = Arc::new(AudioState::new());
        let reader = AudioReader {
            state: Arc::clone(&state),
        };
        let (cmd_tx, cmd_rx) = mpsc::channel::<AudioCmd>();

        let thread = thread::Builder::new()
            .name("wp-audio".to_owned())
            .spawn(move || audio_thread(AudioPlayer::from_state(state), cmd_rx))
            .map_err(|error| {
                log::error!(
                    "AudioDriver: cannot spawn audio thread: {error}; continuing without sound"
                );
            })
            .ok();

        Self {
            reader,
            cmd_tx,
            thread,
        }
    }

    /// Отправляет команду в аудиопоток (неблокирующая операция).
    pub fn send(&self, cmd: AudioCmd) {
        if let Err(error) = self.cmd_tx.send(cmd) {
            log::error!("AudioDriver: command channel disconnected: {error}");
        }
    }

    // ─── Методы чтения (делегируются reader) ───

    /// Состояние воспроизведения.
    pub fn state(&self) -> PlaybackState {
        self.reader.state()
    }
    /// Текущая позиция в секундах.
    pub fn position_secs(&self) -> f64 {
        self.reader.position_secs()
    }
    /// Длительность трека в секундах.
    pub fn duration_secs(&self) -> f64 {
        self.reader.duration_secs()
    }
    /// Прогресс воспроизведения (0.0..1.0).
    pub fn progress(&self) -> f32 {
        self.reader.progress()
    }
    /// Текущая громкость (0.0..1.0).
    pub fn volume(&self) -> f64 {
        self.reader.volume()
    }
    /// Текущая громкость DJ-вертушки (0.0..1.0).
    pub fn dj_volume(&self) -> f64 {
        self.reader.dj_volume()
    }
    /// Текущий баланс (-1.0..=1.0).
    pub fn balance(&self) -> f64 {
        self.reader.balance()
    }
    /// Текущие уровни каналов (левый, правый).
    pub fn channel_levels(&self) -> (f64, f64) {
        self.reader.channel_levels()
    }
    /// Есть ли загруженный трек.
    pub fn has_track(&self) -> bool {
        self.reader.has_track()
    }
    /// Последняя попытка открыть трек завершилась ошибкой декодера.
    pub fn open_failed(&self) -> bool {
        self.reader.open_failed()
    }
    /// Путь текущего трека.
    pub fn current_path(&self) -> Option<PathBuf> {
        self.reader.current_path()
    }
    /// Дошёл ли трек до конца (только чтение).
    pub fn finished(&self) -> bool {
        self.reader.finished()
    }
    /// Новый трек ещё открывается.
    pub fn opening(&self) -> bool {
        self.reader.opening()
    }
    /// Метаданные текущего трека.
    pub fn track_info(&self) -> TrackInfo {
        self.reader.track_info()
    }
    /// Сэмплы спектра (последние N, моно, -1.0..1.0).
    pub fn spectrum_samples(&self, max_samples: usize) -> Vec<f32> {
        self.reader.spectrum_samples(max_samples)
    }
    /// VU‑значение (0.0..1.0), максимум по обоим каналам.
    pub fn vu(&self) -> f32 {
        self.reader.vu()
    }
    /// VU‑значения по каналам (левый, правый), 0.0..1.0.
    pub fn vu_channels(&self) -> (f32, f32) {
        self.reader.vu_channels()
    }
    /// Усиление баса в дБ.
    pub fn bass_db(&self) -> f32 {
        self.reader.bass_db()
    }
    /// Усиление высоких в дБ.
    pub fn treble_db(&self) -> f32 {
        self.reader.treble_db()
    }
    /// Быстрый снимок тембра: (bass, treble) в дБ.
    pub fn tone_snapshot(&self) -> (f32, f32) {
        self.reader.tone_snapshot()
    }

    // ─── Методы изменения (через канал) ───

    /// Открывает файл асинхронно (не блокирует UI).
    pub fn open(&self, path: &Path) {
        self.send(AudioCmd::Open(path.to_path_buf()));
    }
    /// Открывает видео без аудиодорожки как тишину нужной длительности.
    pub fn open_silence(&self, path: &Path, duration_secs: f64) {
        self.send(AudioCmd::OpenSilence {
            path: path.to_path_buf(),
            duration_secs,
        });
    }
    /// Начать воспроизведение.
    pub fn play(&self) {
        self.send(AudioCmd::Play);
    }
    /// Пауза.
    pub fn pause(&self) {
        self.send(AudioCmd::Pause);
    }
    /// Остановить.
    pub fn stop(&self) {
        self.send(AudioCmd::Stop);
    }
    /// Полностью выгрузить текущий трек (удалён из плейлиста).
    pub fn unload(&self) {
        self.send(AudioCmd::Unload);
    }
    /// Перезапустить трек.
    pub fn restart(&self) {
        self.send(AudioCmd::Restart);
    }
    /// Перемотка (асинхронно).
    pub fn seek_secs(&self, secs: f64) {
        self.send(AudioCmd::SeekSecs(secs));
    }
    /// Проиграть короткий эффект поверх трека.
    pub fn play_effect(&self, path: &Path, looped: bool) {
        self.send(AudioCmd::Effect {
            path: path.to_path_buf(),
            looped,
        });
    }
    /// Убрать все эффекты.
    pub fn clear_effects(&self) {
        self.send(AudioCmd::ClearEffects);
    }
    /// Убрать только зацикленные эффекты (перемотку).
    pub fn clear_looped_effects(&self) {
        self.send(AudioCmd::ClearLoopedEffects);
    }
    /// Установить громкость (0.0..1.0).
    pub fn set_volume(&self, volume: f64) {
        let volume = volume.clamp(0.0, 1.0) as f32;
        self.reader
            .state
            .volume_bits
            .store(volume.to_bits(), Ordering::Relaxed);
    }
    /// Установить независимую громкость DJ-вертушки (0.0..1.0).
    pub fn set_dj_volume(&self, volume: f64) {
        self.reader.state.set_dj_volume(volume);
    }
    /// Установить баланс (-1.0..=1.0).
    pub fn set_balance(&self, balance: f64) {
        let balance = balance.clamp(-1.0, 1.0) as f32;
        self.reader
            .state
            .balance_bits
            .store(balance.to_bits(), Ordering::Relaxed);
    }
    /// Установить уровни каналов (0.0..=1.0): левый и правый.
    pub fn set_channel_levels(&self, left: f64, right: f64) {
        self.reader.set_channel_levels(left, right);
    }
    /// Установить темп протяжки (1.0 — обычная скорость, 0.5 — 9,53 см/с).
    ///
    /// Команда идёт в аудиопоток: смена темпа переоткрывает трек с
    /// сохранением позиции.
    pub fn set_speed(&self, speed: f32) {
        self.send(AudioCmd::SetSpeed(speed));
    }
    /// Текущий темп протяжки.
    pub fn speed(&self) -> f32 {
        self.reader.speed()
    }

    /// Выбрать режим стемов (микс/только вокал/только инструментал).
    pub fn set_stem_mode(&self, mode: StemMode) {
        self.send(AudioCmd::SetStemMode(mode));
    }

    /// Текущий режим стемов.
    pub fn stem_mode(&self) -> StemMode {
        self.reader.stem_mode()
    }

    /// Готовность стемов текущего трека.
    pub fn stem_status(&self) -> StemStatus {
        self.reader.stem_status()
    }

    /// Прогресс подготовки стемов (0.0..1.0).
    pub fn stem_progress(&self) -> f32 {
        self.reader.stem_progress()
    }

    /// Отменяет активную задачу разделения: выход из режима «Ноты» не должен
    /// оставлять нейросеть грузить GPU ради стемов, которые уже не звучат.
    pub fn cancel_stem_job(&self) {
        self.send(AudioCmd::CancelStemJob);
    }

    /// Сохраняет обработанные стемы текущего трека в `dir` («Загрузки»).
    ///
    /// Если стемы готовы, файлы копируются в фоне; если разделение ещё
    /// идёт или кэша нет, задача запускается и сохранение происходит
    /// автоматически после её завершения. Итог забирается через
    /// [`Self::take_stem_export_result`].
    pub fn export_stems(&self, dir: &Path) {
        self.send(AudioCmd::ExportStems {
            dir: dir.to_path_buf(),
        });
    }

    /// Забрать итог фонового сохранения стемов (один раз).
    pub fn take_stem_export_result(&self) -> Option<StemExportResult> {
        self.reader.take_stem_export_result()
    }

    /// Замораживает/размораживает вывод на время скретча «винила».
    ///
    /// Замершая под рукой пластинка должна молчать, а не крутить один и тот
    /// же кусок позиции повторными seek'ами. Транспорт при этом не встаёт на
    /// паузу: для интерфейса трек продолжает играть, и отпускание пластинки
    /// просто возобновляет вывод с последней позиции скретча.
    pub fn set_scratch_freeze(&self, frozen: bool) {
        self.send(AudioCmd::SetScratchFreeze(frozen));
    }

    /// Готов ли буфер скретча для текущего трека (иначе — путь через seek).
    pub fn scratch_ready(&self) -> bool {
        self.reader.scratch_ready()
    }

    /// Взять пластинку рукой: начало переменного голоса скретча.
    pub fn scratch_begin(&self, position: f64, rate: f32) {
        self.send(AudioCmd::ScratchBegin { position, rate });
    }

    /// Скорость руки во время скретча (обновляется каждый тик).
    pub fn scratch_set_rate(&self, rate: f32) {
        self.send(AudioCmd::ScratchSetRate(rate));
    }

    /// Отпустить пластинку: остановить голос и вернуть трек на позицию.
    pub fn scratch_end(&self, position: f64, seek: bool) {
        self.send(AudioCmd::ScratchEnd { position, seek });
    }
    /// Запустить голос DJ-пластинки с позиции текущего трека (независимо
    /// от основного вывода и его позиции).
    pub fn dj_scratch_start(&self, position: f64, rate: f32) {
        self.send(AudioCmd::DjScratchStart { position, rate });
    }
    /// Обновить скорость руки DJ-пластинки.
    pub fn dj_scratch_set_rate(&self, rate: f32) {
        self.send(AudioCmd::DjScratchSetRate(rate));
    }
    /// Остановить голос DJ-пластинки (короткое затухание).
    pub fn dj_scratch_end(&self) {
        self.send(AudioCmd::DjScratchEnd);
    }
    /// Установить усиление баса в дБ.
    pub fn set_bass(&self, db: f32) {
        self.reader.state.tone_params.set_bass(db);
    }
    /// Установить усиление высоких в дБ.
    pub fn set_treble(&self, db: f32) {
        self.reader.state.tone_params.set_treble(db);
    }
    /// Установить обе ручки тембра одной командой.
    pub fn set_tone(&self, bass_db: f32, treble_db: f32) {
        self.reader.state.tone_params.set_all(bass_db, treble_db);
    }
    /// Сбросить тембр в нейтраль.
    pub fn tone_reset_flat(&self) {
        self.send(AudioCmd::ToneResetFlat);
    }

    /// Включить/выключить СШП и задать глубину регулятора (0..1).
    pub fn set_noise_reduction(&self, on: bool, level: f64) {
        self.reader.set_noise_reduction(on, level);
    }

    /// Состояние СШП: (включена, глубина 0..1).
    pub fn noise_reduction(&self) -> (bool, f32) {
        self.reader.noise_reduction()
    }

    /// Начать запись с микрофона в папку `dir` (асинхронно).
    pub fn start_recording(&self, dir: &Path) {
        self.send(AudioCmd::StartRecording {
            dir: dir.to_path_buf(),
        });
    }

    /// Остановить запись (файл сохранится асинхронно).
    pub fn stop_recording(&self) {
        self.send(AudioCmd::StopRecording);
    }

    /// Идёт ли сейчас запись с микрофона.
    pub fn is_recording(&self) -> bool {
        self.reader.is_recording()
    }

    /// Установить уровни каналов записи (0.0..=1.0): левый и правый.
    pub fn set_record_levels(&self, left: f64, right: f64) {
        self.reader.set_record_levels(left, right);
    }

    /// Текущие уровни каналов записи (левый, правый).
    pub fn record_levels(&self) -> (f64, f64) {
        self.reader.record_levels()
    }

    /// VU записи по каналам (левый, правый), 0.0..1.0.
    pub fn record_vu_channels(&self) -> (f32, f32) {
        self.reader.record_vu_channels()
    }

    /// Забрать итог завершённой записи (один раз).
    pub fn take_recording_result(&self) -> Option<RecordingResult> {
        self.reader.take_recording_result()
    }
}

/// Обрабатывает одну команду в аудиопотоке.
fn handle_cmd(player: &mut AudioPlayer, cmd: AudioCmd) {
    match cmd {
        AudioCmd::Open(path) => match player.open(&path) {
            Ok(info) => log::info!(
                "Opened: {} ({} kbps, {} Hz, {} ch, {})",
                info.display_title(),
                info.bitrate_kbps,
                info.sample_rate_hz,
                info.channels,
                info.format.to_uppercase(),
            ),
            Err(error) => {
                log::error!("Failed to open {}: {error:#}", path.display());
                player.stop();
                player.mark_open_failed(&path);
            }
        },
        AudioCmd::OpenSilence {
            path,
            duration_secs,
        } => match player.open_silence(&path, duration_secs) {
            Ok(info) => log::info!(
                "Opened silent track: {} ({duration_secs:.2}s, no audio stream)",
                info.display_title()
            ),
            Err(error) => {
                log::error!("Failed to open silent track {}: {error:#}", path.display());
                player.stop();
                player.mark_open_failed(&path);
            }
        },
        AudioCmd::Play => player.play(),
        AudioCmd::Pause => player.pause(),
        AudioCmd::Stop => player.stop(),
        AudioCmd::Unload => player.unload(),
        AudioCmd::Restart => player.restart(),
        AudioCmd::SeekSecs(secs) => player.seek_secs(secs),
        AudioCmd::Effect { path, looped } => {
            log::info!(
                "Effect cmd recv: {} (latency {})",
                path.display(),
                super::latency::since_press_ms()
            );
            player.play_effect(&path, looped)
        }
        AudioCmd::ClearEffects => player.clear_effects(),
        AudioCmd::ClearLoopedEffects => player.clear_looped_effects(),
        AudioCmd::SetVolume(v) => player.set_volume(v as f64),
        AudioCmd::SetSpeed(s) => player.set_speed(s),
        AudioCmd::SetBalance(b) => player.set_balance(b as f64),
        AudioCmd::SetBass(db) => player.set_bass(db),
        AudioCmd::SetTreble(db) => player.set_treble(db),
        AudioCmd::SetTone(bass, treble) => player.state.tone_params.set_all(bass, treble),
        AudioCmd::ToneResetFlat => player.tone_reset_flat(),
        AudioCmd::SetStemMode(mode) => player.set_stem_mode(mode),
        AudioCmd::CancelStemJob => player.cancel_stem_job(),
        AudioCmd::ExportStems { dir } => player.export_stems(&dir),
        AudioCmd::SetScratchFreeze(frozen) => player.set_scratch_freeze(frozen),
        AudioCmd::ScratchBegin { position, rate } => player.scratch_begin(position, rate),
        AudioCmd::ScratchSetRate(rate) => player.scratch_set_rate(rate),
        AudioCmd::ScratchEnd { position, seek } => player.scratch_end(position, seek),
        AudioCmd::DjScratchStart { position, rate } => player.dj_scratch_start(position, rate),
        AudioCmd::DjScratchSetRate(rate) => player.dj_scratch_set_rate(rate),
        AudioCmd::DjScratchEnd => player.dj_scratch_end(),
        AudioCmd::StartRecording { dir } => player.start_recording(&dir),
        AudioCmd::StopRecording => player.stop_recording(),
        AudioCmd::Shutdown => {}
    }
}

/// Главный цикл аудиопотока: команды из канала и периодическая проверка
/// окончания трека.
///
/// Паника декодера внутри обработчика не должна завершать поток: иначе канал
/// команд закрывается и UI перестаёт реагировать на кнопки до перезапуска.
fn audio_thread(mut player: AudioPlayer, cmd_rx: mpsc::Receiver<AudioCmd>) {
    loop {
        match cmd_rx.recv_timeout(Duration::from_millis(80)) {
            Ok(AudioCmd::Shutdown) => {
                player.stop();
                player.release_output_stream();
                break;
            }
            Ok(cmd) => {
                let handled = catch_unwind(AssertUnwindSafe(|| handle_cmd(&mut player, cmd)));
                if handled.is_err() {
                    log::error!("Audio thread: command handler panicked, resetting playback");
                    let _ = catch_unwind(AssertUnwindSafe(|| player.stop()));
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                player.check_finished();
                // Запуск/закрытие OBS посреди трека: exclusive-вывод
                // переключается на shared и обратно (см. метод).
                player.sync_output_mode();
                player.poll_recording();
                // Готовая фоновая сепарация: переключаем источник на стемы
                // с сохранением позиции (или фиксируем ошибку и остаёмся на миксе).
                player.poll_stems();
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
}

impl Default for AudioDriver {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for AudioDriver {
    fn drop(&mut self) {
        self.send(AudioCmd::Shutdown);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}
