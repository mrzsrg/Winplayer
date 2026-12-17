//! Показания с аудиодвижка: трек, громкость, баланс, тембр.

use super::*;

impl Renderer {
    /// Позиция текущего трека для панели времени плейлиста.
    ///
    /// Текст перерисовывается только при смене секунды: часы обновляются
    /// каждые 250 мс, а полная растеризация текстового слоя — операция
    /// заметно более дорогая, чем сравнение целого числа.
    pub fn set_playlist_position(&mut self, position_secs: f64) -> bool {
        if self.kind != WindowKind::Playlist {
            return false;
        }
        let seconds = position_secs.max(0.0) as u32;
        if self.display.time_seconds == seconds {
            return false;
        }
        self.display.time_seconds = seconds;
        self.rebuild_text();
        true
    }

    /// Синхронизирует позицию seek и время из реального аудио.
    ///
    /// Пересборка спрайтов — самая дорогая часть синхронизации, поэтому при
    /// неизменных значениях (пауза, стоп) она пропускается: часы обновляются
    /// 4 раза в секунду, и лишние проходы по списку спрайтов никому не нужны.
    ///
    /// Возвращает `true`, если показания действительно изменились.
    pub fn set_seek_from_audio(&mut self, pos_secs: f64, dur_secs: f64) -> bool {
        if self.kind != WindowKind::Main {
            return false;
        }
        let seek = if dur_secs > 0.0 {
            (pos_secs / dur_secs).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };
        let seconds = pos_secs as u32;
        if self.display.seek == seek && self.display.time_seconds == seconds {
            return false;
        }
        self.display.seek = seek;
        self.display.time_seconds = seconds;
        self.rebuild_sprites();
        true
    }

    /// Синхронизирует громкость/баланс из реального аудио.
    ///
    /// Возвращает `true`, если показания действительно изменились.
    pub fn set_mix_from_audio(&mut self, volume: f64, balance: f64) -> bool {
        if self.kind != WindowKind::Main {
            return false;
        }
        let volume = volume.clamp(0.0, 1.0) as f32;
        let balance = (balance * 0.5 + 0.5).clamp(0.0, 1.0) as f32;
        if self.display.volume == volume && self.display.balance == balance {
            return false;
        }
        self.display.volume = volume;
        self.display.balance = balance;
        self.rebuild_sprites();
        true
    }

    /// Синхронизирует тембр (бас/высокие) из аудиодвижка.
    pub fn set_tone_from_audio(&mut self, bass_db: f64, treble_db: f64) {
        if self.kind != WindowKind::Main {
            return;
        }
        self.display.bass_db = bass_db as f32;
        self.display.treble_db = treble_db as f32;
    }

    /// Информация о текущем треке: формат, битрейт, частота, каналы.
    pub fn set_track_info(
        &mut self,
        format: &str,
        bitrate_kbps: u16,
        sample_rate_hz: u32,
        channels: u16,
    ) {
        let changed = self.display.format != format
            || self.display.bitrate_kbps != bitrate_kbps
            || self.display.sample_rate_hz != sample_rate_hz
            || self.display.channels != channels;
        if !changed {
            return;
        }
        self.display.format = format.to_uppercase();
        self.display.bitrate_kbps = bitrate_kbps;
        self.display.sample_rate_hz = sample_rate_hz;
        self.display.sample_rate_khz = ((sample_rate_hz as f32 / 1000.0).round() as u16).min(999);
        self.display.channels = channels;
        self.text_dirty = true;
        self.rebuild_sprites();
        self.rebuild_text();
    }

    /// Устанавливает текст бегущей строки.
    pub fn set_ticker_text(&mut self, text: &str) {
        if self.kind != WindowKind::Main {
            return;
        }
        if let Some(ticker) = self.ticker.as_mut() {
            ticker.set_text(text);
        }
        self.rebuild_ticker();
    }

    /// Обновляет состояние транспорта (для всех окон).
    ///
    /// Возвращает `true`, если состояние изменилось и спрайты пересобраны.
    pub fn set_playback(&mut self, state: PlaybackState) -> bool {
        if self.playback == state {
            return false;
        }
        self.playback = state;
        if state == PlaybackState::Stopped {
            self.display.spectrum = [0.0; SPECTRUM_COLS];
            self.display.vu_left = 0.0;
            self.display.vu_right = 0.0;
        }
        if state == PlaybackState::Playing
            && self.vinyl.as_ref().is_some_and(|vinyl| vinyl.tonearm_cue)
        {
            // Транспорт подтвердил воспроизведение: запрошенный запуск
            // «винила» отслужил — тонарм держится на пластинке уже по
            // самому состоянию проигрывания.
            if let Some(vinyl) = self.vinyl.as_mut() {
                vinyl.tonearm_cue = false;
            }
        }
        self.rebuild_sprites();
        true
    }

    /// Обновляет спектр и стрелки индикатора из аудиосэмплов.
    ///
    /// Возвращает `true`, если картинка изменилась и окно нужно перерисовать.
    /// При воспроизведении значения меняются каждый кадр, а после паузы или
    /// остановки стрелки плавно доезжают до позиции покоя — дальше обновления
    /// прекращаются, и окно перестаёт просыпаться на каждом кадре.
    pub fn update_audio_spectrum(&mut self, samples: &[f32], vu_left: f32, vu_right: f32) -> bool {
        if self.kind != WindowKind::Main {
            return false;
        }
        if self.power != PowerState::On {
            // Пока прибор не включён (или уже гаснет), сигнал не показываем:
            // спектр гаснет, а стрелками управляет анимация питания.
            let changed = self.display.vu_left != VU_REST || self.display.vu_right != VU_REST;
            self.display.spectrum = [0.0; SPECTRUM_COLS];
            self.display.vu_left = VU_REST;
            self.display.vu_right = VU_REST;
            if changed {
                self.rebuild_sprites();
            }
            return changed;
        }
        if self.playback != PlaybackState::Playing || samples.is_empty() {
            // В режиме STOP/PAUSE (и без сэмплов) стрелки плавно падают к покою.
            let left = (self.display.vu_left * VU_RELEASE).max(VU_REST);
            let right = (self.display.vu_right * VU_RELEASE).max(VU_REST);
            let spectrum_lit = self.display.spectrum.iter().any(|value| *value > 0.0);
            let changed =
                spectrum_lit || left != self.display.vu_left || right != self.display.vu_right;
            self.display.spectrum = [0.0; SPECTRUM_COLS];
            self.display.vu_left = left;
            self.display.vu_right = right;
            if changed {
                self.rebuild_sprites();
            }
            return changed;
        }
        let spectrum = spectrum_bands(samples, self.display.sample_rate_hz, &self.display.spectrum);
        // IIR smoothing: attack (быстро вверх — на каждый удар/пик громкости),
        // release (быстрый спад влево при затихающем сигнале).
        let left = smooth_vu(self.display.vu_left, vu_left);
        let right = smooth_vu(self.display.vu_right, vu_right);
        let changed = spectrum != self.display.spectrum
            || left != self.display.vu_left
            || right != self.display.vu_right;
        self.display.spectrum = spectrum;
        self.display.vu_left = left;
        self.display.vu_right = right;
        if changed {
            self.rebuild_sprites();
        }
        changed
    }

    /// Значение seek (0..1).
    pub fn seek(&self) -> f32 {
        self.display.seek
    }

    /// Забирает «грязное» значение seek (после перетаскивания ползунка).
    pub fn take_seek(&mut self) -> Option<f32> {
        if self.seek_dirty {
            self.seek_dirty = false;
            Some(self.display.seek)
        } else {
            None
        }
    }

    /// Громкость (0..1).
    pub fn volume(&self) -> f32 {
        self.display.volume
    }

    /// Баланс (0..1, 0.5 — центр).
    pub fn balance(&self) -> f32 {
        self.display.balance
    }

    /// Текущее усиление баса в дБ (−12..+12).
    pub fn bass_db(&self) -> f32 {
        self.display.bass_db
    }

    /// Текущее усиление высоких в дБ (−12..+12).
    pub fn treble_db(&self) -> f32 {
        self.display.treble_db
    }

    pub fn nudge_seek(&mut self, delta: f32) {
        self.display.seek = (self.display.seek + delta).clamp(0.0, 1.0);
        self.seek_dirty = true;
        self.rebuild_sprites();
    }

    /// Меняет громкость на `delta` (0.1 = одна цифра индикатора).
    ///
    /// Значение притягивается к сетке из 10 ступеней, чтобы одиночное нажатие
    /// всегда давало ровно один шаг индикатора, а не «полшага» из-за
    /// накопления погрешности float.
    pub fn nudge_volume(&mut self, delta: f32) {
        self.display.volume = stepped_volume(self.display.volume, delta);
        self.rebuild_sprites();
    }

    /// Меняет баланс на `delta` (0.125 = одна риска шкалы из девяти).
    pub fn nudge_balance(&mut self, delta: f32) {
        self.display.balance = stepped_balance(self.display.balance, delta);
        self.rebuild_sprites();
    }

    /// Меняет бас на `delta` дБ в диапазоне ±12 дБ.
    pub fn nudge_bass(&mut self, delta: f32) {
        self.display.bass_db = (self.display.bass_db + delta).clamp(-12.0, 12.0);
    }

    /// Меняет высокие на `delta` дБ в диапазоне ±12 дБ.
    pub fn nudge_treble(&mut self, delta: f32) {
        self.display.treble_db = (self.display.treble_db + delta).clamp(-12.0, 12.0);
    }

    pub fn play(&mut self) {
        self.set_playback(PlaybackState::Playing);
    }

    pub fn pause(&mut self) {
        self.set_playback(PlaybackState::Paused);
    }

    pub fn stop(&mut self) {
        self.set_playback(PlaybackState::Stopped);
    }
}
