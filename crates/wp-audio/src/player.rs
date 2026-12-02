//! Аудиоплеер: открытие треков, вывод, DSP и управление.

use super::*;

/// Аудиоплеер: общее состояние и владение shared-потоком rodio.
///
/// Живёт только в аудиопотоке: OutputStream не Send, поэтому он не
/// входит в [AudioState], доступное UI через [AudioReader].
pub struct AudioPlayer {
    pub(crate) state: Arc<AudioState>,
    stream: Option<OutputStream>,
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
    fn install_source(
        &mut self,
        path: &Path,
        source: Box<dyn Source<Item = f32> + Send>,
        duration_override: Option<f64>,
    ) -> Result<TrackInfo> {
        // Темп ленты: замедление делает sinc-ресемплер ещё до DSP, поэтому
        // VU и спектр видят то, что реально слышно. При 1.0x обёртки нет и
        // поток остаётся bit-perfect.
        let source = convert::with_speed(source, self.speed());
        let native_rate = source.sample_rate().max(1);
        let native_channels = source.channels().max(1) as u32;

        // Устройство должно быть свободно до открытия нового клиента:
        // WASAPI exclusive не примет второй клиент, даже если это мы сами.
        // Заодно shared-поток rodio закрывается, чтобы не мешать exclusive.
        self.detach_current_output();

        // DSP (тембр, лимитер, громкость, VU) работает на нативной частоте
        // файла. В exclusive сигнал уходит в устройство как есть, без
        // ресемплинга; в shared-ветке уже обработанный поток конвертируется
        // в частоту устройства нашим sinc-фильтром.
        let dsp = tone::DspSource::new(
            source,
            self.state.tone.clone(),
            self.state.spectrum.clone(),
            self.state.volume_bits.clone(),
            self.state.balance_bits.clone(),
            self.state.left_level_bits.clone(),
            self.state.right_level_bits.clone(),
            self.state.meter_l.clone(),
            self.state.meter_r.clone(),
        );
        let decoder_duration = dsp.total_duration().map(|d| d.as_secs_f64()).unwrap_or(0.0);

        let mut source = Some(Box::new(dsp) as Box<dyn Source<Item = f32> + Send>);
        let mut sink: Option<PlayerSink> = None;

        #[cfg(windows)]
        let output_mode = exclusive::mode();

        #[cfg(windows)]
        if output_mode.is_exclusive() {
            // Exclusive не должен конкурировать с нашим же shared-потоком:
            // закрываем его до открытия клиента. При откате `ensure_shared_output`
            // создаст поток заново.
            self.release_shared_output();
            match exclusive::Prepared::start(
                native_rate,
                native_channels,
                Arc::clone(&self.state.effect_mixer),
            ) {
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
            .lock()
            .unwrap()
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
        let sink = self.with_fade_out(|| self.state.sink.lock_ok().take());
        if let Some(sink) = sink {
            sink.stop();
        }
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
    fn with_fade_out<T>(&self, action: impl FnOnce() -> T) -> T {
        let saved = self.state.volume_bits.load(Ordering::Relaxed);
        // Уже закончившийся трек (или пустой sink) гасить не нужно.
        let (fading, latency_ms) = {
            let slot = self
                .state
                .sink
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            match slot.as_ref() {
                Some(sink) => (
                    saved != 0.0f32.to_bits() && !sink.empty(),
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
        let data = Arc::new(EffectData {
            samples,
            channels,
            sample_rate,
        });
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
        let data = match self.effect_data(path) {
            Ok(data) => data,
            Err(error) => {
                log::warn!("Failed to load effect {}: {error:#}", path.display());
                return;
            }
        };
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
        if self.reopen_keeping_position() {
            info!("Playback speed: {previous:.2}x -> {speed:.2}x, reopened at {position:.2}s");
        }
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
        let old = self.with_fade_out(|| self.state.sink.lock_ok().take());
        if let Some(sink) = old {
            sink.stop();
        }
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

        if let Err(error) = self.reopen_path(&path) {
            log::error!(
                "Output mode switch: cannot reopen {}: {error:#}",
                path.display()
            );
            self.mark_open_failed(&path);
            return false;
        }

        if position > 0.0 {
            self.seek_secs(position);
        }
        if was_playing {
            self.play();
        }
        true
    }

    /// Освобождает shared-поток rodio и `sink`, чтобы корректно завершить
    /// аудиоустройство. Вызывается из аудиопотока при остановке.
    pub fn release_output_stream(&mut self) {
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
        self.stop();
    }
}
