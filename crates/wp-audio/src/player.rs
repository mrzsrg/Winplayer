//! Аудиоплеер: открытие треков, вывод, DSP и управление.

use super::*;

/// Порог «склейки» при отпускании пластинки, с (паритет:
/// `SCRATCH_RELEASE_GLUE_SECONDS` в `mobile/nota/src/audio.ts`): если голос
/// скретча остановился рядом с позицией руки, основной трек продолжает с
/// фактической позиции голоса — без лишнего скачка и щелчка.
const SCRATCH_RELEASE_GLUE_SECONDS: f64 = 0.25;

/// Куда поставить основной вывод после отпускания пластинки: если голос
/// скретча остановился рядом с позицией руки, продолжаем с его фактической
/// позиции (без скачка), иначе — честный seek на позицию руки.
fn scratch_release_target(position: f64, voice_position: Option<f64>) -> f64 {
    match voice_position {
        Some(voice) if (voice - position).abs() <= SCRATCH_RELEASE_GLUE_SECONDS => voice,
        _ => position,
    }
}

/// Аудиоплеер: общее состояние и владение shared-потоком rodio.
///
/// Живёт только в аудиопотоке: OutputStream не Send, поэтому он не
/// входит в [AudioState], доступное UI через [AudioReader].
pub struct AudioPlayer {
    pub(crate) state: Arc<AudioState>,
    stream: Option<OutputStream>,
    recorder: Option<recorder::RecorderHandle>,
    /// Фоновый поток разделения на стемы (создаётся лениво).
    worker: Option<stem::Worker>,
    /// Готовые стемы текущего трека (из кэша или только что разделённые).
    stem_paths: Option<stem::StemPaths>,
    /// Текущая цепочка источника собрана из [`stem::StemSource`].
    stem_on_source: bool,
    /// Отмена и прогресс активной фоновой задачи разделения.
    stem_cancel: Option<Arc<AtomicBool>>,
    stem_progress: Option<Arc<AtomicU32>>,
    /// Decile прогресса, о котором уже записан лог `Stem: preparing N%`.
    stem_logged_decile: u32,
    /// Поколение задачи: результаты отменённых задач отбрасываются.
    stem_generation: u64,
    /// Папка, куда автоматически сохранить стемы после окончания текущей
    /// сепарации (нажатие клавиши сохранения до готовности).
    stem_export_after_ready: Option<PathBuf>,
}

impl std::ops::Deref for AudioPlayer {
    type Target = AudioState;

    fn deref(&self) -> &AudioState {
        &self.state
    }
}

impl AudioPlayer {
    /// Создаёт новый пустой аудиоплеер.
    ///
    /// Конструктор намеренно не возвращает `Result`: единственная возможная
    /// проблема — отсутствие устройства вывода, и она выяснится при первом
    /// `open`, не мешая запустить интерфейс.
    pub fn new() -> Self {
        Self::from_state(Arc::new(AudioState::new()))
    }

    /// Поднимает плеер над общим состоянием внутри аудиопотока.
    pub(crate) fn from_state(state: Arc<AudioState>) -> Self {
        Self {
            state,
            stream: None,
            recorder: None,
            worker: None,
            stem_paths: None,
            stem_on_source: false,
            stem_cancel: None,
            stem_progress: None,
            stem_logged_decile: 0,
            stem_generation: 0,
            stem_export_after_ready: None,
        }
    }

    /// Запускает запись с микрофона в `dir`.
    ///
    /// Захват и кодирование идут в отдельном потоке, поэтому аудиопоток и
    /// воспроизведение не блокируются. Ошибки старта/финализации приходят
    /// в общее состояние как [`RecordingResult`] с `error`.
    pub(crate) fn start_recording(&mut self, dir: &Path) {
        // Предыдущая запись могла ещё дописывать файл (Stop уже отправлен):
        // дожидаемся её, иначе новая команда потерялась бы, а защёлка REC
        // осталась бы нажатой без записи. `join` перед стартом безопасен:
        // его результат уже в очереди и будет обработан UI как обычно.
        if let Some(mut handle) = self.recorder.take() {
            log::info!("Recorder: waiting for previous recording to finish");
            handle.stop();
            handle.join();
        }
        self.state.begin_recording();
        match recorder::RecorderHandle::start(Arc::clone(&self.state), dir.to_path_buf()) {
            Ok(handle) => self.recorder = Some(handle),
            Err(error) => {
                log::error!("Recorder: cannot spawn thread: {error}");
                self.state.finish_recording(RecordingResult {
                    path: None,
                    duration_secs: 0.0,
                    error: Some(format!("Не удалось запустить запись: {error}")),
                });
            }
        }
    }

    /// Просит фоновый поток записи остановиться. Поток сам допишет файл и
    /// опубликует результат; join выполняется в [`Self::poll_recording`].
    pub(crate) fn stop_recording(&mut self) {
        if let Some(handle) = &self.recorder {
            handle.stop();
        }
    }

    /// Присоединяет уже завершившийся поток записи.
    pub(crate) fn poll_recording(&mut self) {
        if self
            .recorder
            .as_ref()
            .is_some_and(recorder::RecorderHandle::is_finished)
            && let Some(mut handle) = self.recorder.take()
        {
            handle.join();
        }
    }

    /// Останавливает и дожидается записи (при закрытии приложения).
    pub(crate) fn finish_recording(&mut self) {
        if let Some(mut handle) = self.recorder.take() {
            handle.join();
        }
    }

    /// Открывает аудиофайл. Трек встаёт на паузу в начале (как в референсном плеере:
    /// eject/двойной клик открывает и сразу начинает играть — это делает
    /// вызывающая сторона через `play()`).
    ///
    /// Декодеры сторонних форматов иногда паникуют на повреждённых файлах
    /// (например, rodio/symphonia для M4A с ошибкой seek при инициализации).
    /// Такая паника не должна убивать аудиопоток: перехватываем её и
    /// возвращаем обычную ошибку, чтобы плеер мог продолжить работу.
    /// (MPEG-4 теперь декодируется своим источником и до этого места не
    /// доходит, но защита остаётся для прочих форматов и битых файлов.)
    ///
    /// `AssertUnwindSafe` здесь осознанно: после паники `&mut self` может
    /// остаться в половинном состоянии (частично установленный sink, старые
    /// счётчики). В командном пути это безопасно: вызывающая сторона
    /// (`handle_cmd`) сразу после ошибки делает `stop()` и
    /// `mark_open_failed()`, а внешний `catch_unwind` в `audio_thread`
    /// подстрахует от паники уже в самом обработчике. У путей
    /// переоткрытия (`reload_current`, `reopen_keeping_position`) такого
    /// сброса нет: они только логируют или фиксируют `open_failed`, а
    /// полное согласованное состояние восстанавливает следующий успешный
    /// `open()` — он перезаписывает все слоты целиком.
    pub fn open(&mut self, path: &Path) -> Result<TrackInfo> {
        self.state.opening.store(true, Ordering::Release);
        let result = match catch_unwind(AssertUnwindSafe(|| self.open_inner(path))) {
            Ok(result) => result,
            Err(_) => Err(anyhow::anyhow!(
                "decoder panicked while opening {}",
                path.display()
            )),
        };
        self.state.opening.store(false, Ordering::Release);
        result
    }

    /// Открывает декодированный источник сэмплов для файла.
    ///
    /// MPEG-4/QuickTime (`.m4a`, `.mp4`, `.mov`, …) и Matroska/WebM
    /// декодируются напрямую через Symphonia: rodio для контейнеров с
    /// поиском паникует на инициализации (см. модуль `symphonia_source`).
    /// Если Symphonia не знает кодек (ALAC в MOV, AC-3, WMA, Opus в WebM),
    /// звук декодирует Windows Media Foundation — тем же путём, что и видео.
    /// Остальные форматы идут проверенным путём rodio; если он не справился —
    /// пробуем Symphonia как запасной вариант (например, файл с неверным
    /// расширением), а затем Media Foundation.
    pub(crate) fn open_source(path: &Path) -> Result<Box<dyn Source<Item = f32> + Send>> {
        let extension = path
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();

        // Контейнеры, где rodio неприменим из-за `ReadSeekSource` без
        // известной длины (MP4/MOV) или где нужен запасной путь MF
        // (AVI/WMV/ASF/MPEG-TS/FLV: Symphonia их не демультиплексирует).
        if is_direct_container(&extension) {
            let symphonia_error = match SymphoniaSource::open(path) {
                Ok(source) => {
                    info!("Decoder: Symphonia ({} container)", extension);
                    return Ok(Box::new(source));
                }
                Err(error) => {
                    log::warn!(
                        "Symphonia cannot decode {}: {error:#}; trying Media Foundation",
                        path.display()
                    );
                    error
                }
            };

            #[cfg(windows)]
            {
                match MfAudioSource::open(path) {
                    Ok(source) => {
                        info!("Decoder: Windows Media Foundation ({extension} container)");
                        return Ok(Box::new(source));
                    }
                    Err(error) => {
                        return Err(error).with_context(|| {
                            format!("decode {} (Symphonia: {symphonia_error:#})", path.display())
                        });
                    }
                }
            }

            #[cfg(not(windows))]
            return Err(symphonia_error).with_context(|| format!("decode {}", path.display()));
        }

        let file = std::fs::File::open(path).with_context(|| format!("open {path:?}"))?;
        match Decoder::new(file) {
            Ok(decoder) => Ok(Box::new(decoder.convert_samples::<f32>())),
            Err(error) => {
                log::warn!("rodio failed to open {path:?}: {error:#}; retrying with Symphonia");
                match SymphoniaSource::open(path) {
                    Ok(source) => Ok(Box::new(source)),
                    Err(symphonia_error) => {
                        #[cfg(windows)]
                        {
                            match MfAudioSource::open(path) {
                                Ok(source) => {
                                    info!("Decoder: Windows Media Foundation");
                                    Ok(Box::new(source))
                                }
                                Err(mf_error) => Err(mf_error).with_context(|| {
                                    format!(
                                        "decode {} (rodio: {error:#}; Symphonia: {symphonia_error:#})",
                                        path.display()
                                    )
                                }),
                            }
                        }
                        #[cfg(not(windows))]
                        Err(symphonia_error)
                            .with_context(|| format!("decode {path:?} (rodio: {error:#})"))
                    }
                }
            }
        }
    }

    fn open_inner(&mut self, path: &Path) -> Result<TrackInfo> {
        info!("Opening audio file: {}", path.display());
        // Новый трек: «конец» прошлого не должен догнать UI и переключить
        // плейлист ещё раз.
        self.state.track_ended.store(false, Ordering::Release);
        self.reset_stems();
        let source = self.open_playback_source(path)?;
        self.install_source(path, source, None)
    }

    /// Открывает видео без звуковой дорожки как тишину нужной длительности.
    ///
    /// Видео декодирует `wp-video`; здесь создаётся только «немой» источник,
    /// чтобы у картинки были часы, перемотка и автопереход. `path` — путь
    /// видеофайла: он хранится как текущий трек (для UI и повторного
    /// открытия), хотя звука в нём нет.
    ///
    /// `catch_unwind` и его `AssertUnwindSafe` пояснены в [`Self::open`]:
    /// после паники состояние сбрасывает вызывающая сторона (`stop()` +
    /// `mark_open_failed()`).
    pub fn open_silence(&mut self, path: &Path, duration_secs: f64) -> Result<TrackInfo> {
        self.state.opening.store(true, Ordering::Release);
        let result = match catch_unwind(AssertUnwindSafe(|| {
            info!("Opening silent track for video: {}", path.display());
            // Новый трек: «конец» прошлого не должен догнать UI и переключить
            // плейлист ещё раз.
            self.state.track_ended.store(false, Ordering::Release);
            self.reset_stems();
            self.install_source(
                path,
                Box::new(SilenceSource::new(duration_secs)),
                Some(duration_secs),
            )
        })) {
            Ok(result) => result,
            Err(_) => Err(anyhow::anyhow!(
                "silence source panicked while opening {}",
                path.display()
            )),
        };
        self.state.opening.store(false, Ordering::Release);
        result
    }

    /// Общая часть открытия: DSP, вывод (exclusive/shared), метаданные.
    ///
    /// `duration_override` задаёт длительность в обход метаданных: lofty не
    /// разбирает видеофайлы, а часы немого трека должны совпадать с видео.
    /// Собирает полную цепочку источника под темп `speed`: лентопротяжка
    /// (sinc-ресемплер) + DSP (тембр, лимитер, громкость, VU, спектр).
    ///
    /// Общается для двух путей: полного открытия трека (`install_source`) и
    /// живой подмены источника при смене темпа (`try_swap_source_for_speed`),
    /// чтобы DSP-обвязка и метры были идентичны в обоих случаях.
    fn build_source_chain(
        &self,
        source: Box<dyn Source<Item = f32> + Send>,
        speed: f32,
    ) -> (
        Box<dyn Source<Item = f32> + Send>,
        Option<Arc<convert::LiveSpeed>>,
    ) {
        // Темп ленты: замедление делает sinc-ресемплер ещё до DSP, поэтому
        // VU и спектр видят то, что реально слышно. При 1.0x обёртки нет и
        // поток остаётся bit-perfect. Если темп задан, источник получает
        // живой регулятор: ручка строуба «винила» меняет коэффициент на лету,
        // не переоткрывая трек (см. [`convert::LiveSpeed`]).
        let (source, live) =
            convert::with_speed_live(source, speed, Arc::clone(&self.state.speed_bits));
        let source = Box::new(tone::DspSource::new(
            source,
            self.state.tone.clone(),
            self.state.spectrum.clone(),
            self.state.volume_bits.clone(),
            self.state.balance_bits.clone(),
            self.state.left_level_bits.clone(),
            self.state.right_level_bits.clone(),
            self.state.meter_l.clone(),
            self.state.meter_r.clone(),
        ));
        // Регулятор возвращается вызывающему: слот `live_speed` должен
        // обновиться только вместе с установкой новой цепочки, иначе
        // `detach_current_output` (полное открытие) или неудачная подмена
        // оставят в слоте регулятор от уже выброшенного источника.
        (source, live)
    }

    fn install_source(
        &mut self,
        path: &Path,
        source: Box<dyn Source<Item = f32> + Send>,
        duration_override: Option<f64>,
    ) -> Result<TrackInfo> {
        self.clear_scratch_voice();
        let (source, live) = self.build_source_chain(source, self.speed());
        let native_rate = source.sample_rate().max(1);
        let native_channels = source.channels().max(1) as u32;

        // Устройство должно быть свободно до открытия нового клиента:
        // WASAPI exclusive не примет второй клиент, даже если это мы сами.
        // Заодно shared-поток rodio закрывается, чтобы не мешать exclusive.
        let t_detach = Instant::now();
        self.detach_current_output();
        let t_detach_ms = t_detach.elapsed().as_secs_f64() * 1000.0;

        let decoder_duration = source
            .total_duration()
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);

        let mut source = Some(source);
        let mut sink: Option<PlayerSink> = None;

        #[cfg(windows)]
        let output_mode = exclusive::mode();

        #[cfg(windows)]
        if output_mode.is_exclusive() {
            // Exclusive не должен конкурировать с нашим же shared-потоком:
            // закрываем его до открытия клиента. При откате `ensure_shared_output`
            // создаст поток заново.
            self.release_shared_output();
            let t_device = Instant::now();
            let started = exclusive::Prepared::start(
                native_rate,
                native_channels,
                Arc::clone(&self.state.effect_mixer),
            );
            let t_device_ms = t_device.elapsed().as_secs_f64() * 1000.0;
            log::info!(
                "Open phases: detach {t_detach_ms:.1} ms, device {:.1} ms",
                t_device_ms
            );
            match started {
                Ok(prepared) => {
                    let fed = source.take().expect("source is fed once");
                    match prepared.feed(fed) {
                        Ok(exclusive) => {
                            // Трек открывается на паузе — play() запустит рендер.
                            exclusive.pause();
                            sink = Some(PlayerSink::Exclusive(exclusive));
                        }
                        Err(returned) => {
                            log::warn!(
                                "WASAPI exclusive: render thread rejected the source; falling back to shared output"
                            );
                            source = Some(returned);
                        }
                    }
                }
                Err(error) => {
                    log::warn!(
                        "WASAPI exclusive unavailable ({error:#}); falling back to shared output"
                    );
                }
            }
        }

        // Новый Sink на каждый трек: после `stop()` старый Sink уже нельзя
        // использовать повторно, поэтому он просто выбрасывается.
        let sink = match sink {
            Some(sink) => sink,
            None => {
                let source = source.take().expect("source is unused by exclusive path");
                let handle = self.ensure_shared_output()?;
                // Частоту приводим к частоте устройства сами: линейный
                // ресемплер rodio заметно портит ВЧ (см. `convert`).
                let source = convert::adapt(source, self.state.output_rate);
                let sink = Sink::try_new(&handle).context("sink")?;
                sink.set_volume(1.0);
                sink.append(source);
                sink.pause();
                PlayerSink::Rodio(sink)
            }
        };

        *self.state.sink.lock_ok() = Some(sink);
        // Новая цепочка установлена: только теперь живой регулятор темпа
        // относится к текущему звуку (см. `build_source_chain`).
        *self.state.live_speed.lock_ok() = live;

        // Причина shared-вывода: только автоопределение программы записи
        // даёт право вернуться на exclusive, когда она закроется.
        #[cfg(windows)]
        self.state.shared_for_capture.store(
            matches!(output_mode, exclusive::OutputMode::SharedForCapture),
            Ordering::Relaxed,
        );

        let mut track_info = Self::read_metadata(path);
        if let Some(duration) = duration_override {
            // У видео длительность берём из Media Foundation: lofty его теги
            // не читает, а часы немого трека должны совпасть с картинкой.
            if duration > 0.0 {
                track_info.duration_secs = duration;
            }
        } else if track_info.duration_secs <= 0.0 {
            track_info.duration_secs = decoder_duration;
        }

        *self.state.position_secs.lock_ok() = 0.0;
        *self.state.position_at_play_start.lock_ok() = 0.0;
        *self.state.play_start.lock_ok() = None;
        *self.state.duration_secs.lock_ok() = track_info.duration_secs;
        *self.state.current_path.lock_ok() = Some(path.to_path_buf());
        *self.state.current_info.lock_ok() = Some(track_info.clone());
        self.state
            .silent
            .store(duration_override.is_some(), Ordering::Relaxed);

        self.state.playing.store(false, Ordering::Relaxed);
        self.state.paused.store(true, Ordering::Relaxed);
        self.state.loaded.store(true, Ordering::Relaxed);
        self.state.open_failed.store(false, Ordering::Relaxed);
        self.state.end_reported.store(false, Ordering::Release);

        // Старые показания индикаторов не должны «залипать» на новом треке.
        self.state.meter_l.store(0, Ordering::Relaxed);
        self.state.meter_r.store(0, Ordering::Relaxed);
        self.state.spectrum.clear();

        // Буфер скретча декодируется в фоне, пока трек играет обычным путём:
        // к моменту, когда рука возьмёт пластинку, звук уже готов.
        self.schedule_scratch_preload(path);

        Ok(track_info)
    }

    /// Фиксирует трек, который не удалось открыть.
    ///
    /// Без этого `current_path` оставался бы указывать на предыдущий трек,
    /// и следующая команда `Play` (она всегда идёт сразу за `Open`) снова
    /// запускала бы его. Пользователь при этом видел бы, что переключение
    /// на «сломанный» трек не сработало.
    pub(crate) fn mark_open_failed(&mut self, path: &Path) {
        self.reset_stems();
        *self.state.position_secs.lock_ok() = 0.0;
        *self.state.position_at_play_start.lock_ok() = 0.0;
        *self.state.play_start.lock_ok() = None;
        *self.state.duration_secs.lock_ok() = 0.0;
        *self.state.current_path.lock_ok() = Some(path.to_path_buf());
        *self.state.current_info.lock_ok() = Some(Self::read_metadata(path));
        self.state.loaded.store(false, Ordering::Relaxed);
        self.state.open_failed.store(true, Ordering::Relaxed);
        self.state.silent.store(false, Ordering::Relaxed);
    }

    fn read_metadata(path: &Path) -> TrackInfo {
        let format = path
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let fallback_title = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .map(|stem| stem.to_string());

        let mut info = TrackInfo {
            title: fallback_title,
            format,
            ..TrackInfo::default()
        };

        let mut file = match std::fs::File::open(path) {
            Ok(file) => file,
            Err(_) => return info,
        };
        let Ok(tagged_file) = lofty::read_from(&mut file, true) else {
            return info;
        };

        let properties = tagged_file.properties();
        let tags = tagged_file.tags();
        let first_tag = tags.first();
        if let Some(title) = first_tag.and_then(|tag| tag.title()) {
            info.title = Some(title.to_string());
        }
        info.artist = first_tag
            .and_then(|tag| tag.artist())
            .map(|value| value.to_string());
        info.album = first_tag
            .and_then(|tag| tag.album())
            .map(|value| value.to_string());
        info.duration_secs = properties.duration().as_secs_f64();
        // lofty возвращает битрейт уже в кбит/с.
        info.bitrate_kbps = properties.audio_bitrate().unwrap_or(0).min(u16::MAX as u32) as u16;
        info.sample_rate_hz = properties.sample_rate().unwrap_or(0);
        info.channels = properties.channels().unwrap_or(0) as u16;
        info
    }

    /// Перезагружает текущий трек с начала (после `stop` или конца трека).
    fn reload_current(&mut self) -> bool {
        if self.state.open_failed.load(Ordering::Relaxed) {
            return false;
        }
        let path = self.state.current_path.lock_ok().clone();
        let Some(path) = path else {
            return false;
        };
        match self.reopen_path(&path) {
            Ok(_) => true,
            Err(error) => {
                log::error!("Failed to reopen {}: {error:#}", path.display());
                false
            }
        }
    }

    /// Открывает путь заново для переоткрытия (смена темпа/вывода): тишина
    /// для видео без звука, готовые стемы или обычный декодер. В отличие от
    /// [`Self::open`], фоновую задачу разделения и готовые пути не сбрасывает.
    fn reopen_path(&mut self, path: &Path) -> Result<TrackInfo> {
        if self.state.silent.load(Ordering::Relaxed) {
            let duration = self.duration_secs();
            return self.open_silence(path, duration);
        }
        let source = self.open_playback_source(path)?;
        self.install_source(path, source, None)
    }

    /// Открывает источник трека с учётом выбранного режима стемов.
    ///
    /// Если выбран вокал/инструментал и стемы уже готовы (в `stem_paths`
    /// или в кэше), источник собирается из двух синхронных WAV. Иначе
    /// играет обычный микс, а при необходимости запускается фоновая задача
    /// разделения (если для этого трека она ещё не идёт).
    fn open_playback_source(&mut self, path: &Path) -> Result<Box<dyn Source<Item = f32> + Send>> {
        self.stem_on_source = false;
        if self.state.stem_mode() == StemMode::Mix {
            return Self::open_source(path);
        }
        if self.stem_paths.is_none()
            && let Some(paths) = stem::cache_paths(path)
        {
            self.stem_paths = Some(paths);
        }
        if let Some(paths) = self.stem_paths.clone() {
            match stem::StemSource::open(&paths, Arc::clone(&self.state.stem_mode)) {
                Ok(source) => {
                    info!("Stem: opened ready stems for {}", path.display());
                    self.stem_on_source = true;
                    self.state
                        .stem_status
                        .store(StemStatus::Ready.bits(), Ordering::Release);
                    self.state
                        .stem_progress
                        .store(1.0f32.to_bits(), Ordering::Relaxed);
                    return Ok(Box::new(source));
                }
                Err(error) => {
                    log::warn!(
                        "Stem: cannot open stems for {}: {error:#}; using mix",
                        path.display()
                    );
                    self.stem_paths = None;
                }
            }
        }
        // Стемов нет: играем микс, а разделение готовим в фоне. Если для
        // этого же трека задача уже идёт (смена темпа/вывода), не запускаем
        // её заново.
        let source = Self::open_source(path)?;
        let same_track = self.state.current_path.lock_ok().as_deref() == Some(path);
        let already_preparing = same_track
            && self.state.stem_status() == StemStatus::Preparing
            && self.stem_cancel.is_some();
        if !already_preparing {
            self.start_stem_job(path);
        }
        Ok(source)
    }

    // ─── Стемы: вокал / инструментал ──────────────────────────────────────

    /// Сбрасывает состояние стемов (новый трек, остановка, выгрузка).
    fn reset_stems(&mut self) {
        self.cancel_stem_job();
        self.stem_export_after_ready = None;
        self.stem_paths = None;
        self.stem_on_source = false;
        // Буфер и голос скретча относятся к прежнему треку/режиму.
        self.clear_scratch_voice();
        self.clear_scratch_cache();
        self.state
            .stem_status
            .store(StemStatus::Idle.bits(), Ordering::Release);
        self.state
            .stem_progress
            .store(0.0f32.to_bits(), Ordering::Relaxed);
    }

    /// Отменяет активную задачу разделения и закрывает её поколение.
    ///
    /// Статус возвращается в `Idle` даже без полного `reset_stems`: выход из
    /// режима «Ноты» отменяет задачу, а рендерер по `Preparing` держит
    /// катушки и счётчик — «мёртвый» `Preparing` не должен их запирать.
    pub(crate) fn cancel_stem_job(&mut self) {
        if let Some(cancel) = self.stem_cancel.take() {
            cancel.store(true, Ordering::Release);
        }
        self.stem_export_after_ready = None;
        self.stem_progress = None;
        self.stem_generation = self.stem_generation.wrapping_add(1);
        self.state
            .stem_status
            .store(StemStatus::Idle.bits(), Ordering::Release);
        self.state
            .stem_progress
            .store(0.0f32.to_bits(), Ordering::Relaxed);
    }

    /// Ставит фоновую задачу разделения текущего трека.
    fn start_stem_job(&mut self, path: &Path) {
        self.cancel_stem_job();
        self.stem_logged_decile = 0;
        if self.worker.is_none() {
            self.worker = Some(stem::Worker::spawn());
        }
        let generation = self.stem_generation;
        let cancel = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(AtomicU32::new(0));
        self.state
            .stem_status
            .store(StemStatus::Preparing.bits(), Ordering::Release);
        self.state
            .stem_progress
            .store(0.0f32.to_bits(), Ordering::Relaxed);
        info!("Stem: preparing stems for {}", path.display());
        let result = self.worker.as_ref().map(|worker| {
            worker.submit(
                generation,
                path.to_path_buf(),
                Arc::clone(&cancel),
                Arc::clone(&progress),
            )
        });
        match result {
            Some(Ok(())) => {
                self.stem_cancel = Some(cancel);
                self.stem_progress = Some(progress);
            }
            Some(Err(error)) => {
                log::warn!(
                    "Stem: cannot start separation for {}: {error}; continuing with mix",
                    path.display()
                );
                self.state
                    .stem_status
                    .store(StemStatus::Failed.bits(), Ordering::Release);
            }
            None => {
                log::warn!("Stem: worker unavailable; continuing with mix");
                self.state
                    .stem_status
                    .store(StemStatus::Failed.bits(), Ordering::Release);
            }
        }
    }

    /// Выбирает режим стемов: микс, только вокал или только инструментал.
    ///
    /// При готовых стемах переключение мгновенное — вес стемов плавно меняет
    /// `StemSource` в потоке вывода. Если кэша ещё нет, запускается фоновое
    /// разделение, а до его окончания играет полный микс.
    ///
    /// Возврат на «микс» **не отменяет** идущую задачу: пользователь мог
    /// щёлкнуть клавишу дважды, а готовый кэш пригодится при следующем
    /// нажатии. Отмена — только на Stop/смене трека/выгрузке (`reset_stems`).
    pub fn set_stem_mode(&mut self, mode: StemMode) {
        let previous = self.state.stem_mode();
        if previous == mode {
            return;
        }
        self.state.stem_mode.store(mode.bits(), Ordering::Release);
        info!("Stem: mode {previous:?} -> {mode:?}");
        match mode {
            StemMode::Mix => {}
            StemMode::Vocals | StemMode::Instrumental => self.activate_stems(),
        }
        // Буфер скретча следует за выбранным стемом: при смене режима он
        // передекодируется в фоне (для стемов это быстрый WAV-путь).
        let scratch_path = if self.state.loaded.load(Ordering::Relaxed)
            && !self.state.silent.load(Ordering::Relaxed)
        {
            self.state.current_path.lock_ok().clone()
        } else {
            None
        };
        if let Some(path) = scratch_path {
            self.schedule_scratch_preload(&path);
        }
    }

    /// Делает стемы доступными для выбранного режима текущего трека.
    fn activate_stems(&mut self) {
        if self.state.silent.load(Ordering::Relaxed) {
            return;
        }
        let Some(path) = self.state.current_path.lock_ok().clone() else {
            return;
        };
        if self.stem_paths.is_some() {
            self.state
                .stem_status
                .store(StemStatus::Ready.bits(), Ordering::Release);
            self.state
                .stem_progress
                .store(1.0f32.to_bits(), Ordering::Relaxed);
            if !self.stem_on_source && self.state.loaded.load(Ordering::Relaxed) {
                if self.reopen_keeping_position() {
                    log::info!("Stem: switched to separated stems");
                } else {
                    log::warn!("Stem: cannot switch current output to stems; continuing with mix");
                }
            }
            return;
        }
        if let Some(paths) = stem::cache_paths(&path) {
            self.stem_paths = Some(paths);
            self.state
                .stem_status
                .store(StemStatus::Ready.bits(), Ordering::Release);
            self.state
                .stem_progress
                .store(1.0f32.to_bits(), Ordering::Relaxed);
            info!("Stem: cached stems ready for {}", path.display());
            if self.state.loaded.load(Ordering::Relaxed) {
                if self.reopen_keeping_position() {
                    log::info!("Stem: switched to separated stems");
                } else {
                    log::warn!("Stem: cannot switch current output to stems; continuing with mix");
                }
            }
            return;
        }
        if self.state.stem_status() == StemStatus::Preparing && self.stem_cancel.is_some() {
            return;
        }
        self.start_stem_job(&path);
    }

    /// Сохраняет стемы текущего трека в `dir` («Загрузки»).
    ///
    /// Готовые стемы копируются в фоне. Если их ещё нет, запускается (или
    /// продолжается) фоновая сепарация, а папка запоминается: по готовности
    /// [`Self::poll_stems`] автоматически отправит файлы в сохранение.
    pub(crate) fn export_stems(&mut self, dir: &Path) {
        let Some(path) = self.state.current_path.lock_ok().clone() else {
            self.state.finish_stem_export(StemExportResult {
                source: PathBuf::new(),
                files: Vec::new(),
                error: Some("нет открытого трека".to_owned()),
            });
            return;
        };
        if self.state.silent.load(Ordering::Relaxed) {
            self.state.finish_stem_export(StemExportResult {
                source: path,
                files: Vec::new(),
                error: Some("у трека нет звуковой дорожки".to_owned()),
            });
            return;
        }
        let ready = self.stem_paths.clone().or_else(|| stem::cache_paths(&path));
        if let Some(paths) = ready {
            self.stem_paths = Some(paths.clone());
            self.stem_export_after_ready = None;
            self.spawn_stem_export(path, paths, dir.to_path_buf());
            return;
        }
        let already_preparing =
            self.state.stem_status() == StemStatus::Preparing && self.stem_cancel.is_some();
        if !already_preparing {
            self.start_stem_job(&path);
            if self.state.stem_status() != StemStatus::Preparing {
                self.state.finish_stem_export(StemExportResult {
                    source: path,
                    files: Vec::new(),
                    error: Some("не удалось запустить разделение трека".to_owned()),
                });
                return;
            }
        }
        self.stem_export_after_ready = Some(dir.to_path_buf());
        log::info!(
            "Stem: save queued for {} to {}",
            path.display(),
            dir.display()
        );
    }

    /// Запускает фоновое копирование готовых стемов в папку пользователя.
    fn spawn_stem_export(&self, source: PathBuf, paths: stem::StemPaths, dir: PathBuf) {
        log::info!(
            "Stem: saving stems for {} to {}",
            source.display(),
            dir.display()
        );
        let state = Arc::clone(&self.state);
        let thread_source = source.clone();
        let spawned = thread::Builder::new()
            .name("wp-stem-export".to_owned())
            .spawn(
                move || match stem::export_to_directory(&thread_source, &paths, &dir) {
                    Ok(files) => {
                        log::info!(
                            "Stem: saved {} files for {} to {}",
                            files.len(),
                            thread_source.display(),
                            dir.display()
                        );
                        state.finish_stem_export(StemExportResult {
                            source: thread_source,
                            files,
                            error: None,
                        });
                    }
                    Err(error) => {
                        let message = format!("{error:#}");
                        log::error!(
                            "Stem: save failed for {}: {message}",
                            thread_source.display()
                        );
                        state.finish_stem_export(StemExportResult {
                            source: thread_source,
                            files: Vec::new(),
                            error: Some(message),
                        });
                    }
                },
            );
        if let Err(error) = spawned {
            log::error!("Stem: cannot spawn save thread: {error}");
            self.state.finish_stem_export(StemExportResult {
                source,
                files: Vec::new(),
                error: Some(format!("не удалось запустить сохранение: {error}")),
            });
        }
    }

    /// Забирает результаты фоновой сепарации, обновляет прогресс и при
    /// готовности переоткрывает источник на стемы с сохранением позиции.
    pub(crate) fn poll_stems(&mut self) {
        if let Some(progress) = &self.stem_progress {
            let value = f32::from_bits(progress.load(Ordering::Relaxed)).clamp(0.0, 1.0);
            self.state
                .stem_progress
                .store(value.to_bits(), Ordering::Relaxed);
            // Каждые 10% — строка в журнал: во время долгой сепарации играет
            // микс, и по логу видно, что задача жива и сколько осталось.
            let decile = (value * 10.0) as u32;
            if decile > 0 && decile < 10 && decile != self.stem_logged_decile {
                self.stem_logged_decile = decile;
                info!("Stem: preparing… {}%", decile * 10);
            }
        }
        let mut results = Vec::new();
        if let Some(worker) = &self.worker {
            while let Some(result) = worker.try_recv() {
                results.push(result);
            }
        }
        for result in results {
            if result.generation != self.stem_generation {
                continue;
            }
            self.stem_cancel = None;
            self.stem_progress = None;
            match result.result {
                Ok(paths) => {
                    let current = self.state.current_path.lock_ok().clone();
                    if current.as_deref() != Some(result.path.as_path()) {
                        continue;
                    }
                    let mode = self.state.stem_mode();
                    self.stem_paths = Some(paths.clone());
                    self.state
                        .stem_status
                        .store(StemStatus::Ready.bits(), Ordering::Release);
                    self.state
                        .stem_progress
                        .store(1.0f32.to_bits(), Ordering::Relaxed);
                    info!("Stem: stems ready for {}", result.path.display());
                    if let Some(dir) = self.stem_export_after_ready.take() {
                        self.spawn_stem_export(result.path.clone(), paths, dir);
                    }
                    if mode != StemMode::Mix
                        && self.state.loaded.load(Ordering::Relaxed)
                        && !self.state.silent.load(Ordering::Relaxed)
                        && !self.stem_on_source
                        && self.reopen_keeping_position()
                    {
                        log::info!("Stem: switched to separated stems");
                    }
                }
                Err(error) => {
                    if error == "cancelled" {
                        continue;
                    }
                    log::warn!(
                        "Stem: separation failed for {}: {error}; continuing with mix",
                        result.path.display()
                    );
                    self.state
                        .stem_status
                        .store(StemStatus::Failed.bits(), Ordering::Release);
                    if let Some(_dir) = self.stem_export_after_ready.take() {
                        self.state.finish_stem_export(StemExportResult {
                            source: result.path,
                            files: Vec::new(),
                            error: Some(format!("не удалось разделить трек: {error}")),
                        });
                    }
                }
            }
        }
    }

    /// Начинает (или продолжает) воспроизведение.
    ///
    /// Если трек был остановлен, он открывается заново с начала — именно
    /// поэтому после Stop кнопка Play снова играет (в старом коде Sink
    /// оставался пустым и звука не было).
    pub fn play(&mut self) {
        if !self.state.loaded.load(Ordering::Relaxed) && !self.reload_current() {
            return;
        }

        let empty = self
            .state
            .sink
            .lock_ok()
            .as_ref()
            .map(|sink| sink.empty())
            .unwrap_or(true);
        if empty && !self.reload_current() {
            return;
        }

        if let Some(sink) = self.state.sink.lock_ok().as_ref() {
            sink.play();
        }

        self.state.end_reported.store(false, Ordering::Release);
        self.state.track_ended.store(false, Ordering::Release);
        self.state.playing.store(true, Ordering::Relaxed);
        self.state.paused.store(false, Ordering::Relaxed);
        let now = Instant::now();
        *self.state.play_start.lock_ok() = Some(now);
        *self.state.position_at_play_start.lock_ok() = *self.state.position_secs.lock_ok();
        info!("Playback: playing");
    }

    /// Ставит на паузу с сохранением позиции.
    pub fn pause(&self) {
        // Пауза с фейд-аутом: мгновенный обрыв сигнала на ненулевом уровне
        // слышен как щелчок.
        self.with_fade_out(|| {
            if let Some(sink) = self.state.sink.lock_ok().as_ref() {
                sink.pause();
            }
        });
        // Активный голос скретча не должен звучать поверх паузы.
        self.clear_scratch_voice();
        let pos = self.compute_position();
        *self.state.position_secs.lock_ok() = pos;
        *self.state.play_start.lock_ok() = None;
        self.state.playing.store(false, Ordering::Relaxed);
        self.state.paused.store(true, Ordering::Relaxed);
        // Пауза — не конец трека: ожидающий флаг снимаем.
        self.state.track_ended.store(false, Ordering::Release);
        info!("Playback: paused");
    }

    /// Останавливает воспроизведение и сбрасывает позицию в начало.
    pub fn stop(&mut self) {
        // Фоновую сепарацию останавливаем сразу: остановленный трек не
        // должен продолжать грузить GPU/CPU, а частичный результат не нужен.
        self.reset_stems();
        // Останавливаем sink внутри фейда: `with_fade_out` возвращает
        // громкость только после действия. Если вынести `stop()` за его
        // пределы, поток рендера успел бы записать кусок трека на уже
        // восстановленной громкости — слышимый всплеск в самом конце.
        self.with_fade_out(|| {
            if let Some(sink) = self.state.sink.lock_ok().take() {
                sink.stop();
            }
        });
        // Цепочка источника остановлена: живой регулятор темпа больше не
        // относится к текущему звуку.
        *self.state.live_speed.lock_ok() = None;
        self.state.playing.store(false, Ordering::Relaxed);
        self.state.paused.store(true, Ordering::Relaxed);
        self.state.loaded.store(false, Ordering::Relaxed);
        *self.state.position_secs.lock_ok() = 0.0;
        *self.state.play_start.lock_ok() = None;
        *self.state.position_at_play_start.lock_ok() = 0.0;
        self.state.track_ended.store(false, Ordering::Release);
        self.state.meter_l.store(0, Ordering::Relaxed);
        self.state.meter_r.store(0, Ordering::Relaxed);
        self.state.spectrum.clear();
        info!("Playback: stopped");
    }

    /// Замораживает или размораживает вывод во время скретча «винила».
    ///
    /// Замершая рука не должна ни доигрывать трек, ни повторять один и тот
    /// же кусок позиции seek'ами (это слышно как «вжух-вжух»): поток вывода
    /// встаёт на паузу, а часы позиции замирают на месте. Флаги транспорта
    /// (`playing`/`paused`) не меняются — для остальной системы трек
    /// продолжает играть, и отпускание пластинки лишь снимает паузу с вывода.
    /// При `false` вывод возобновляется только если транспорт всё ещё
    /// играет: пауза или стоп, нажатые во время скретча, не отменяются.
    pub(crate) fn set_scratch_freeze(&mut self, frozen: bool) {
        let sink = self.state.sink.lock_ok();
        let Some(sink) = sink.as_ref() else {
            return;
        };
        if frozen {
            let position = self.compute_position();
            *self.state.position_secs.lock_ok() = position;
            *self.state.play_start.lock_ok() = None;
            sink.pause();
        } else if self.state.playing.load(Ordering::Relaxed)
            && !self.state.paused.load(Ordering::Relaxed)
        {
            let now = Instant::now();
            *self.state.play_start.lock_ok() = Some(now);
            let position = *self.state.position_secs.lock_ok();
            *self.state.position_at_play_start.lock_ok() = position;
            sink.play();
        }
    }

    /// Ключ буфера скретча для текущего трека и выбранного режима стемов.
    fn scratch_key(&self, path: &Path) -> ScratchKey {
        let mode = self.state.stem_mode();
        let stems = (mode != StemMode::Mix && self.stem_on_source && self.stem_paths.is_some())
            .then(|| mode.bits());
        ScratchKey {
            path: path.to_path_buf(),
            stems,
        }
    }

    /// Сбрасывает заказанный/готовый буфер скретча и отменяет декодирование.
    fn clear_scratch_cache(&self) {
        let mut cache = self.state.scratch_cache.lock_ok();
        cache.requested = None;
        cache.ready = None;
        cache.generation = cache.generation.wrapping_add(1);
    }

    /// Немедленно снимает голоса скретча — основной и DJ (новый трек, стоп,
    /// выгрузка, пауза).
    fn clear_scratch_voice(&self) {
        let mut mixer = self
            .state
            .effect_mixer
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        mixer.scratch_clear();
        mixer.dj_scratch_clear();
    }

    /// Запускает фоновое декодирование буфера скретча, если ключ изменился.
    fn schedule_scratch_preload(&mut self, path: &Path) {
        if self.state.silent.load(Ordering::Relaxed) {
            self.clear_scratch_cache();
            return;
        }
        let key = self.scratch_key(path);
        let generation = {
            let mut cache = self.state.scratch_cache.lock_ok();
            if cache.requested.as_ref() == Some(&key) {
                return;
            }
            cache.requested = Some(key.clone());
            cache.ready = None;
            cache.generation = cache.generation.wrapping_add(1);
            cache.generation
        };
        let stems = key.stems.map(|bits| (self.stem_paths.clone(), bits));
        let cache = Arc::clone(&self.state.scratch_cache);
        let thread_key = key.clone();
        let spawned = thread::Builder::new()
            .name("wp-audio-scratch".into())
            .spawn(move || {
                let started = Instant::now();
                let cancelled = || {
                    cache
                        .lock()
                        .map(|cache| cache.generation != generation)
                        .unwrap_or(true)
                };
                let result = match stems {
                    Some((Some(paths), bits)) => {
                        let mode = Arc::new(AtomicU8::new(bits));
                        let opened: Result<Box<dyn Source<Item = f32> + Send>> =
                            match stem::StemSource::open(&paths, mode) {
                                Ok(source) => Ok(Box::new(source)),
                                Err(error) => {
                                    log::warn!(
                                        "Scratch: cannot open stems ({error}); decoding mix"
                                    );
                                    Self::open_source(&thread_key.path)
                                }
                            };
                        match opened {
                            Ok(source) => decode_buffer_cancellable(source, cancelled),
                            Err(error) => Err(error),
                        }
                    }
                    _ => {
                        // WAV читаем напрямую: общий декодер-обёртка тратит на
                        // трёхминутный файл ~18 с, и пластинка успевала
                        // «замереть» в запасном режиме до готовности буфера.
                        match decode_wav_cancellable(&thread_key.path, cancelled) {
                            Ok(Some(buffer)) => Ok(buffer),
                            Ok(None) => match Self::open_source(&thread_key.path) {
                                Ok(source) => decode_buffer_cancellable(source, cancelled),
                                Err(error) => Err(error),
                            },
                            Err(error) => Err(error),
                        }
                    }
                };
                let mut cache = cache.lock().unwrap_or_else(|error| error.into_inner());
                if cache.generation != generation {
                    return;
                }
                match result {
                    Ok(buffer) => {
                        let secs = buffer.duration_secs();
                        cache.ready = Some((thread_key, buffer));
                        log::info!(
                            "Scratch: decoded buffer {secs:.1}s in {:.0} ms",
                            started.elapsed().as_secs_f64() * 1000.0
                        );
                    }
                    Err(error) => {
                        log::warn!(
                            "Scratch: cannot decode {}: {error:#}; using seek fallback",
                            thread_key.path.display()
                        );
                        if cache.requested.as_ref() == Some(&thread_key) {
                            cache.requested = None;
                        }
                    }
                }
            });
        if let Err(error) = spawned {
            log::warn!("Scratch: cannot spawn decoder thread: {error}");
            let mut cache = self.state.scratch_cache.lock_ok();
            if cache.generation == generation {
                cache.requested = None;
            }
        }
    }

    /// Готовый буфер скретча текущего трека (если декодирование завершено).
    fn current_scratch_buffer(&self) -> Option<Arc<ScratchBuffer>> {
        let current = self.state.current_path.lock_ok().clone();
        let cache = self.state.scratch_cache.lock_ok();
        cache.ready.as_ref().and_then(|(key, buffer)| {
            (current.as_deref() == Some(key.path.as_path())).then(|| Arc::clone(buffer))
        })
    }

    /// Взять пластинку рукой: запускает переменный голос скретча и ставит
    /// основной вывод на паузу (транспорт остаётся «играющим»).
    pub(crate) fn scratch_begin(&mut self, position: f64, rate: f32) {
        let some_buffer = self.current_scratch_buffer();
        let Some(buffer) = some_buffer else {
            // Буфер ещё не готов (или трек слишком длинный): запасной путь
            // замораживает основной вывод, чтобы звук не доигрывал под рукой.
            self.set_scratch_freeze(true);
            return;
        };
        if !self.state.loaded.load(Ordering::Relaxed) {
            return;
        }
        let duration = buffer.duration_secs();
        let position = if position.is_finite() {
            position.clamp(0.0, duration)
        } else {
            0.0
        };
        let playing = self.state.playing.load(Ordering::Relaxed)
            && !self.state.paused.load(Ordering::Relaxed);
        if !playing {
            // На паузе скретч не звучит: достаточно переставить позицию.
            self.state.seek_secs(position);
            return;
        }

        let exclusive = self
            .state
            .sink
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
            .is_some_and(PlayerSink::renders_effects);
        if !exclusive {
            // В shared-выводе голос идёт через отдельный sink эффектов.
            self.ensure_effect_output();
        }

        {
            let sink_slot = self.state.sink.lock_ok();
            let Some(sink) = sink_slot.as_ref() else {
                return;
            };
            *self.state.position_secs.lock_ok() = position;
            *self.state.play_start.lock_ok() = None;
            sink.pause();
        }
        {
            let mut mixer = self
                .state
                .effect_mixer
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            mixer.scratch_start(buffer, position, rate);
        }
        log::info!("Scratch: voice started at {position:.2}s, rate {rate:.2}");
    }

    /// Обновляет целевую скорость голоса скретча (каждый тик руки).
    pub(crate) fn scratch_set_rate(&mut self, rate: f32) {
        let mut mixer = self
            .state
            .effect_mixer
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        mixer.scratch_set_rate(rate);
    }

    /// Отпускает пластинку: голос коротко затухает, основной вывод
    /// переводится на позицию руки (или фактическую позицию голоса, если
    /// расхождение в пределах [`SCRATCH_RELEASE_GLUE_SECONDS`]) и продолжает
    /// воспроизведение.
    pub(crate) fn scratch_end(&mut self, position: f64, seek: bool) {
        let voice_position = {
            let mut mixer = self
                .state
                .effect_mixer
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let voice_position = mixer.scratch_position();
            if voice_position.is_some() {
                mixer.scratch_stop();
            }
            voice_position
        };
        let playing = self.state.playing.load(Ordering::Relaxed)
            && !self.state.paused.load(Ordering::Relaxed);
        if seek {
            let target = scratch_release_target(position, voice_position);
            self.state.seek_secs(target);
        } else if let Some(voice) = voice_position
            && playing
        {
            self.state.seek_secs(voice);
        }
        if playing {
            let now = Instant::now();
            let current = *self.state.position_secs.lock_ok();
            *self.state.play_start.lock_ok() = Some(now);
            *self.state.position_at_play_start.lock_ok() = current;
            if let Some(sink) = self.state.sink.lock_ok().as_ref() {
                sink.play();
            }
        }
        log::debug!(
            "Scratch: voice stopped at {:?}, hand {:.2}s (seek={seek})",
            voice_position,
            position
        );
    }

    /// Запускает голос DJ-пластинки: тот же буфер текущего трека читается
    /// отдельным голосом с позиции `position` и переменной скоростью руки.
    /// Основной вывод не ставится на паузу, позиция, скорость и состояние
    /// трека не меняются; громкость берётся из независимой ручки DJ.
    pub(crate) fn dj_scratch_start(&mut self, position: f64, rate: f32) {
        let Some(buffer) = self.current_scratch_buffer() else {
            log::debug!("DJ scratch: current track buffer is not ready yet");
            return;
        };
        let duration = buffer.duration_secs();
        let position = if position.is_finite() {
            position.clamp(0.0, duration)
        } else {
            0.0
        };
        let exclusive = self
            .state
            .sink
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
            .is_some_and(PlayerSink::renders_effects);
        if !exclusive {
            self.ensure_effect_output();
        }
        {
            let mut mixer = self
                .state
                .effect_mixer
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            mixer.dj_scratch_start(buffer, position, rate);
        }
        log::info!("DJ scratch: current track voice started at {position:.2}s, rate {rate:.2}");
    }

    /// Обновляет скорость руки для голоса DJ-пластинки.
    pub(crate) fn dj_scratch_set_rate(&mut self, rate: f32) {
        let mut mixer = self
            .state
            .effect_mixer
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        mixer.dj_scratch_set_rate(rate);
    }

    /// Отпускает DJ-пластинку: голос коротко затухает.
    pub(crate) fn dj_scratch_end(&mut self) {
        let mut mixer = self
            .state
            .effect_mixer
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        mixer.dj_scratch_stop();
    }

    /// Выполняет действие, предварительно уводя звук в тишину.
    ///
    /// Усиление в audio callback сглаживается (τ ≈ 3 мс), поэтому достаточно
    /// на [`FADE_OUT_MS`] выставить громкость в 0 — сигнал уходит в тишину
    /// без ступеньки, и пауза/остановка не щёлкают. После действия громкость
    /// возвращается; если пользователь успел подвинуть ручку, его значение
    /// не затирается (compare_exchange).
    ///
    /// На паузе основной трек уже не звучит, а exclusive-цикл пишет цифровую
    /// тишину: гасить нечего. Раньше здесь всё равно выжидалась длительность
    /// буфера, и повторное нажатие клавиши при остановленном треке замирало
    /// на десятки миллисекунд.
    fn with_fade_out<T>(&self, action: impl FnOnce() -> T) -> T {
        let saved = self.state.volume_bits.load(Ordering::Relaxed);
        let already_paused = self.state.paused.load(Ordering::Relaxed);
        // Уже закончившийся трек (или пустой sink) гасить не нужно.
        let (fading, latency_ms) = {
            let slot = self
                .state
                .sink
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            match slot.as_ref() {
                Some(sink) => (
                    !already_paused && saved != 0.0f32.to_bits() && !sink.empty(),
                    sink.latency_ms(),
                ),
                None => (false, 0),
            }
        };
        if fading {
            self.state
                .volume_bits
                .store(0.0f32.to_bits(), Ordering::Relaxed);
            // В exclusive буфер уже заполнен вперёд: ждём не меньше его
            // длительности, иначе Stop срежет ещё не затухший звук.
            let wait_ms = FADE_OUT_MS.max(latency_ms + 20);
            thread::sleep(Duration::from_millis(wait_ms));
        }
        let result = action();
        if fading {
            let _ = self.state.volume_bits.compare_exchange(
                0.0f32.to_bits(),
                saved,
                Ordering::Relaxed,
                Ordering::Relaxed,
            );
        }
        result
    }

    /// Декодирует эффект (MP3 и др.) в interleaved `f32` и кэширует его.
    ///
    /// Эффекты короткие, поэтому держим их целиком в памяти: повторные
    /// щелчки не должны каждый раз трогать диск и декодер.
    fn effect_data(&self, path: &Path) -> Result<Arc<EffectData>> {
        self.effect_data_inner(path, true)
    }

    fn effect_data_inner(&self, path: &Path, trim: bool) -> Result<Arc<EffectData>> {
        if let Some(data) = self
            .state
            .effect_cache
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(path)
        {
            return Ok(Arc::clone(data));
        }

        let file = std::fs::File::open(path).with_context(|| format!("open effect {path:?}"))?;
        let decoder = Decoder::new(file).with_context(|| format!("decode effect {path:?}"))?;
        let channels = decoder.channels().max(1) as usize;
        let sample_rate = decoder.sample_rate().max(1);
        let samples: Vec<f32> = decoder.convert_samples::<f32>().collect();
        let mut data = EffectData {
            samples,
            channels,
            sample_rate,
        };
        // У части ассетов перед щелчком записана тишина (до ~75 мс): без
        // обрезки она складывается с задержкой буфера, и нажатие звучит
        // заметно позже. Небольшой запас перед атакой сохраняется, чтобы не
        // срезать мягкое начало.
        if trim {
            data.trim_leading_silence();
        }
        let data = Arc::new(data);
        self.state
            .effect_cache
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(path.to_path_buf(), Arc::clone(&data));
        Ok(data)
    }

    /// Проигрывает короткий эффект поверх текущего трека.
    ///
    /// `looped` используется для звука перемотки: он повторяется, пока его
    /// не снимут [`Self::clear_looped_effects`] или [`Self::clear_effects`].
    /// Новый зацикленный эффект заменяет предыдущий (переключение Prev/Next).
    pub fn play_effect(&mut self, path: &Path, looped: bool) {
        let before = super::latency::since_press_us().unwrap_or(0);
        let data = match self.effect_data(path) {
            Ok(data) => data,
            Err(error) => {
                log::warn!("Failed to load effect {}: {error:#}", path.display());
                return;
            }
        };
        let load_us = super::latency::since_press_us()
            .unwrap_or(0)
            .saturating_sub(before);
        if load_us > 2_000 {
            log::info!(
                "Effect {} loaded in {:.3} ms",
                path.display(),
                load_us as f64 / 1000.0
            );
        }
        {
            let mut mixer = self
                .state
                .effect_mixer
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if looped {
                mixer.clear_looped();
            }
            mixer.push(Arc::clone(&data), looped);
        }
        log::info!(
            "Effect: {} ({} Hz, {} ch, looped={looped})",
            path.display(),
            data.sample_rate,
            data.channels,
        );

        // В exclusive эффекты идут через общий с треком рендер-цикл. Если
        // активного exclusive-выхода нет (или его поток уже завершился),
        // поднимаем отдельный shared-sink: он играет и при паузе основного
        // трека.
        let exclusive = self
            .state
            .sink
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
            .is_some_and(PlayerSink::renders_effects);
        if !exclusive {
            self.ensure_effect_output();
        }
    }

    /// Немедленно убирает все эффекты (например, при выключении питания).
    pub fn clear_effects(&self) {
        self.state
            .effect_mixer
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clear();
    }

    /// Убирает только зацикленные эффекты (перемотку), не трогая короткие
    /// щелчки, которые уже начали звучать.
    pub fn clear_looped_effects(&self) {
        self.state
            .effect_mixer
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clear_looped();
    }

    /// Лениво создаёт отдельный shared-sink для эффектов.
    ///
    /// Вызывается только когда нет работающего exclusive-выхода: иначе
    /// устройство занято эксклюзивно и второй поток открывать нельзя.
    fn ensure_effect_output(&mut self) {
        if self
            .state
            .effect_sink
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_some()
        {
            return;
        }

        // Устройство могло освободиться мгновение назад: exclusive-поток
        // отпускает `IAudioClient` и только потом гасит флаг жизни, а мы уже
        // здесь. Пара повторов с короткой паузой закрывает эту гонку — иначе
        // первый щелчок «Ноты» после сбоя exclusive пропадал бы.
        let mut handle = None;
        let mut last_error = String::new();
        for attempt in 0..EFFECT_OUTPUT_ATTEMPTS {
            match self.ensure_shared_output() {
                Ok(value) => {
                    handle = Some(value);
                    break;
                }
                Err(error) => {
                    last_error = format!("{error:#}");
                    if attempt + 1 < EFFECT_OUTPUT_ATTEMPTS {
                        thread::sleep(Duration::from_millis(EFFECT_OUTPUT_RETRY_MS));
                    }
                }
            }
        }
        let Some(handle) = handle else {
            log::warn!("Effects: shared output unavailable: {last_error}");
            return;
        };

        let rate = self.state.output_rate.unwrap_or(44_100);
        let sink = match Sink::try_new(&handle) {
            Ok(sink) => sink,
            Err(error) => {
                log::warn!("Effects: failed to create sink: {error}");
                return;
            }
        };
        sink.set_volume(1.0);
        sink.append(EffectsSource::new(
            Arc::clone(&self.state.effect_mixer),
            rate,
        ));
        sink.play();
        let mut slot = self
            .state
            .effect_sink
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if slot.is_none() {
            *slot = Some(sink);
        }
    }

    /// Полностью выгружает текущий трек.
    ///
    /// Используется, когда трек удалён из плейлиста: после этого
    /// `has_track()`/`current_path()` уже не возвращают удалённый файл, и UI
    /// не восстанавливает его название в бегущей строке.
    pub fn unload(&mut self) {
        self.stop();
        *self.state.current_path.lock_ok() = None;
        *self.state.current_info.lock_ok() = None;
        *self.state.duration_secs.lock_ok() = 0.0;
        self.state.open_failed.store(false, Ordering::Relaxed);
        self.state.silent.store(false, Ordering::Relaxed);
        info!("Playback: track unloaded");
    }

    /// Перезапускает текущий трек с начала.
    pub fn restart(&mut self) {
        if self.reload_current() {
            self.play();
        }
    }

    /// Устанавливает темп протяжки: 1.0 — как в записи, 0.5 — лента
    /// 9,53 см/с (вдвое медленнее и на октаву ниже).
    ///
    /// Темп входит в сам поток сэмплов, поэтому трек переоткрывается с
    /// сохранением позиции — короткая пауза, как при переключении скорости на
    /// настоящем магнитофоне. Позиция в секундах записи при этом не скачет:
    /// [`compute_position`](AudioState::compute_position) считает её по темпу ленты.
    pub fn set_speed(&mut self, speed: f32) {
        if !speed.is_finite() {
            return;
        }
        let speed = speed.clamp(convert::MIN_SPEED, convert::MAX_SPEED);
        let previous = self.speed();
        if (previous - speed).abs() < 1e-4 {
            return;
        }
        // Позицию фиксируем по старому темпу — уже после смены она считалась
        // бы с новым коэффициентом и прыгнула бы вперёд/назад.
        let position = self.compute_position();
        // Живой путь: текущая цепочка уже содержит ресемплер, который умеет
        // менять коэффициент на лету. Для ручки строуба «винила» (±8 %) это
        // даёт плавный сдвиг высоты тона без переоткрытия и пауз. В нейтраль
        // (1.0×) возвращаемся полным переоткрытием: так снова включается
        // bit-perfect путь без ресемплера.
        if (speed - 1.0).abs() > 1e-6
            && let Some(live) = self.state.live_speed.lock_ok().clone()
            && live.try_set(speed)
        {
            *self.state.position_secs.lock_ok() = position;
            if self.state.playing.load(Ordering::Relaxed)
                && !self.state.paused.load(Ordering::Relaxed)
            {
                *self.state.play_start.lock_ok() = Some(Instant::now());
                *self.state.position_at_play_start.lock_ok() = position;
            }
            info!("Playback speed: {previous:.2}x -> {speed:.2}x, live");
            return;
        }
        self.state
            .speed_bits
            .store(speed.to_bits(), Ordering::Relaxed);
        *self.state.position_secs.lock_ok() = position;
        if self.state.playing.load(Ordering::Relaxed) && !self.state.paused.load(Ordering::Relaxed)
        {
            *self.state.play_start.lock_ok() = Some(Instant::now());
            *self.state.position_at_play_start.lock_ok() = position;
        }
        if !self.state.loaded.load(Ordering::Relaxed) {
            return;
        }
        // Быстрый путь: если exclusive-устройство живо, меняем источник на
        // месте, не переоткрывая клиент. Это экономит ~200 мс (затухание +
        // join рендер-потока + WASAPI `Initialize`): темп не меняет ни частоту,
        // ни каналы устройства, поэтому переоткрывать его не нужно.
        #[cfg(windows)]
        {
            let t_swap = Instant::now();
            if self.try_swap_source_for_speed(speed) {
                info!(
                    "Playback speed: {previous:.2}x -> {speed:.2}x, swapped in place at {position:.2}s ({:.1} ms)",
                    t_swap.elapsed().as_secs_f64() * 1000.0
                );
                return;
            }
        }
        if self.reopen_keeping_position() {
            info!("Playback speed: {previous:.2}x -> {speed:.2}x, reopened at {position:.2}s");
        }
    }

    /// Быстрый путь смены темпа ленты: подменяет цепочку источника в живом
    /// exclusive-sink, не переоткрывая устройство.
    ///
    /// Темп не меняет частоту и каналы устройства, поэтому WASAPI-клиент может
    /// продолжать работать — рендер-потоку достаточно передать новую цепочку
    /// `декодер + ресемплер + DSP`, отseekированную на текущую позицию.
    /// Возвращает `false`, если быстрый путь недоступен (shared-вывод, тихий
    /// трек, мёртвый поток, ошибка открытия/перемотки) — тогда вызывающий
    /// откатывается на полное переоткрытие.
    #[cfg(windows)]
    fn try_swap_source_for_speed(&mut self, speed: f32) -> bool {
        // Для тихих треков (видео без звука) менять нечего: источник — тишина,
        // а темп обрабатывает видео.
        if self.state.silent.load(Ordering::Relaxed) {
            return false;
        }
        let Some(path) = self
            .state
            .current_path
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
        else {
            return false;
        };

        // Открываем новый источник (стемы, если они готовы, иначе декодер).
        // Занимает несколько миллисекунд; аудиопоток это время продолжает
        // играть старым источником, поэтому блокировку sink не держим.
        let mut on_stems = false;
        let opened: Result<Box<dyn Source<Item = f32> + Send>> = match self.stem_paths.clone() {
            Some(paths) => {
                match stem::StemSource::open(&paths, Arc::clone(&self.state.stem_mode)) {
                    Ok(source) => {
                        on_stems = true;
                        Ok(Box::new(source))
                    }
                    Err(error) => {
                        log::warn!(
                            "Stem: speed swap cannot open stems for {}: {error:#}; using decoder",
                            path.display()
                        );
                        Self::open_source(&path)
                    }
                }
            }
            None => Self::open_source(&path),
        };
        let mut raw = match opened {
            Ok(source) => source,
            Err(error) => {
                log::debug!("Speed swap: cannot open {}: {error:#}", path.display());
                return false;
            }
        };
        // Позицию берём «сейчас», уже после открытия декодера: старый источник
        // всё ещё потребляется рендер-потоком до момента подмены, и seek на
        // позицию, снятую на входе, повторил бы уже проигранные миллисекунды.
        let seek_pos = self.compute_position();
        if seek_pos > 0.0 && raw.try_seek(Duration::from_secs_f64(seek_pos)).is_err() {
            return false;
        }
        let (chained, live) = self.build_source_chain(raw, speed);

        // Передаём цепочку sink. Если поток за это время умер или режим вывода
        // сменился, `replace_source` вернёт `false`, и вызывающий откатится на
        // полное переоткрытие. Живой регулятор обновляем только при успешной
        // подмене: иначе слот указывал бы на выброшенную цепочку.
        let replaced = match self.state.sink.lock_ok().as_ref() {
            Some(PlayerSink::Exclusive(exclusive)) => exclusive.replace_source(chained),
            _ => false,
        };
        if replaced {
            *self.state.live_speed.lock_ok() = live;
            self.stem_on_source = on_stems;
        }
        replaced
    }

    /// Лениво открывает shared-поток rodio и возвращает его дескриптор.
    ///
    /// Вызывается только при откате с exclusive-пути. Поток живёт до
    /// следующей попытки exclusive или до завершения работы плеера.
    fn ensure_shared_output(&mut self) -> Result<OutputStreamHandle> {
        if let Some(handle) = self
            .state
            .stream_handle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            return Ok(handle.clone());
        }

        let mut handle_slot = self
            .state
            .stream_handle
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if handle_slot.is_none() {
            let (stream, handle) = OutputStream::try_default().context("output stream")?;
            self.stream = Some(stream);
            *handle_slot = Some(handle);
        }
        handle_slot.clone().context("output stream handle")
    }

    /// Закрывает shared-поток rodio, не трогая текущий sink.
    fn release_shared_output(&mut self) {
        // Сначала эффект-sink: он держит handle и не должен пережить поток.
        *self
            .state
            .effect_sink
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        self.stream = None;
        *self
            .state
            .stream_handle
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Убирает текущий выход (с фейд-аутом).
    ///
    /// Exclusive-клиент отпускается вместе с потоком sink'а, иначе новый
    /// `IAudioClient` получил бы `AUDCLNT_E_DEVICE_IN_USE` от самих себя.
    /// Shared-поток rodio здесь не закрывается: если exclusive не подойдёт,
    /// он будет переиспользован без переоткрытия устройства.
    fn detach_current_output(&self) {
        // Как и в `stop`: гасим звук и останавливаем sink до восстановления
        // громкости, иначе последний буфер пойдёт в устройство на полной
        // громкости.
        self.with_fade_out(|| {
            if let Some(sink) = self.state.sink.lock_ok().take() {
                sink.stop();
            }
        });
        // Старая цепочка источника отцеплена: живой темп относится к ней.
        *self.state.live_speed.lock_ok() = None;
    }

    /// Пересматривает режим вывода при появлении/закрытии программы записи.
    ///
    /// Вызывается из аудиопотока по таймауту цикла команд (раз в ~80 мс) —
    /// ровно там же, где проверяется конец трека. Проверка дешёвая: список
    /// процессов кэшируется в [`capture`] на пару секунд.
    ///
    /// Сценарии:
    /// * запустился OBS → exclusive-клиент монопольно владеет устройством, и
    ///   loopback-захват OBS писал бы тишину; трек переоткрывается в shared;
    /// * OBS закрылся → если shared был выбран именно из-за него, трек
    ///   возвращается на exclusive с прежней позиции;
    /// * `WINPLAYER_OUTPUT=shared` → режим не меняется никогда.
    pub fn sync_output_mode(&mut self) {
        #[cfg(windows)]
        self.sync_output_mode_windows();
    }

    #[cfg(windows)]
    fn sync_output_mode_windows(&mut self) {
        if self.state.opening.load(Ordering::Relaxed) || !self.state.loaded.load(Ordering::Relaxed)
        {
            return;
        }

        let mode = exclusive::mode();
        let (exclusive_active, shared_active) = match self
            .state
            .sink
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
        {
            Some(PlayerSink::Exclusive(_)) => (true, false),
            Some(PlayerSink::Rodio(_)) => (false, true),
            None => (false, false),
        };

        let switch = match mode {
            exclusive::OutputMode::SharedForCapture => exclusive_active,
            exclusive::OutputMode::Exclusive => {
                shared_active && self.state.shared_for_capture.load(Ordering::Relaxed)
            }
            exclusive::OutputMode::SharedRequested => false,
        };
        if !switch {
            return;
        }

        let position = self.position_secs();
        if self.reopen_keeping_position() {
            let (from, to) = if exclusive_active {
                ("exclusive", "shared")
            } else {
                ("shared", "exclusive")
            };
            info!("Output mode: {from} -> {to}, reopened at {position:.2}s");
        }
    }

    /// Переоткрывает текущий трек в другом режиме вывода, сохраняя позицию.
    ///
    /// Устройство освобождается (`detach_current_output`), декодер и DSP
    /// создаются заново, после чего восстанавливаются позиция и состояние
    /// воспроизведения. Слышно как короткая пауза (десятки миллисекунд).
    ///
    /// Возвращает `true`, если трек переоткрыт успешно. При ошибке плеер
    /// остаётся в состоянии «файл не открыт»: повторять попытку на каждом
    /// тике цикла бессмысленно, а следующий `play()` переоткроет файл сам.
    fn reopen_keeping_position(&mut self) -> bool {
        let Some(path) = self
            .state
            .current_path
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
        else {
            return false;
        };

        let position = self.position_secs();
        let was_playing = self.state.playing.load(Ordering::Relaxed)
            && !self.state.paused.load(Ordering::Relaxed);

        // Тайминги фаз: смена скорости на «Ноте» переоткрывает трек, и важно
        // знать, какая фаза съедает слышимую паузу (декодер+устройство, seek
        // или запуск).
        let t_open = Instant::now();
        if let Err(error) = self.reopen_path(&path) {
            log::error!(
                "Output mode switch: cannot reopen {}: {error:#}",
                path.display()
            );
            self.mark_open_failed(&path);
            return false;
        }
        let t_open_ms = t_open.elapsed().as_secs_f64() * 1000.0;

        let t_seek = Instant::now();
        if position > 0.0 {
            self.seek_secs(position);
        }
        let t_seek_ms = t_seek.elapsed().as_secs_f64() * 1000.0;

        let t_play = Instant::now();
        if was_playing {
            self.play();
        }
        let t_play_ms = t_play.elapsed().as_secs_f64() * 1000.0;

        log::info!(
            "Speed reopen timing: open {t_open_ms:.1} ms, seek {t_seek_ms:.1} ms, play {t_play_ms:.1} ms, total {:.1} ms",
            t_open_ms + t_seek_ms + t_play_ms
        );
        true
    }

    /// Освобождает shared-поток rodio и `sink`, чтобы корректно завершить
    /// аудиоустройство. Вызывается из аудиопотока при остановке.
    pub fn release_output_stream(&mut self) {
        self.finish_recording();
        {
            let sink_lock = self.state.sink.lock();
            if let Ok(mut slot) = sink_lock
                && let Some(sink) = slot.take()
            {
                sink.stop();
            }
        }
        *self
            .state
            .effect_sink
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        self.release_shared_output();
    }
}

impl Default for AudioPlayer {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for AudioPlayer {
    fn drop(&mut self) {
        self.finish_recording();
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Сборка цепочки не должна сама публиковать живой регулятор темпа:
    /// слот обновляется только вместе с установкой новой цепочки. Иначе
    /// `install_source` (полное переоткрытие) обнулял бы его в
    /// `detach_current_output`, и ручка строуба «винила» переоткрывала бы
    /// трек на каждом шаге перетаскивания, а не меняла коэффициент на лету.
    #[test]
    fn building_the_chain_keeps_the_live_speed_slot_untouched() {
        let player = AudioPlayer::new();
        let (source, live) = player.build_source_chain(Box::new(SilenceSource::new(1.0)), 0.92);
        assert!(
            live.is_some(),
            "0.92x must build a resampler with a live knob"
        );
        assert!(source.sample_rate() > 0);
        assert!(
            player.state.live_speed.lock_ok().is_none(),
            "live speed must be published only after the chain is installed"
        );
    }

    #[test]
    fn scratch_release_glues_only_when_voice_is_near_hand() {
        // Голос рядом с рукой — продолжаем с фактической позиции голоса.
        assert_eq!(scratch_release_target(10.0, Some(10.2)), 10.2);
        assert_eq!(scratch_release_target(10.0, Some(9.8)), 9.8);
        // Расхождение больше 0.25 с — честный seek на позицию руки.
        assert_eq!(scratch_release_target(10.0, Some(10.3)), 10.0);
        // Голоса нет (пауза/запасной путь) — позиция руки.
        assert_eq!(scratch_release_target(10.0, None), 10.0);
    }

    /// Нейтраль (1.0×) остаётся bit-perfect: обёртки и живого регулятора нет.
    #[test]
    fn unity_speed_keeps_the_bit_perfect_chain() {
        let player = AudioPlayer::new();
        let (_, live) = player.build_source_chain(Box::new(SilenceSource::new(1.0)), 1.0);
        assert!(live.is_none(), "1.0x must not resample");
    }
}
