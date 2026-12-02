//! Видео в главном окне и полноэкранный режим.

use super::*;

impl App {
    /// Есть ли в текущем файле видео (или оно ещё открывается) и должен ли
    /// кадр сейчас висеть в поле.
    ///
    /// На выключенном приборе видео не показывается: кадр — такой же элемент
    /// табло, как ЖК-дисплей и спектр, и вместе с ними гаснет при выключении,
    /// чтобы не закрывать анимацию погасания.
    pub(crate) fn video_live(&self) -> bool {
        self.is_power_on() && (self.video.has_video() || self.video.pending())
    }

    /// Гасит видеополе, не трогая открытый файл.
    ///
    /// Вызывается при выключении прибора: кадр исчезает сразу, а не через
    /// [`VIDEO_INTERVAL`], и табло успевает показать анимацию погасания.
    /// Сам декодер остаётся открытым — при включении кадр вернётся на место
    /// (см. [`Self::refresh_video`]).
    pub(crate) fn hide_video(&mut self) {
        self.video_active = false;
        self.video_seq = 0;
        self.video_peek_until = None;
        // Декодер тоже останавливаем: на выключенном приборе незачем читать
        // кадры вперёд. Файл при этом остаётся открытым.
        self.video.set_playing(false);
        if let Some(main) = self.main_mut() {
            main.renderer.set_video_active(false);
            main.renderer.clear_video();
            main.window.request_redraw();
        }
        self.close_video_fullscreen();
    }

    /// Синхронизирует видеополе с аудиочасами: забирает из декодера кадр,
    /// ближайший к текущей позиции звука, и отдаёт его в рендер.
    ///
    /// Возвращает `true`, если на экране что-то изменилось и окно нужно
    /// перерисовать. Вызывается каждый [`VIDEO_INTERVAL`] и только когда
    /// видео действительно есть: без видео приложение не просыпается 60 раз
    /// в секунду зря.
    pub(crate) fn refresh_video(&mut self) -> bool {
        let live = self.video_live();
        let mut redraw = false;
        // Media Foundation не нашла декодер (чаще всего HEVC/H.265 без
        // системного расширения): контейнер открывается, звук играет, а
        // кадров нет. Показываем в поле подсказку, чтобы оно не выглядело
        // пустым, и убираем её при переходе на нормальный файл.
        let codec_missing = self.video.codec_missing();
        if codec_missing != self.video_notice {
            self.video_notice = codec_missing;
            if codec_missing {
                log::warn!(
                    "video: Media Foundation has no decoder for this stream; showing notice"
                );
            }
            if let Some(main) = self.main_mut() {
                main.renderer.set_video_notice(codec_missing.then(|| {
                    VideoNotice {
                        title: "HEVC/H.265: В WINDOWS НЕТ ДЕКОДЕРА".to_owned(),
                        hint: "Установите HEVC Video Extensions из Microsoft Store \
                               или конвертируйте видео в H.264"
                            .to_owned(),
                    }
                }));
                main.window.request_redraw();
            }
            redraw = true;
        }
        if self.video_active != live {
            self.video_active = live;
            log::info!(
                "video: field active={live} (power={}, stream={}, pending={})",
                self.is_power_on(),
                self.video.has_video(),
                self.video.pending()
            );
            if let Some(main) = self.main_mut() {
                if !live {
                    main.renderer.clear_video();
                }
                main.renderer.set_video_active(live);
                main.window.request_redraw();
            }
            if !live {
                self.video_seq = 0;
                self.video_peek_until = None;
                self.close_video_fullscreen();
            }
            redraw = true;
        }
        if !live {
            return redraw;
        }
        // Новый трек ещё открывается (декодер, устройство): позиция звука в
        // этот момент принадлежит прошлому файлу. Синхронизировать по ней
        // видео нельзя — иначе новый декодер получит чужую перемотку и
        // останется без кадров.
        if self.audio.opening() {
            return redraw;
        }

        // Видео без аудиодорожки: звук открыть не удалось, но картинка есть.
        // Подставляем тишину длиной с видео, чтобы у кадра были нормальные
        // часы, перемотка и автопереход. Без этого поле замирало на первом
        // кадре: позицию и конец трека считает аудиопоток.
        if self.video.has_video()
            && !self.video.pending()
            && self.audio.open_failed()
            && !self.silence_requested
            && let (Some(path), Some(duration)) =
                (self.audio.current_path(), self.video.duration_secs())
        {
            log::info!(
                "video: no audio stream in {}; using silent track ({duration:.2}s)",
                path.display()
            );
            self.silence_requested = true;
            self.audio.open_silence(&path, duration);
            if std::mem::take(&mut self.silent_autoplay) {
                self.audio.play();
            }
        }

        let playing = self.audio.state() == AudioPlaybackState::Playing;
        self.video.set_playing(playing);
        let clock = self.audio.position_secs();
        self.video.set_clock(clock);

        // Страховка от рассинхронизации после перемотки, которую не заметил
        // явный вызов `seek`: назад — почти сразу, вперёд — только при
        // отставании больше двух секунд (чтобы медленный декодер не перезапускал
        // очередь бесконечно).
        if playing && self.video_seq > 0 {
            let position = self.video.position_secs();
            if clock + 0.25 < position || clock > position + 2.5 {
                self.video.seek(clock);
            }
        }

        if let Some(frame) = self.video.frame_at(clock)
            && frame.seq != self.video_seq
        {
            self.video_seq = frame.seq;
            if let Some(main) = self.main_mut() {
                main.renderer
                    .set_video_frame(frame.width, frame.height, frame.seq, &frame.pixels);
                main.window.request_redraw();
            }
            if let Some(fullscreen) = self.video_fullscreen.as_mut()
                && fullscreen.seq != frame.seq
            {
                fullscreen.seq = frame.seq;
                fullscreen
                    .surface
                    .set_frame(frame.width, frame.height, frame.seq, &frame.pixels);
                fullscreen.window.request_redraw();
            }
            redraw = true;
        }

        // Страховка: поле активно, а в рендерере кадра нет (поверхность
        // пересоздана, кадр очищен при смене трека). Возвращаем последний
        // показанный кадр — иначе поле остаётся чёрным до следующего
        // декодированного кадра, а после конца файла уже навсегда.
        let lost_main_frame = self
            .main_mut()
            .is_some_and(|main| !main.renderer.has_video_frame());
        if lost_main_frame && let Some(frame) = self.video.last_frame() {
            log::info!(
                "video: last frame restored into the field (seq {})",
                frame.seq
            );
            self.video_seq = frame.seq;
            if let Some(main) = self.main_mut() {
                main.renderer
                    .set_video_frame(frame.width, frame.height, frame.seq, &frame.pixels);
                main.window.request_redraw();
            }
            redraw = true;
        }
        // Полноэкранное окно могло открыться, когда очереди кадров ещё нет
        // (конец файла, только что сделанная перемотка): показываем последний.
        let lost_fullscreen_frame = self
            .video_fullscreen
            .as_ref()
            .is_some_and(|fullscreen| !fullscreen.surface.has_frame());
        if lost_fullscreen_frame
            && let Some(frame) = self.video.last_frame()
            && let Some(fullscreen) = self.video_fullscreen.as_mut()
        {
            fullscreen.seq = frame.seq;
            fullscreen
                .surface
                .set_frame(frame.width, frame.height, frame.seq, &frame.pixels);
            fullscreen.window.request_redraw();
            redraw = true;
        }
        // Состояние поля — в журнал только при изменении: по нему видно,
        // почему кадр пропал (поле активно/скрыто/кадра нет).
        let state = self
            .main_mut()
            .map(|main| main.renderer.video_state())
            .unwrap_or((false, false, false));
        if self.last_video_state != Some(state) {
            self.last_video_state = Some(state);
            log::info!(
                "video: state active={} suppressed={} frame={}",
                state.0,
                state.1,
                state.2
            );
        }
        redraw
    }

    /// Открывает полноэкранное окно с текущим кадром.
    pub(crate) fn open_video_fullscreen(&mut self, event_loop: &ActiveEventLoop) {
        if self.video_fullscreen.is_some() || !self.video.has_video() || !self.is_power_on() {
            return;
        }
        let attributes = Window::default_attributes()
            .with_title("WINPLAYER VIDEO")
            .with_decorations(false)
            .with_resizable(false)
            .with_fullscreen(Some(Fullscreen::Borderless(None)))
            .with_visible(false);
        let window = match event_loop.create_window(attributes) {
            Ok(window) => Arc::new(window),
            Err(error) => {
                log::warn!("video: fullscreen window: {error}");
                return;
            }
        };
        // Кадру полноэкранного окна спрайты скина не нужны: поверх него
        // рисуется только оверлей, его PNG лежат в отдельной папке.
        let controls_dir = self.assets.join(video_controls_dir());
        match VideoSurface::new(&self.gpu, window.clone(), &controls_dir) {
            Ok(mut surface) => {
                // Первый кадр показываем сразу, не дожидаясь следующего тика.
                // Если очереди кадров ещё нет (конец файла, перемотка), берём
                // последний показанный — иначе окно открылось бы чёрным.
                let clock = self.audio.position_secs();
                let first = self
                    .video
                    .frame_at(clock)
                    .or_else(|| self.video.last_frame());
                if let Some(frame) = first {
                    surface.set_frame(frame.width, frame.height, frame.seq, &frame.pixels);
                    window.request_redraw();
                    self.video_fullscreen = Some(FullscreenVideo {
                        window,
                        surface,
                        seq: frame.seq,
                    });
                } else {
                    self.video_fullscreen = Some(FullscreenVideo {
                        window,
                        surface,
                        seq: 0,
                    });
                }
                if let Some(fullscreen) = self.video_fullscreen.as_mut() {
                    fullscreen.window.set_visible(true);
                    raise_window_topmost(&fullscreen.window);
                    fullscreen.window.request_redraw();
                }
                self.fullscreen_click = None;
                self.fullscreen_seeking = false;
                self.fullscreen_volume_dragging = false;
                self.last_fullscreen_tick = Instant::now();
                self.fullscreen_controls_until = Some(Instant::now() + FULLSCREEN_CONTROLS_HIDE);
                self.sync_fullscreen_controls();
                if let Some(fullscreen) = self.video_fullscreen.as_mut() {
                    // На входе управление показывается на несколько секунд,
                    // а затем прячется вместе с курсором — как в WMP.
                    fullscreen.surface.set_controls_visible(true);
                    fullscreen.window.request_redraw();
                }
                self.set_fullscreen_cursor_visible(true);
                // `winit` не отдаёт текущую позицию курсора для нового окна
                // (она приходит только событием `CursorMoved`), поэтому
                // стартуем из центра: там заведомо нет элементов управления.
                if let Some(fullscreen) = self.video_fullscreen.as_ref() {
                    let size = fullscreen.window.inner_size();
                    self.fullscreen_cursor =
                        PhysicalPosition::new(size.width as f64 * 0.5, size.height as f64 * 0.5);
                    if let Some(fullscreen) = self.video_fullscreen.as_mut() {
                        fullscreen
                            .surface
                            .set_controls_hover(self.fullscreen_cursor);
                    }
                }
                log::info!("video: fullscreen opened");
            }
            Err(error) => log::warn!("video: fullscreen surface: {error:#}"),
        }
    }

    /// Закрывает полноэкранное окно видео.
    pub(crate) fn close_video_fullscreen(&mut self) {
        self.fullscreen_click = None;
        self.fullscreen_seeking = false;
        self.fullscreen_volume_dragging = false;
        self.fullscreen_controls_until = None;
        self.fullscreen_cursor_visible = true;
        if self.video_fullscreen.take().is_some() {
            log::info!("video: fullscreen closed");
        }
    }

    /// Проверяет, что левый клик по видеополю — второй в двойном клике.
    ///
    /// `winit` не сообщает click count, поэтому пара кликов распознаётся по
    /// времени и смещению курсора. Первый клик запоминается, второй стирает
    /// запись: тройной клик не должен открывать окно ещё раз.
    pub(crate) fn video_double_click(&mut self, window_id: WindowId) -> bool {
        let Some((kind, in_video, cursor)) = self.state_mut(window_id).map(|state| {
            (
                state.kind,
                state.renderer.video_at(state.cursor),
                state.cursor,
            )
        }) else {
            return false;
        };
        if kind != WindowKind::Main || !in_video || !self.video.has_video() || !self.is_power_on() {
            self.video_click = None;
            return false;
        }
        let now = Instant::now();
        let double = self.video_click.is_some_and(|(time, position)| {
            now.duration_since(time) <= DOUBLE_CLICK_DELAY
                && (cursor.x - position.x).abs() <= DOUBLE_CLICK_DISTANCE
                && (cursor.y - position.y).abs() <= DOUBLE_CLICK_DISTANCE
        });
        self.video_click = if double { None } else { Some((now, cursor)) };
        double
    }

    /// Передаёт оверлею актуальные play/pause, позицию, длительность, громкость
    /// и название.
    pub(crate) fn sync_fullscreen_controls(&mut self) {
        let playing = self.audio.state() == AudioPlaybackState::Playing;
        let position = self.audio.position_secs();
        let duration = self.audio.duration_secs();
        let volume = self.audio.volume() as f32;
        let title = self.audio.track_info().display_title();
        if let Some(fullscreen) = self.video_fullscreen.as_mut() {
            fullscreen
                .surface
                .set_controls(playing, position, duration, volume, &title);
        }
    }

    /// Показывает (`true`) или прячет (`false`) курсор полноэкранного окна.
    ///
    /// Состояние запоминается: `CursorMoved` приходит десятки раз в секунду и
    /// системный вызов на каждое событие не нужен.
    pub(crate) fn set_fullscreen_cursor_visible(&mut self, visible: bool) {
        if self.fullscreen_cursor_visible == visible {
            return;
        }
        self.fullscreen_cursor_visible = visible;
        if let Some(fullscreen) = self.video_fullscreen.as_mut() {
            fullscreen.window.set_cursor_visible(visible);
        }
    }

    /// Показывает управление полноэкранного видео.
    ///
    /// `keep_open` — курсор стоит над элементами управления: таймер скрытия не
    /// запускается, пока курсор не уйдёт. Иначе управление живёт
    /// [`FULLSCREEN_CONTROLS_HIDE`] после последнего движения.
    pub(crate) fn reveal_fullscreen_controls(&mut self, keep_open: bool) {
        if let Some(fullscreen) = self.video_fullscreen.as_mut() {
            fullscreen.surface.set_controls_visible(true);
            fullscreen.window.request_redraw();
        }
        self.set_fullscreen_cursor_visible(true);
        self.fullscreen_controls_until = if keep_open {
            None
        } else {
            Some(Instant::now() + FULLSCREEN_CONTROLS_HIDE)
        };
    }

    /// Прячет управление полноэкранного видео и курсор.
    ///
    /// Курсор гаснет везде, а не только в нижней зоне: после 1,5 с без
    /// движения указатель не должен висеть над кадром. Любое движение мыши
    /// возвращает его (`update_fullscreen_pointer`), а управление по-прежнему
    /// всплывает только в нижней зоне.
    pub(crate) fn hide_fullscreen_controls(&mut self) {
        if let Some(fullscreen) = self.video_fullscreen.as_mut() {
            fullscreen.surface.set_controls_visible(false);
            fullscreen.window.request_redraw();
        }
        self.set_fullscreen_cursor_visible(false);
        self.fullscreen_controls_until = None;
    }

    /// Перематывает полноэкранное видео в долю длительности `fraction`.
    pub(crate) fn seek_fullscreen_to(&mut self, fraction: f32) {
        if !self.is_power_on() || !self.audio.has_track() {
            return;
        }
        let duration = self.audio.duration_secs();
        if duration <= 0.0 {
            return;
        }
        let target = (fraction.clamp(0.0, 1.0) as f64 * duration).clamp(0.0, duration);
        self.audio.seek_secs(target);
        self.video.seek(target);
        self.last_seek = Instant::now();
        if let Some(main) = self.main_mut() {
            main.renderer.set_seek_from_audio(target, duration);
            main.window.request_redraw();
        }
        self.sync_fullscreen_controls();
        if let Some(fullscreen) = self.video_fullscreen.as_mut() {
            fullscreen.window.request_redraw();
        }
    }

    /// Меняет громкость из полноэкранного оверлея.
    ///
    /// Главное окно тоже обновляется: `set_mix_from_audio` перерисовывает
    /// сегменты VOL LVL, чтобы после выхода из видео показания совпадали.
    pub(crate) fn set_fullscreen_volume(&mut self, volume: f32) {
        let volume = f64::from(volume.clamp(0.0, 1.0));
        self.audio.set_volume(volume);
        let balance = self.audio.balance();
        if let Some(main) = self.main_mut() {
            main.renderer.set_mix_from_audio(volume, balance);
            main.window.request_redraw();
        }
        self.last_volume = Some(volume);
        self.sync_fullscreen_controls();
        if let Some(fullscreen) = self.video_fullscreen.as_mut() {
            fullscreen.window.request_redraw();
        }
    }

    /// Движение курсора в полноэкранном окне: всплытие, подсветка, перетаскивание.
    pub(crate) fn update_fullscreen_pointer(&mut self, position: PhysicalPosition<f64>) {
        self.fullscreen_cursor = position;
        let mut seek = None;
        let mut volume = None;
        let now = Instant::now();
        {
            let Some(fullscreen) = self.video_fullscreen.as_mut() else {
                return;
            };
            let size = fullscreen.window.inner_size();
            let hit = fullscreen.surface.controls_hit(position);
            let over_controls = hit.is_some();
            let in_zone = position.y >= size.height as f64 * FULLSCREEN_CONTROLS_ZONE;
            let hover_changed = fullscreen.surface.set_controls_hover(position);
            if self.fullscreen_seeking {
                seek = Some(fullscreen.surface.controls_seek_fraction(position.x));
            }
            if self.fullscreen_volume_dragging {
                volume = Some(fullscreen.surface.controls_volume_fraction(position.x));
            }
            if in_zone
                || over_controls
                || self.fullscreen_seeking
                || self.fullscreen_volume_dragging
            {
                fullscreen.surface.set_controls_visible(true);
                fullscreen.window.request_redraw();
                self.fullscreen_controls_until = if over_controls
                    || self.fullscreen_seeking
                    || self.fullscreen_volume_dragging
                {
                    None
                } else {
                    Some(now + FULLSCREEN_CONTROLS_HIDE)
                };
            } else {
                if self.fullscreen_controls_until.is_none() {
                    self.fullscreen_controls_until = Some(now + FULLSCREEN_CONTROLS_HIDE);
                }
                if hover_changed {
                    fullscreen.window.request_redraw();
                }
            }
        }
        // Курсор виден в любой точке кадра: управление всплывает только в
        // нижней зоне, но сам указатель вне её пропадать не должен.
        self.set_fullscreen_cursor_visible(true);
        if let Some(fraction) = seek {
            self.seek_fullscreen_to(fraction);
        }
        if let Some(fraction) = volume {
            self.set_fullscreen_volume(fraction);
        }
    }

    /// События полноэкранного окна видео.
    pub(crate) fn fullscreen_event(&mut self, _event_loop: &ActiveEventLoop, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => self.close_video_fullscreen(),
            WindowEvent::Resized(size) => {
                if let Some(fullscreen) = self.video_fullscreen.as_mut() {
                    fullscreen.surface.resize(size);
                    fullscreen.window.request_redraw();
                }
            }
            WindowEvent::RedrawRequested => {
                if let Some(fullscreen) = self.video_fullscreen.as_mut()
                    && let Err(error) = fullscreen.surface.render()
                {
                    log::warn!("video: fullscreen render failed: {error:?}");
                }
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if event.state != ElementState::Pressed {
                    return;
                }
                match event.logical_key {
                    Key::Named(NamedKey::Escape) => self.close_video_fullscreen(),
                    Key::Named(NamedKey::Space) => {
                        self.toggle_pause();
                        self.sync_fullscreen_controls();
                        self.reveal_fullscreen_controls(false);
                    }
                    Key::Named(NamedKey::ArrowRight) => {
                        let duration = self.audio.duration_secs();
                        self.seek_by(duration * 0.02);
                        self.sync_fullscreen_controls();
                        self.reveal_fullscreen_controls(false);
                    }
                    Key::Named(NamedKey::ArrowLeft) => {
                        let duration = self.audio.duration_secs();
                        self.seek_by(-duration * 0.02);
                        self.sync_fullscreen_controls();
                        self.reveal_fullscreen_controls(false);
                    }
                    Key::Named(NamedKey::ArrowUp) => {
                        let volume = self.audio.volume() as f32 + VOLUME_STEP;
                        self.set_fullscreen_volume(volume);
                        self.reveal_fullscreen_controls(false);
                    }
                    Key::Named(NamedKey::ArrowDown) => {
                        let volume = self.audio.volume() as f32 - VOLUME_STEP;
                        self.set_fullscreen_volume(volume);
                        self.reveal_fullscreen_controls(false);
                    }
                    _ => {}
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                let pointer = self
                    .video_fullscreen
                    .as_ref()
                    .and_then(|fullscreen| fullscreen.surface.controls_hit(position))
                    .is_some();
                if let Some(fullscreen) = self.video_fullscreen.as_mut() {
                    fullscreen.window.set_cursor(if pointer {
                        CursorIcon::Pointer
                    } else {
                        CursorIcon::Default
                    });
                }
                self.update_fullscreen_pointer(position);
            }
            WindowEvent::CursorLeft { .. } => {
                if !self.fullscreen_seeking && !self.fullscreen_volume_dragging {
                    self.hide_fullscreen_controls();
                }
            }
            // Выход — такой же двойной клик левой кнопкой, как и вход.
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } => {
                let cursor = self.fullscreen_cursor;
                let hit = self
                    .video_fullscreen
                    .as_ref()
                    .and_then(|fullscreen| fullscreen.surface.controls_hit(cursor));
                if let Some(hit) = hit {
                    match hit {
                        VideoControlHit::PlayPause => {
                            self.toggle_pause();
                            self.sync_fullscreen_controls();
                            self.reveal_fullscreen_controls(true);
                        }
                        VideoControlHit::Previous => {
                            self.previous_track();
                            self.sync_fullscreen_controls();
                            self.reveal_fullscreen_controls(true);
                        }
                        VideoControlHit::Next => {
                            self.next_track();
                            self.sync_fullscreen_controls();
                            self.reveal_fullscreen_controls(true);
                        }
                        VideoControlHit::Seek(fraction) => {
                            self.fullscreen_seeking = true;
                            self.fullscreen_controls_until = None;
                            if let Some(fullscreen) = self.video_fullscreen.as_mut() {
                                fullscreen.surface.set_controls_dragging(true);
                                fullscreen.window.request_redraw();
                            }
                            self.seek_fullscreen_to(fraction);
                        }
                        VideoControlHit::Volume(fraction) => {
                            self.fullscreen_volume_dragging = true;
                            self.fullscreen_controls_until = None;
                            if let Some(fullscreen) = self.video_fullscreen.as_mut() {
                                fullscreen.surface.set_controls_volume_dragging(true);
                                fullscreen.window.request_redraw();
                            }
                            self.set_fullscreen_volume(fraction);
                        }
                    }
                    return;
                }
                let now = Instant::now();
                let double = self.fullscreen_click.is_some_and(|(time, position)| {
                    now.duration_since(time) <= DOUBLE_CLICK_DELAY
                        && (cursor.x - position.x).abs() <= DOUBLE_CLICK_DISTANCE
                        && (cursor.y - position.y).abs() <= DOUBLE_CLICK_DISTANCE
                });
                self.fullscreen_click = if double { None } else { Some((now, cursor)) };
                if double {
                    self.close_video_fullscreen();
                }
            }
            WindowEvent::MouseInput {
                state: ElementState::Released,
                button: MouseButton::Left,
                ..
            } if self.fullscreen_seeking => {
                self.fullscreen_seeking = false;
                if let Some(fullscreen) = self.video_fullscreen.as_mut() {
                    fullscreen.surface.set_controls_dragging(false);
                    fullscreen.window.request_redraw();
                }
                self.fullscreen_controls_until = Some(Instant::now() + FULLSCREEN_CONTROLS_HIDE);
            }
            WindowEvent::MouseInput {
                state: ElementState::Released,
                button: MouseButton::Left,
                ..
            } if self.fullscreen_volume_dragging => {
                self.fullscreen_volume_dragging = false;
                if let Some(fullscreen) = self.video_fullscreen.as_mut() {
                    fullscreen.surface.set_controls_volume_dragging(false);
                    fullscreen.window.request_redraw();
                }
                self.fullscreen_controls_until = Some(Instant::now() + FULLSCREEN_CONTROLS_HIDE);
            }
            _ => {}
        }
    }

    /// Прячет кадр видео на [`VIDEO_PEEK`], чтобы были видны показания
    /// громкости и баланса. Текстура кадра при этом не выбрасывается:
    /// декодер продолжает обновлять её, и по истечении паузы кадр
    /// возвращается без мигания.
    pub(crate) fn peek_video(&mut self) {
        if !self.video_active {
            return;
        }
        if self.video_peek_until.is_none() {
            log::info!("video: peek, show volume/balance instead of the frame");
        }
        self.video_peek_until = Some(Instant::now() + VIDEO_PEEK);
        if let Some(main) = self.main_mut() {
            main.renderer.set_video_suppressed(true);
            main.window.request_redraw();
        }
    }
}
