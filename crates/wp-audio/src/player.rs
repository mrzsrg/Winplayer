//! Аудиоплеер: открытие треков, вывод, DSP и управление.

use super::*;

/// Аудиоплеер: общее состояние и владение shared-потоком rodio.
///
/// Живёт только в аудиопотоке: OutputStream не Send, поэтому он не
/// входит в [AudioState], доступное UI через [AudioReader].
pub struct AudioPlayer {
    pub(crate) state: Arc<AudioState>,
    stream: Option<OutputStream>,
    recorder: Option<recorder::RecorderHandle>,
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
    fn open_source(path: &Path) -> Result<Box<dyn Source<Item = f32> + Send>> {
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
        self.install_source(path, Self::open_source(path)?, None)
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

        Ok(track_info)
    }

    /// Фиксирует трек, который не удалось открыть.
    ///
    /// Без этого `current_path` оставался бы указывать на предыдущий трек,
    /// и следующая команда `Play` (она всегда идёт сразу за `Open`) снова
    /// запускала бы его. Пользователь при этом видел бы, что переключение
    /// на «сломанный» трек не сработало.
    pub(crate) fn mark_open_failed(&self, path: &Path) {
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

    /// Открывает путь заново тем же способом, каким он был открыт в первый
    /// раз: обычным декодером или тишиной для видео без звука.
    fn reopen_path(&mut self, path: &Path) -> Result<TrackInfo> {
        if self.state.silent.load(Ordering::Relaxed) {
            let duration = self.duration_secs();
            self.open_silence(path, duration)
        } else {
            self.open(path)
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
    pub fn stop(&self) {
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
        data.trim_leading_silence();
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
    pub fn unload(&self) {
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
    fn try_swap_source_for_speed(&self, speed: f32) -> bool {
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

        // Открываем новый декодер. Занимает несколько миллисекунд; аудиопоток
        // это время продолжает играть старым источником, поэтому блокировку
        // sink не держим.
        let mut raw = match Self::open_source(&path) {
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

    /// Нейтраль (1.0×) остаётся bit-perfect: обёртки и живого регулятора нет.
    #[test]
    fn unity_speed_keeps_the_bit_perfect_chain() {
        let player = AudioPlayer::new();
        let (_, live) = player.build_source_chain(Box::new(SilenceSource::new(1.0)), 1.0);
        assert!(live.is_none(), "1.0x must not resample");
    }
}
