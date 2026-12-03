//! System Media Transport Controls (SMTC) — системный оверлей Windows.
//!
//! Оверлей появляется при нажатии мультимедийных клавиш и показывает текущий
//! трек; его кнопки Play/Pause/Stop/Next/Previous и полоса перемотки должны
//! управлять плеером. SMTC привязывается к HWND главного окна через
//! `ISystemMediaTransportControlsInterop`: обычный `GetForCurrentView`
//! предназначен для UWP-приложений и в классическом WINPLAYER не работает.
//!
//! WinRT может быть недоступен (старая версия Windows, политика, сбой
//! инициализации COM). В этом случае [`Smtc::new`] возвращает `None`, а плеер
//! продолжает работать без системного оверлея — это не фатальная ошибка.

use std::time::{Duration, Instant};

use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Media::{
    MediaPlaybackAutoRepeatMode, MediaPlaybackStatus, MediaPlaybackType,
    PlaybackPositionChangeRequestedEventArgs, SystemMediaTransportControls,
    SystemMediaTransportControlsButton, SystemMediaTransportControlsButtonPressedEventArgs,
    SystemMediaTransportControlsTimelineProperties,
};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::WinRT::{
    ISystemMediaTransportControlsInterop, RO_INIT_SINGLETHREADED, RoInitialize,
};
use windows::core::{HSTRING, Result as WinResult};
use winit::event_loop::EventLoopProxy;

use wp_audio::{PlaybackState as AudioPlaybackState, RepeatMode};

use crate::{AppEvent, MediaControl};

/// Минимальный шаг позиции, после которого таймлайн оверлея обновляется.
///
/// Windows сама интерполирует позицию между обновлениями, поэтому слать её
/// 4 раза в секунду (как тикают часы плеера) не нужно: достаточно половины
/// секунды, а на паузе — только явные изменения (seek/смена трека).
const POSITION_STEP_SECS: f64 = 0.5;

/// Длительность в 100-нс тиках WinRT (`TimeSpan`).
const TICKS_PER_SEC: f64 = 10_000_000.0;

/// Обёртка над `SystemMediaTransportControls`.
pub(crate) struct Smtc {
    controls: SystemMediaTransportControls,
    /// Ключ уже отправленных метаданных (`название + исполнитель`): оверлей
    /// обновляется только при смене трека, а не на каждом тике.
    last_track: Option<String>,
    /// Последняя отправленная позиция и длительность, секунды. `-1` — позиция
    /// ещё не отправлялась (после смены трека таймлайн нужно заполнить заново).
    last_position: f64,
    last_duration: f64,
    /// Последний отправленный статус (`.0` значения `MediaPlaybackStatus`).
    last_status: Option<i32>,
    last_shuffle: Option<bool>,
    last_repeat: Option<RepeatMode>,
    /// Когда таймлайн отправлялся в последний раз: страховка от слишком
    /// частых обновлений при коротких треках и перемотке.
    last_timeline_update: Instant,
}

impl Smtc {
    /// Создаёт SMTC для главного окна `hwnd`.
    ///
    /// `proxy` нужен обработчикам WinRT: они вызываются системой на её потоке,
    /// поэтому команды не применяются напрямую, а отправляются в цикл событий
    /// winit как [`AppEvent::MediaControl`].
    pub(crate) fn new(hwnd: isize, proxy: EventLoopProxy<AppEvent>) -> Option<Self> {
        // WinRT требует инициализированного COM-апартамента. winit/OLE обычно
        // уже подняли STA, и повторный `RoInitialize` вернёт ошибку — это
        // нормально, апартамент уже готов к работе.
        unsafe {
            let _ = RoInitialize(RO_INIT_SINGLETHREADED);
        }

        let hwnd = HWND(hwnd as *mut core::ffi::c_void);
        let interop: ISystemMediaTransportControlsInterop = match windows::core::factory::<
            SystemMediaTransportControls,
            ISystemMediaTransportControlsInterop,
        >() {
            Ok(interop) => interop,
            Err(error) => {
                log::warn!("SMTC: интерфейс недоступен: {error}");
                return None;
            }
        };
        let controls: SystemMediaTransportControls = match unsafe { interop.GetForWindow(hwnd) } {
            Ok(controls) => controls,
            Err(error) => {
                log::warn!("SMTC: GetForWindow завершился ошибкой: {error}");
                return None;
            }
        };

        // Включаем оверлей и все кнопки, которые умеет плеер.
        let enabled = [
            controls.SetIsEnabled(true),
            controls.SetIsPlayEnabled(true),
            controls.SetIsPauseEnabled(true),
            controls.SetIsStopEnabled(true),
            controls.SetIsPreviousEnabled(true),
            controls.SetIsNextEnabled(true),
        ];
        for result in enabled {
            if let Err(error) = result {
                log::debug!("SMTC: настройка кнопок: {error}");
            }
        }

        let button_proxy = proxy.clone();
        let button_handler = TypedEventHandler::<
            SystemMediaTransportControls,
            SystemMediaTransportControlsButtonPressedEventArgs,
        >::new(move |_sender, args| {
            if let Some(args) = args.as_ref()
                && let Ok(button) = args.Button()
                && let Some(command) = button_command(button)
            {
                let _ = button_proxy.send_event(AppEvent::MediaControl(command));
            }
            Ok(())
        });
        if let Err(error) = controls.ButtonPressed(&button_handler) {
            log::warn!("SMTC: не удалось подписаться на кнопки: {error}");
        }

        // Полоса перемотки в оверлее: Windows присылает запрошенную позицию.
        let seek_proxy = proxy;
        let seek_handler = TypedEventHandler::<
            SystemMediaTransportControls,
            PlaybackPositionChangeRequestedEventArgs,
        >::new(move |_sender, args| {
            if let Some(args) = args.as_ref()
                && let Ok(position) = args.RequestedPlaybackPosition()
            {
                let secs = position.Duration as f64 / TICKS_PER_SEC;
                let _ = seek_proxy.send_event(AppEvent::MediaControl(MediaControl::Seek(secs)));
            }
            Ok(())
        });
        if let Err(error) = controls.PlaybackPositionChangeRequested(&seek_handler) {
            // Интерфейс ISystemMediaTransportControls2 есть не везде; без него
            // оверлей просто не покажет полосу перемотки.
            log::debug!("SMTC: перемотка в оверлее недоступна: {error}");
        }

        log::info!("SMTC: системный оверлей подключён");
        Some(Self {
            controls,
            last_track: None,
            last_position: -1.0,
            last_duration: 0.0,
            last_status: None,
            last_shuffle: None,
            last_repeat: None,
            last_timeline_update: Instant::now(),
        })
    }

    /// Обновляет название/исполнителя и длительность текущего трека.
    pub(crate) fn update_track(&mut self, title: &str, artist: Option<&str>, duration: f64) {
        // Пустое название — не трек, а очищенная «дека»: метаданные не шлём.
        if title.is_empty() {
            self.clear();
            return;
        }
        let key = format!("{title}\u{1}{}", artist.unwrap_or_default());
        if self.last_track.as_deref() == Some(key.as_str()) {
            return;
        }
        self.last_track = Some(key);
        if let Err(error) = self.fill_metadata(title, artist) {
            log::warn!("SMTC: не удалось обновить метаданные: {error}");
        }
        // Новый трек — новый таймлайн: даже нулевая позиция должна уйти в
        // оверлей, иначе он покажет длительность прошлого файла.
        self.last_position = -1.0;
        self.last_duration = 0.0;
        self.update_timeline(0.0, duration);
    }

    /// Сообщает оверлею состояние воспроизведения.
    pub(crate) fn set_status(&mut self, state: AudioPlaybackState) {
        let status = match state {
            AudioPlaybackState::Playing => MediaPlaybackStatus::Playing,
            AudioPlaybackState::Paused => MediaPlaybackStatus::Paused,
            AudioPlaybackState::Stopped => MediaPlaybackStatus::Stopped,
        };
        if self.last_status == Some(status.0) {
            return;
        }
        self.last_status = Some(status.0);
        if let Err(error) = self.controls.SetPlaybackStatus(status) {
            log::warn!("SMTC: не удалось сменить статус: {error}");
        }
    }

    /// Обновляет позицию на полосе перемотки (с троттлингом).
    pub(crate) fn update_position(&mut self, position: f64, duration: f64) {
        let duration_changed = (self.last_duration - duration).abs() > 0.01;
        let moved = (self.last_position - position).abs() >= POSITION_STEP_SECS;
        if !moved && !duration_changed {
            return;
        }
        self.update_timeline(position, duration);
    }

    /// Синхронизирует RANDOM со случайным порядком в оверлее.
    pub(crate) fn set_shuffle(&mut self, shuffle: bool) {
        if self.last_shuffle == Some(shuffle) {
            return;
        }
        self.last_shuffle = Some(shuffle);
        if let Err(error) = self.controls.SetShuffleEnabled(shuffle) {
            log::debug!("SMTC: shuffle недоступен: {error}");
        }
    }

    /// Синхронизирует REPEAT с режимом повтора оверлея.
    pub(crate) fn set_repeat(&mut self, mode: RepeatMode) {
        if self.last_repeat == Some(mode) {
            return;
        }
        self.last_repeat = Some(mode);
        let repeat = match mode {
            RepeatMode::Off => MediaPlaybackAutoRepeatMode::None,
            RepeatMode::All => MediaPlaybackAutoRepeatMode::List,
            RepeatMode::One => MediaPlaybackAutoRepeatMode::Track,
        };
        if let Err(error) = self.controls.SetAutoRepeatMode(repeat) {
            log::debug!("SMTC: repeat недоступен: {error}");
        }
    }

    /// Убирает трек из оверлея (плейлист очищен, воспроизводить нечего).
    pub(crate) fn clear(&mut self) {
        if self.last_track.is_none() {
            return;
        }
        self.last_track = None;
        self.last_position = -1.0;
        self.last_duration = 0.0;
        if let Ok(updater) = self.controls.DisplayUpdater() {
            if let Err(error) = updater.ClearAll() {
                log::debug!("SMTC: ClearAll: {error}");
            }
            if let Err(error) = updater.Update() {
                log::debug!("SMTC: Update после ClearAll: {error}");
            }
        }
        self.set_status(AudioPlaybackState::Stopped);
    }

    fn fill_metadata(&self, title: &str, artist: Option<&str>) -> WinResult<()> {
        let updater = self.controls.DisplayUpdater()?;
        updater.SetType(MediaPlaybackType::Music)?;
        let music = updater.MusicProperties()?;
        music.SetTitle(&HSTRING::from(title))?;
        music.SetArtist(&HSTRING::from(artist.unwrap_or_default()))?;
        updater.Update()?;
        Ok(())
    }

    fn update_timeline(&mut self, position: f64, duration: f64) {
        // Таймлайн не должен уходить чаще, чем раз в 200 мс: перемотка
        // дергает его при каждом шаге, а Windows интерполирует сама.
        if self.last_timeline_update.elapsed() < Duration::from_millis(200)
            && (self.last_position - position).abs() < POSITION_STEP_SECS
        {
            return;
        }
        let duration = if duration.is_finite() && duration > 0.0 {
            duration
        } else {
            0.0
        };
        let position = if position.is_finite() {
            position.clamp(0.0, duration)
        } else {
            0.0
        };
        let Ok(timeline) = SystemMediaTransportControlsTimelineProperties::new() else {
            log::debug!("SMTC: не удалось создать таймлайн");
            return;
        };
        let ticks = |secs: f64| TimeSpan {
            Duration: (secs * TICKS_PER_SEC).round() as i64,
        };
        let _ = timeline.SetStartTime(ticks(0.0));
        let _ = timeline.SetEndTime(ticks(duration));
        let _ = timeline.SetMinSeekTime(ticks(0.0));
        let _ = timeline.SetMaxSeekTime(ticks(duration));
        let _ = timeline.SetPosition(ticks(position));
        if let Err(error) = self.controls.UpdateTimelineProperties(&timeline) {
            log::debug!("SMTC: UpdateTimelineProperties: {error}");
            return;
        }
        self.last_position = position;
        self.last_duration = duration;
        self.last_timeline_update = Instant::now();
    }
}

/// Переводит кнопку оверлея в команду плеера.
fn button_command(button: SystemMediaTransportControlsButton) -> Option<MediaControl> {
    if button == SystemMediaTransportControlsButton::Play {
        Some(MediaControl::Play)
    } else if button == SystemMediaTransportControlsButton::Pause {
        Some(MediaControl::Pause)
    } else if button == SystemMediaTransportControlsButton::Stop {
        Some(MediaControl::Stop)
    } else if button == SystemMediaTransportControlsButton::Next {
        Some(MediaControl::Next)
    } else if button == SystemMediaTransportControlsButton::Previous {
        Some(MediaControl::Previous)
    } else {
        None
    }
}
