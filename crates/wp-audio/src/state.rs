//! Общее состояние аудиоплеера, доступное UI, и его читатель.

use std::collections::VecDeque;

use super::*;

/// Читатель общего состояния для UI-потока.
///
/// Держит только `Arc<AudioState>` и не владеет аудиоустройством, поэтому
/// свободно `Send + Sync`. Показания и настройки доступны через [`Deref`]
/// на [`AudioState`].
#[derive(Clone)]
pub struct AudioReader {
    pub(crate) state: Arc<AudioState>,
}

impl std::ops::Deref for AudioReader {
    type Target = AudioState;

    fn deref(&self) -> &AudioState {
        &self.state
    }
}

/// Аудиогосударство, разделяемое между UI-потоком (только чтение)
/// и аудио-потоком (чтение + запись). Хранится в `Arc` внутри `AudioPlayer`.
pub struct AudioState {
    /// Текущий sink (существует, пока играет трек).
    pub(crate) sink: Mutex<Option<PlayerSink>>,
    /// Дескриптор потока (нужен для создания Sink).
    pub stream_handle: Mutex<Option<OutputStreamHandle>>,

    pub playing: AtomicBool,
    pub paused: AtomicBool,
    pub loaded: AtomicBool,
    /// Трек сейчас открывается (декодер, устройство, DSP). Пока флаг поднят,
    /// старый пустой sink ещё может лежать в слоте, поэтому `finished()` не
    /// должен сообщать о конце трека — иначе UI успевает несколько раз
    /// обработать «конец» и остановить только что запущенный следующий трек.
    pub opening: AtomicBool,
    /// UI уже получил сигнал «трек закончился». Конец сообщается один раз,
    /// чтобы повторные кадры не слали Stop десятки раз, пока аудиопоток
    /// останавливает exclusive-устройство.
    pub end_reported: AtomicBool,
    /// Аудиопоток сам заметил конец трека (`check_finished`) и снял `playing`.
    /// Флаг одноразовый: `finished()` забирает его, поэтому автопереход
    /// срабатывает и тогда, когда поток успел опередить UI.
    pub track_ended: AtomicBool,
    /// Последняя попытка открыть трек завершилась ошибкой/паникой декодера.
    /// Запрещает `play()` автоматически переоткрывать такой файл.
    pub open_failed: AtomicBool,
    /// Текущий трек открыт как тишина (видео без аудиодорожки). При
    /// переоткрытии (stop→play, смена темпа, смена устройства вывода) вместо
    /// декодера снова подставляется [`SilenceSource`], иначе обычный `open`
    /// снова упёрся бы в отсутствие звука.
    pub silent: AtomicBool,

    /// Режим воспроизведения стемов (микс/вокал/инструментал). Тот же
    /// атомик читает [`stem::StemSource`] на каждом кадре, поэтому смена
    /// режима при готовых стемах идёт плавным кроссфейдом без переоткрытия.
    pub(crate) stem_mode: Arc<AtomicU8>,
    /// Готовность стемов текущего трека.
    pub(crate) stem_status: AtomicU8,
    /// Прогресс фонового разделения (f32-bits, 0..1).
    pub(crate) stem_progress: AtomicU32,

    pub position_secs: Mutex<f64>,
    pub position_at_play_start: Mutex<f64>,
    pub play_start: Mutex<Option<Instant>>,
    pub duration_secs: Mutex<f64>,

    /// Текущий трек выведен через shared только потому, что в системе
    /// работает программа записи (OBS и т.п.). После её закрытия плеер
    /// возвращается на exclusive-вывод (см. `sync_output_mode`).
    ///
    /// Явная настройка `WINPLAYER_OUTPUT=shared` этот флаг не поднимает:
    /// тогда exclusive не включается вообще.
    pub(crate) shared_for_capture: AtomicBool,

    pub volume_bits: Arc<AtomicU32>,
    /// Громкость DJ-вертушки: отдельная от громкости основного трека ручка
    /// окна `WINPLAYER VINYL DJ`, которой подчиняется голос DJ.
    pub dj_volume_bits: Arc<AtomicU32>,
    pub balance_bits: Arc<AtomicU32>,
    /// Уровни каналов: регуляторы «СПРОИЗВЕДЕНИЕ» I и II канала магнитофона
    /// «Нота-202». Отдельная пара ручек поверх общей громкости, поэтому по
    /// умолчанию обе в 1.0.
    pub left_level_bits: Arc<AtomicU32>,
    pub right_level_bits: Arc<AtomicU32>,
    /// Темп протяжки: 1.0 — обычная скорость, 0.5 — лента 9,53 см/с.
    pub speed_bits: Arc<AtomicU32>,
    /// Живой регулятор темпа текущей цепочки источника (см.
    /// [`convert::LiveSpeed`]): ручка строуба «винила» меняет коэффициент
    /// ресемплера без переоткрытия трека. `None` — обёртки нет.
    pub(crate) live_speed: Mutex<Option<Arc<convert::LiveSpeed>>>,
    pub meter_l: Arc<AtomicU32>,
    pub meter_r: Arc<AtomicU32>,

    /// Идёт ли сейчас запись с микрофона.
    pub(crate) recording: AtomicBool,
    /// Уровни каналов I/II по регуляторам «ЗАПИСЬ» (0..1).
    pub(crate) record_left_bits: Arc<AtomicU32>,
    pub(crate) record_right_bits: Arc<AtomicU32>,
    /// VU-метры записи: RMS входного сигнала после регуляторов записи.
    pub(crate) record_meter_l: Arc<AtomicU32>,
    pub(crate) record_meter_r: Arc<AtomicU32>,
    /// Итоги завершённых записей; UI забирает их по одному.
    recording_results: Mutex<VecDeque<RecordingResult>>,
    /// Итоги фонового сохранения стемов в «Загрузки».
    stem_export_results: Mutex<VecDeque<StemExportResult>>,

    pub current_path: Mutex<Option<PathBuf>>,
    pub current_info: Mutex<Option<TrackInfo>>,

    /// Микшер коротких эффектов (щелчки «Ноты», перемотка).
    ///
    /// В exclusive-режиме он подмешивается прямо в рендер-цикл устройства
    /// (см. [`exclusive::render_loop`]); в shared-режиме — в отдельный
    /// rodio-sink с источником [`EffectsSource`], который продолжает играть
    /// даже когда основной трек стоит на паузе.
    pub(crate) effect_mixer: Arc<Mutex<EffectMixer>>,
    /// Отдельный sink для эффектов в shared-режиме.
    pub(crate) effect_sink: Mutex<Option<Sink>>,
    /// Кэш декодированных эффектов по пути.
    pub(crate) effect_cache: Mutex<HashMap<PathBuf, Arc<EffectData>>>,
    /// Буфер текущего трека для скретча «винила» (фоновое декодирование).
    pub(crate) scratch_cache: Arc<Mutex<ScratchCache>>,

    pub spectrum: Arc<SpectrumWindow>,

    /// Частота дискретизации устройства вывода (WASAPI mix format).
    /// Источники с другой частотой ресемплируются в неё нашим sinc-фильтром,
    /// иначе rodio сделал бы это линейной интерполяцией.
    pub(crate) output_rate: Option<u32>,

    /// DSP-цепочка: тембр (bass/treble) + лимитер.
    /// `tone` обёрнут в `Mutex` — только producer-поток вызывает `process()`.
    /// UI пишет параметры через `tone_params` (lock-free атомики).
    pub tone: Arc<Mutex<Tone>>,
    /// Lock-free runtime-параметры тембра (bass/treble).
    pub tone_params: Arc<ToneParams>,
}

impl AudioState {
    /// Возвращает текущее состояние.
    ///
    /// Только что открытый трек (пауза в нулевой позиции, ещё не начавший
    /// играть) сообщается как `Stopped`, а не `Paused`: условие
    /// требует ненулевую позицию. На транспорт это не влияет — `Play`
    /// из этого состояния запускает трек с нуля.
    pub fn state(&self) -> PlaybackState {
        if self.playing.load(Ordering::Relaxed) && !self.paused.load(Ordering::Relaxed) {
            PlaybackState::Playing
        } else if self.loaded.load(Ordering::Relaxed)
            && self.paused.load(Ordering::Relaxed)
            && *self.position_secs.lock_ok() > 0.0
        {
            PlaybackState::Paused
        } else {
            PlaybackState::Stopped
        }
    }

    /// Новый трек ещё открывается (декодер, устройство, DSP).
    ///
    /// Пока флаг поднят, `position_secs()` и `duration_secs()` могут ещё
    /// относиться к прошлому файлу: по ним нельзя синхронизировать видео
    /// (иначе декодер нового файла получит перемотку в конец старого).
    pub fn opening(&self) -> bool {
        self.opening.load(Ordering::Acquire)
    }

    /// Дошёл ли трек до конца. Только чтение — не изменяет состояние.
    ///
    /// Два пути: UI успел увидеть пустой sink раньше аудиопотока (тогда
    /// событие отдаётся через `end_reported`), или конец уже заметил
    /// `check_finished` — он снимает `playing` и поднимает `track_ended`,
    /// который здесь забирается один раз. Без второго пути автопереход не
    /// срабатывал: `finished()` требовал `playing == true`, а поток успевал
    /// его снять за миллисекунды до проверки.
    pub fn finished(&self) -> bool {
        if self.opening.load(Ordering::Acquire) {
            return false;
        }
        if !self.playing.load(Ordering::Relaxed) {
            return self.track_ended.swap(false, Ordering::AcqRel);
        }
        let Ok(sink) = self.sink.try_lock() else {
            // Аудиопоток сейчас удерживает лок (открывает новый трек).
            // Не блокируем UI — считаем, что трек не закончился.
            return false;
        };
        // `None` при `playing = true` означает, что трек сейчас меняется:
        // старый sink уже снят, новый ещё не поставлен. Это не конец трека.
        let empty = sink.as_ref().map(|sink| sink.empty()).unwrap_or(false);
        // Конец сообщаем один раз: повторные кадры не должны слать Stop,
        // пока аудиопоток останавливает устройство.
        empty && !self.end_reported.swap(true, Ordering::AcqRel)
    }

    /// Проверяет окончание трека и обновляет состояние (playing/paused/loaded).
    /// Должен вызываться периодически из аудиопотока.
    pub fn check_finished(&self) {
        if !self.playing.load(Ordering::Relaxed) || self.opening.load(Ordering::Acquire) {
            return;
        }
        let empty = {
            let sink_lock = self.sink.lock();
            match sink_lock {
                Ok(sink) => sink.as_ref().map(|sink| sink.empty()).unwrap_or(false),
                Err(p) => p
                    .into_inner()
                    .as_ref()
                    .map(|sink| sink.empty())
                    .unwrap_or(false),
            }
        };
        if empty {
            let duration = self.duration_secs.lock().map(|g| *g).unwrap_or(0.0);
            self.playing.store(false, Ordering::Relaxed);
            self.paused.store(true, Ordering::Relaxed);
            self.loaded.store(false, Ordering::Relaxed);
            *self.position_secs.lock_ok() = duration;
            *self.play_start.lock_ok() = None;
            // Флаг для UI: автопереход должен сработать, даже если `playing`
            // снят именно здесь (см. `finished`).
            self.track_ended.store(true, Ordering::Release);
            info!("Track ended");
        }
    }

    /// Устанавливает громкость (0.0..1.0).
    pub fn set_volume(&self, volume: f64) {
        let volume = volume.clamp(0.0, 1.0) as f32;
        self.volume_bits.store(volume.to_bits(), Ordering::Relaxed);
    }

    /// Возвращает текущую громкость.
    pub fn volume(&self) -> f64 {
        f32::from_bits(self.volume_bits.load(Ordering::Relaxed)) as f64
    }

    /// Устанавливает громкость DJ-вертушки (0.0..1.0).
    pub fn set_dj_volume(&self, volume: f64) {
        let volume = volume.clamp(0.0, 1.0) as f32;
        self.dj_volume_bits
            .store(volume.to_bits(), Ordering::Relaxed);
    }

    /// Возвращает текущую громкость DJ-вертушки.
    pub fn dj_volume(&self) -> f64 {
        f32::from_bits(self.dj_volume_bits.load(Ordering::Relaxed)) as f64
    }

    /// Есть ли загруженный трек (в том числе после Stop).
    pub fn has_track(&self) -> bool {
        self.current_path.lock_ok().is_some()
    }

    /// Последняя попытка открыть трек завершилась ошибкой/паникой декодера.
    ///
    /// Для видео без аудиодорожки это ожидаемый результат: UI по этому флагу
    /// понимает, что звука нет, и подставляет «немой» источник.
    pub fn open_failed(&self) -> bool {
        self.open_failed.load(Ordering::Relaxed)
    }

    /// Путь текущего трека.
    pub fn current_path(&self) -> Option<PathBuf> {
        self.current_path.lock_ok().clone()
    }

    /// Выбранный режим стемов: микс, только вокал или только инструментал.
    pub fn stem_mode(&self) -> StemMode {
        StemMode::from_bits(self.stem_mode.load(Ordering::Acquire))
    }

    /// Готовность стемов текущего трека.
    pub fn stem_status(&self) -> StemStatus {
        StemStatus::from_bits(self.stem_status.load(Ordering::Acquire))
    }

    /// Прогресс подготовки стемов (0.0..1.0).
    pub fn stem_progress(&self) -> f32 {
        f32::from_bits(self.stem_progress.load(Ordering::Relaxed)).clamp(0.0, 1.0)
    }

    /// Устанавливает баланс (-1.0 — левый, 0.0 — центр, +1.0 — правый).
    pub fn set_balance(&self, balance: f64) {
        let balance = balance.clamp(-1.0, 1.0) as f32;
        self.balance_bits
            .store(balance.to_bits(), Ordering::Relaxed);
    }

    /// Возвращает баланс (-1.0..+1.0).
    pub fn balance(&self) -> f64 {
        f32::from_bits(self.balance_bits.load(Ordering::Relaxed)) as f64
    }

    /// Устанавливает уровни каналов (0.0..1.0): левый и правый.
    ///
    /// Это ручки «СПРОИЗВЕДЕНИЕ» магнитофона «Нота-202»: они ослабляют каналы
    /// поверх общей громкости и баланса, поэтому 1.0 — полный уровень.
    pub fn set_channel_levels(&self, left: f64, right: f64) {
        let left = left.clamp(0.0, 1.0) as f32;
        let right = right.clamp(0.0, 1.0) as f32;
        self.left_level_bits
            .store(left.to_bits(), Ordering::Relaxed);
        self.right_level_bits
            .store(right.to_bits(), Ordering::Relaxed);
    }

    /// Возвращает уровни каналов (левый, правый).
    pub fn channel_levels(&self) -> (f64, f64) {
        (
            f32::from_bits(self.left_level_bits.load(Ordering::Relaxed)) as f64,
            f32::from_bits(self.right_level_bits.load(Ordering::Relaxed)) as f64,
        )
    }

    /// Устанавливает уровни каналов записи (0.0..1.0): левый и правый.
    ///
    /// Это ручки «ЗАПИСЬ» магнитофона «Нота»: они задают усиление входного
    /// микрофонного сигнала до записи и VU-метра.
    pub fn set_record_levels(&self, left: f64, right: f64) {
        let left = left.clamp(0.0, 1.0) as f32;
        let right = right.clamp(0.0, 1.0) as f32;
        self.record_left_bits
            .store(left.to_bits(), Ordering::Relaxed);
        self.record_right_bits
            .store(right.to_bits(), Ordering::Relaxed);
    }

    /// Возвращает уровни каналов записи (левый, правый).
    pub fn record_levels(&self) -> (f64, f64) {
        (
            f32::from_bits(self.record_left_bits.load(Ordering::Relaxed)) as f64,
            f32::from_bits(self.record_right_bits.load(Ordering::Relaxed)) as f64,
        )
    }

    /// Идёт ли сейчас запись с микрофона.
    pub fn is_recording(&self) -> bool {
        self.recording.load(Ordering::Acquire)
    }

    /// VU записи (левый, правый) 0.0..1.0 по входному сигналу после
    /// регуляторов «ЗАПИСЬ». Вне записи — нули.
    pub fn record_vu_channels(&self) -> (f32, f32) {
        if !self.is_recording() {
            return (0.0, 0.0);
        }
        let left = f32::from_bits(self.record_meter_l.load(Ordering::Relaxed));
        let right = f32::from_bits(self.record_meter_r.load(Ordering::Relaxed));
        (vu_level(left), vu_level(right))
    }

    /// Забирает итог очередной завершённой записи (один раз).
    pub fn take_recording_result(&self) -> Option<RecordingResult> {
        self.recording_results.lock_ok().pop_front()
    }

    /// Забирает итог очередного сохранения стемов (один раз).
    pub fn take_stem_export_result(&self) -> Option<StemExportResult> {
        self.stem_export_results.lock_ok().pop_front()
    }

    /// Публикует итог фонового сохранения стемов для UI.
    pub(crate) fn finish_stem_export(&self, result: StemExportResult) {
        self.stem_export_results.lock_ok().push_back(result);
    }

    /// Подготавливает состояние к новой записи.
    pub(crate) fn begin_recording(&self) {
        self.record_meter_l.store(0, Ordering::Relaxed);
        self.record_meter_r.store(0, Ordering::Relaxed);
        self.recording.store(true, Ordering::Release);
    }

    /// Завершает запись: публикует итог, сбрасывает флаг и метры.
    pub(crate) fn finish_recording(&self, result: RecordingResult) {
        // Сначала результат, затем снятие флага: UI-цикл, который ждёт по
        // `is_recording()`, гарантированно увидит итог на следующем тике.
        self.recording_results.lock_ok().push_back(result);
        self.recording.store(false, Ordering::Release);
        self.record_meter_l.store(0, Ordering::Relaxed);
        self.record_meter_r.store(0, Ordering::Relaxed);
    }

    /// Текущий темп протяжки (1.0 — обычная скорость).
    pub fn speed(&self) -> f32 {
        f32::from_bits(self.speed_bits.load(Ordering::Relaxed))
    }

    /// Текущая позиция в секундах (с учётом времени от начала воспроизведения).
    ///
    /// Пока звучит голос скретча «винила», часы идут за его фактической
    /// позицией: основной вывод на это время стоит на паузе, а рука ведёт
    /// пластинку переменной скоростью.
    pub fn position_secs(&self) -> f64 {
        let mixer = self
            .effect_mixer
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(position) = mixer.scratch_position() {
            return position;
        }
        drop(mixer);
        self.compute_position()
    }

    /// Вычисляет текущую позицию с учётом прошедшего времени от начала воспроизведения.
    pub(crate) fn compute_position(&self) -> f64 {
        let base = *self.position_secs.lock_ok();
        if self.playing.load(Ordering::Relaxed)
            && !self.paused.load(Ordering::Relaxed)
            && let Some(start) = *self.play_start.lock_ok()
        {
            let elapsed = start.elapsed().as_secs_f64();
            let start_pos = *self.position_at_play_start.lock_ok();
            let dur = *self.duration_secs.lock_ok();
            // Лента на 9,53 см/с проходит вдвое меньше секунд записи за то же
            // реальное время, поэтому темп масштабирует и позицию.
            let travelled = elapsed * self.speed() as f64;
            return (start_pos + travelled).clamp(0.0, dur.max(0.0));
        }
        base
    }

    /// Длительность трека в секундах.
    pub fn duration_secs(&self) -> f64 {
        *self.duration_secs.lock_ok()
    }

    /// Готов ли декодированный буфер скретча для текущего трека.
    ///
    /// Пока буфера нет (декодирование ещё идёт, трек длиннее лимита или не
    /// декодировался), скретч на Windows работает прежним путём через seek.
    pub fn scratch_ready(&self) -> bool {
        let current = self.current_path.lock_ok().clone();
        let cache = self.scratch_cache.lock_ok();
        cache
            .ready
            .as_ref()
            .is_some_and(|(key, _)| current.as_deref() == Some(key.path.as_path()))
    }

    /// Прогресс воспроизведения (0.0..1.0).
    pub fn progress(&self) -> f32 {
        let pos = self.position_secs();
        let dur = self.duration_secs();
        if dur > 0.0 {
            (pos / dur).clamp(0.0, 1.0) as f32
        } else {
            0.0
        }
    }

    /// Перемотка на заданную позицию (секунды). Реально позиционирует декодер.
    pub fn seek_secs(&self, secs: f64) {
        let duration = self.duration_secs.lock_ok().max(0.0);
        let target = secs.clamp(0.0, duration);

        if self.loaded.load(Ordering::Relaxed)
            && let Some(sink) = self.sink.lock_ok().as_ref()
            && let Err(error) = sink.try_seek(Duration::from_secs_f64(target))
        {
            log::warn!("Seek to {target:.2}s failed: {error}");
        }

        *self.position_secs.lock_ok() = target;
        if self.playing.load(Ordering::Relaxed) {
            *self.play_start.lock_ok() = Some(Instant::now());
            *self.position_at_play_start.lock_ok() = target;
        }
        // Перемотка снимает ожидающий «конец»: пользователь мог уйти от него.
        self.track_ended.store(false, Ordering::Release);
        // Перемотка «Ноты» двигает позицию десятки раз в секунду — на уровне
        // `info` такой лог забивал бы файл, поэтому только `debug`.
        log::debug!("Seek: {:.2}s", target);
    }

    // ────────────────────────────────────────────────────────────
    // Тембр (bass/treble + лимитер)
    // ────────────────────────────────────────────────────────────

    /// Установить усиление баса в дБ (−12..+12).
    pub fn set_bass(&self, db: f32) {
        self.tone_params.set_bass(db);
    }

    /// Усиление баса в дБ.
    pub fn bass_db(&self) -> f32 {
        self.tone_params.bass_db()
    }

    /// Установить усиление высоких в дБ (−12..+12).
    pub fn set_treble(&self, db: f32) {
        self.tone_params.set_treble(db);
    }

    /// Усиление высоких в дБ.
    pub fn treble_db(&self) -> f32 {
        self.tone_params.treble_db()
    }

    /// Быстрый снимок тембра: (bass, treble) в дБ.
    pub fn tone_snapshot(&self) -> (f32, f32) {
        self.tone_params.snapshot()
    }

    /// Сбросить тембр в нейтраль (0 дБ).
    pub fn tone_reset_flat(&self) {
        self.tone_params.set_all(0.0, 0.0);
    }

    /// Включает/выключает СШП — шумопонижение магнитофона «Нота».
    ///
    /// `level` — положение регулятора «СШП» (0..1): 1.0 даёт полную кривую
    /// декодера Dolby B (−10 дБ на высоких), 0.0 — прозрачный фильтр.
    /// Параметры lock-free: поток-продюсер пересчитает коэффициенты полки на
    /// ближайшем блоке, трек переоткрывать не нужно.
    pub fn set_noise_reduction(&self, on: bool, level: f64) {
        self.tone_params.set_noise(on, level.clamp(0.0, 1.0) as f32);
    }

    /// Состояние СШП: (включена, глубина 0..1).
    pub fn noise_reduction(&self) -> (bool, f32) {
        (self.tone_params.noise(), self.tone_params.noise_level())
    }

    /// Метаданные текущего трека (кэшированные).
    pub fn track_info(&self) -> TrackInfo {
        self.current_info.lock_ok().clone().unwrap_or_default()
    }

    /// Возвращает сэмплы для спектра (последние N сэмплов, моно, -1.0..1.0).
    ///
    /// Последние `max_samples` моно-сэмплов для спектра. Чтение из lock-free
    /// окна: audio callback ничего не блокирует.
    pub fn spectrum_samples(&self, max_samples: usize) -> Vec<f32> {
        self.spectrum.latest(max_samples)
    }

    /// VU-значение (0.0..1.0), отображённое по шкале −45…+3 дБ.
    ///
    /// Шкала шире «печатной» (−20…+5 дБ на циферблате): типичный RMS трека
    /// около −12 dBFS, и при громкости по умолчанию (0.7) стрелка держится
    /// в середине шкалы. Метр считается после регулятора громкости, поэтому
    /// в тишине и при нулевой громкости стрелка остаётся в покое.
    pub fn vu(&self) -> f32 {
        let (left, right) = self.vu_channels();
        left.max(right)
    }

    /// VU-значения (0.0..1.0) отдельно для левого и правого каналов.
    ///
    /// Используется двухканальным индикатором: каждая стрелка показывает
    /// уровень своего канала, поэтому панорама и стерео-эффекты видны
    /// на обоих приборах независимо.
    pub fn vu_channels(&self) -> (f32, f32) {
        if self.state() != PlaybackState::Playing {
            return (0.0, 0.0);
        }
        let left = f32::from_bits(self.meter_l.load(Ordering::Relaxed));
        let right = f32::from_bits(self.meter_r.load(Ordering::Relaxed));
        (vu_level(left), vu_level(right))
    }
}

impl AudioState {
    /// Создаёт пустое общее состояние без открытого устройства.
    ///
    /// Аудиоустройство здесь ещё не открывается: сначала трек пробует
    /// WASAPI exclusive на нативной частоте файла, и только при неудаче
    /// лениво создаётся обычный shared-поток rodio. Если открыть rodio
    /// сразу, его поток занял бы устройство и мешал exclusive-у.
    pub(crate) fn new() -> Self {
        let output_rate = default_output_rate();
        if let Some(rate) = output_rate {
            info!("Output device sample rate: {rate} Hz");
        } else {
            log::warn!("Could not query output device sample rate; rodio will resample");
        }
        #[cfg(windows)]
        match exclusive::mode() {
            exclusive::OutputMode::Exclusive => info!(
                "WASAPI exclusive output enabled (best quality; WINPLAYER_OUTPUT=shared switches to recording mode)"
            ),
            exclusive::OutputMode::SharedRequested => info!(
                "Recording mode: shared output (WINPLAYER_OUTPUT=shared); OBS captures it natively"
            ),
            exclusive::OutputMode::SharedForCapture => info!(
                "Recording mode: shared output because a capture app is running; OBS captures it natively"
            ),
        }

        let tone = Tone::new(44100, 2);
        let tone_params = tone.params().clone();
        let tone = Arc::new(Mutex::new(tone));

        let volume_bits = Arc::new(AtomicU32::new(0.7f32.to_bits()));
        let dj_volume_bits = Arc::new(AtomicU32::new(0.7f32.to_bits()));
        let balance_bits = Arc::new(AtomicU32::new(0.0f32.to_bits()));
        let left_level_bits = Arc::new(AtomicU32::new(1.0f32.to_bits()));
        let right_level_bits = Arc::new(AtomicU32::new(1.0f32.to_bits()));
        let mut effect_mixer = EffectMixer::new();
        effect_mixer.bind_scratch_controls(
            Arc::clone(&volume_bits),
            Arc::clone(&balance_bits),
            Arc::clone(&left_level_bits),
            Arc::clone(&right_level_bits),
        );
        effect_mixer.bind_dj_scratch_controls(
            Arc::clone(&dj_volume_bits),
            Arc::clone(&balance_bits),
            Arc::clone(&left_level_bits),
            Arc::clone(&right_level_bits),
        );
        let effect_mixer = Arc::new(Mutex::new(effect_mixer));
        let scratch_cache = Arc::new(Mutex::new(ScratchCache::new()));

        AudioState {
            sink: Mutex::new(None),
            stream_handle: Mutex::new(None),

            playing: AtomicBool::new(false),
            paused: AtomicBool::new(true),
            loaded: AtomicBool::new(false),
            opening: AtomicBool::new(false),
            end_reported: AtomicBool::new(false),
            track_ended: AtomicBool::new(false),
            open_failed: AtomicBool::new(false),
            silent: AtomicBool::new(false),

            stem_mode: Arc::new(AtomicU8::new(StemMode::Mix.bits())),
            stem_status: AtomicU8::new(StemStatus::Idle.bits()),
            stem_progress: AtomicU32::new(0.0f32.to_bits()),

            position_secs: Mutex::new(0.0),
            position_at_play_start: Mutex::new(0.0),
            play_start: Mutex::new(None),
            duration_secs: Mutex::new(0.0),
            shared_for_capture: AtomicBool::new(false),

            volume_bits,
            dj_volume_bits,
            balance_bits,
            left_level_bits,
            right_level_bits,
            speed_bits: Arc::new(AtomicU32::new(1.0f32.to_bits())),
            live_speed: Mutex::new(None),
            meter_l: Arc::new(AtomicU32::new(0)),
            meter_r: Arc::new(AtomicU32::new(0)),

            recording: AtomicBool::new(false),
            record_left_bits: Arc::new(AtomicU32::new(1.0f32.to_bits())),
            record_right_bits: Arc::new(AtomicU32::new(1.0f32.to_bits())),
            record_meter_l: Arc::new(AtomicU32::new(0)),
            record_meter_r: Arc::new(AtomicU32::new(0)),
            recording_results: Mutex::new(VecDeque::new()),
            stem_export_results: Mutex::new(VecDeque::new()),

            current_path: Mutex::new(None),
            current_info: Mutex::new(None),

            effect_mixer,
            effect_sink: Mutex::new(None),
            effect_cache: Mutex::new(HashMap::new()),
            scratch_cache,

            spectrum: Arc::new(SpectrumWindow::new(SPECTRUM_WINDOW_SAMPLES)),

            output_rate,

            tone,
            tone_params,
        }
    }
}

/// Активный выход плеера.
///
/// `Exclusive` — bit-perfect WASAPI exclusive на нативной частоте файла
/// (см. модуль [`exclusive`]); `Rodio` — обычный shared-вывод Windows,
/// куда источник попадает через sinc-ресемплер, если частота не совпала.
pub(crate) enum PlayerSink {
    Rodio(Sink),
    #[cfg(windows)]
    Exclusive(exclusive::ExclusiveSink),
}

impl PlayerSink {
    pub(crate) fn play(&self) {
        match self {
            Self::Rodio(sink) => sink.play(),
            #[cfg(windows)]
            Self::Exclusive(sink) => sink.play(),
        }
    }

    pub(crate) fn pause(&self) {
        match self {
            Self::Rodio(sink) => sink.pause(),
            #[cfg(windows)]
            Self::Exclusive(sink) => sink.pause(),
        }
    }

    pub(crate) fn stop(&self) {
        match self {
            Self::Rodio(sink) => sink.stop(),
            #[cfg(windows)]
            Self::Exclusive(sink) => sink.stop(),
        }
    }

    pub(crate) fn empty(&self) -> bool {
        match self {
            Self::Rodio(sink) => sink.empty(),
            #[cfg(windows)]
            Self::Exclusive(sink) => sink.empty(),
        }
    }

    pub(crate) fn try_seek(&self, position: Duration) -> std::result::Result<(), String> {
        match self {
            Self::Rodio(sink) => sink.try_seek(position).map_err(|error| error.to_string()),
            #[cfg(windows)]
            Self::Exclusive(sink) => sink.try_seek(position),
        }
    }

    /// Задержка выходного буфера, мс (нужна для длительности фейд-аута).
    pub(crate) fn latency_ms(&self) -> u64 {
        match self {
            Self::Rodio(_) => 0,
            #[cfg(windows)]
            Self::Exclusive(sink) => sink.latency_ms(),
        }
    }

    /// Выводит ли sink короткие эффекты сам, в своём рендер-цикле.
    ///
    /// Exclusive-поток микширует эффекты вместе с треком, но только пока он
    /// жив. Завершившийся поток (сбой WASAPI, ошибка устройства) уже ничего не
    /// рендерит, поэтому эффектам нужен отдельный shared-sink — иначе щелчки
    /// «Ноты» пропадали бы молча.
    pub(crate) fn renders_effects(&self) -> bool {
        #[cfg(windows)]
        {
            match self {
                Self::Exclusive(sink) => sink.is_alive(),
                Self::Rodio(_) => false,
            }
        }
        #[cfg(not(windows))]
        {
            false
        }
    }
}
