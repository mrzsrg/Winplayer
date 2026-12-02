//! WASAPI exclusive output — прямой вывод в драйвер без микшера Windows.
//!
//! В shared-режиме Windows всегда микширует звук в свой формат (обычно
//! 48 кГц / float) и ресемплирует всё, что не совпадает. Здесь мы открываем
//! устройство в `AUDCLNT_SHAREMODE_EXCLUSIVE` ровно с частотой и числом
//! каналов файла: микшер Windows в тракт не попадает, ресемплинга нет.
//!
//! Если устройство не принимает формат файла (или занято другим приложением),
//! [`Prepared::start`] возвращает ошибку, и вызывающая сторона откатывается
//! на обычный shared-путь rodio с sinc-ресемплером.
//!
//! Особенности реализации:
//! * `IAudioClient`/`IAudioRenderClient` — `!Send`, поэтому устройство
//!   открывается и весь рендер живёт в отдельном потоке `wp-audio-wasapi`;
//!   обмен с ним идёт через атомики и один `mpsc`-канал.
//! * Тайминг — polling (`GetCurrentPadding`), а не event-driven: так больше
//!   совместимых драйверов и нет stutter на USB-аудио.
//! * Буфер ~50 мс; длительность округляется так, чтобы размер в байтах был
//!   кратен 128 (требование части драйверов Intel HDA).
//! * Поток сообщает о своей жизни флагом `Shared::alive`. Если WASAPI падает
//!   (например, `AUDCLNT_E_BUFFER_TOO_LARGE` на `GetBuffer`), `ExclusiveSink`
//!   перестаёт считаться рабочим: плеер видит конец трека и отправляет
//!   эффекты «Ноты» в shared-выход, а не в мёртвый рендер-цикл.
//! * Формат перебирается по убыванию разрядности: F32 → I32 → I24 → I16.
//!   Для моно дополнительно пробуется стерео с дублированием канала.

#![cfg(windows)]

use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use log::{debug, info, warn};
use rodio::Source;

use crate::LockExt;
use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_EXCLUSIVE, IAudioClient, IAudioRenderClient, IMMDeviceEnumerator,
    MMDeviceEnumerator, WAVEFORMATEX, WAVEFORMATEXTENSIBLE, WAVEFORMATEXTENSIBLE_0, eMultimedia,
    eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::core::GUID;

use crate::effects::EffectMixer;

mod device;
mod render;
mod sink;

pub use sink::{ExclusiveSink, Prepared};
/// `WAVE_FORMAT_EXTENSIBLE` из mmreg.h.
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
/// `KSDATAFORMAT_SUBTYPE_PCM`.
const SUBTYPE_PCM: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
/// `KSDATAFORMAT_SUBTYPE_IEEE_FLOAT`.
const SUBTYPE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

/// `AUDCLNT_E_BUFFER_TOO_LARGE`: драйвер не готов отдать запрошенный кусок
/// буфера за один `GetBuffer`.
///
/// Для цикла рендера это не сбой устройства, а повод попросить кусок поменьше:
/// запрос уменьшается вдвое, а потолок запроса восстанавливается после серии
/// удачных записей.
const AUDCLNT_E_BUFFER_TOO_LARGE: i32 = 0x8889_0006u32 as i32;

/// Запрошенная длительность буфера, мс.
const BUFFER_MS: u32 = 50;
/// Сколько ждать, пока exclusive-устройство станет готово при открытии.
///
/// Инициализация идёт в отдельном потоке; зависший драйвер не должен
/// заблокировать аудиопоток и очередь команд навсегда. По таймауту
/// вызывающая сторона откатывается на shared-вывод.
const START_TIMEOUT: Duration = Duration::from_secs(10);
/// Больше 8 каналов в exclusive не пробуем — такие файлы редкость.
const MAX_CHANNELS: u16 = 8;
/// Сколько ждать, пока буфер доиграет после конца трека.
const DRAIN_GRACE_MS: u64 = BUFFER_MS as u64 + 250;
/// Сколько раз пробовать перезапустить поток, если `GetBuffer` падает, а размер
/// буфера не изменился. Три попытки покрывают дрожание драйвера при смене
/// устройства, но не подвешивают рендер, если поток сломан по-настоящему. Тем
/// же пределом ограничено число перечитываний размера буфера: драйвер, который
/// сообщает новый размер на каждый запрос, не должен крутить цикл вечно. Бюджет
/// перечитываний восстанавливается после удачной записи в буфер, так что предел
/// ограничивает только серии неудач подряд.
const BUFFER_RETRIES: u32 = 3;
/// Сколько удачных записей подряд нужно, чтобы снова удвоить потолок одного
/// запроса к `GetBuffer` после `AUDCLNT_E_BUFFER_TOO_LARGE`.
const WRITE_CAP_GROWTH_STEPS: u32 = 32;

/// Период диагностической строки о реально отрендеренных кадрах и пике сигнала.
///
/// Без неё «поток не качает данные» и «поток качает тишину» неотличимы в логе:
/// оба сценария не пишут ничего, а снаружи выглядят одинаково — «секунды идут,
/// а музыки нет».
const LEVEL_LOG_INTERVAL: Duration = Duration::from_secs(2);

/// Насколько звук может убежать вперёд реального времени до того, как поток
/// притормозит.
///
/// Устройство тянет буфер в своём темпе, и писать быстрее него бессмысленно.
/// Пока `GetCurrentPadding` исправно возвращает заполненность, лишнего не
/// напишешь — свободного места просто нет. Но сразу после `Start` устройство
/// не всегда начинает выборку: `GetCurrentPadding` какое-то время отдаёт 0, и
/// тогда цикл успевает отдать десятки секунд звука за долю секунды. Кадры
/// уходят в никуда, источник убегает вперёд, а когда устройство всё-таки
/// стартует, звук «проматывается» рывком. Часы — единственный независимый от
/// драйвера ограничитель, поэтому темп рендера сверяется с ними.
const MAX_RENDER_LEAD_SECS: f64 = 0.25;

/// Сколько цикл терпит полностью заполненный буфер, прежде чем признать, что
/// устройство не выбирает данные, и перезапустить клиент.
///
/// Исправное устройство выбирает кадры непрерывно: заполненный до предела
/// буфер живёт единицы миллисекунд (цикл ровно 2 мс ждёт перед повторным
/// `GetCurrentPadding`). Сотня с небольшим миллисекунд оставляет запас
/// планировщику и медленным драйверам, но не даёт тишине растянуться.
const STALL_RESTART_MS: u64 = 120;

/// Не перезапускать поток чаще этого. Перезапуск сам по себе разгоняет движок
/// эндпоинта, и на виртуальных устройствах (SteelSeries Sonar и подобные) звук
/// может появиться уже после возврата из `Start`; частые рестарты не дали бы
/// ему проснуться вообще.
const STALL_RESTART_BACKOFF_MS: u64 = 500;

/// Почему выбран текущий режим вывода.
///
/// Разделение нужно, чтобы плеер мог сам вернуться на exclusive-вывод, когда
/// программа записи закроется, — но только если shared был выбран именно
/// из-за неё, а не по явной настройке.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputMode {
    /// Exclusive-вывод — основной режим с максимальной прозрачностью.
    Exclusive,
    /// Shared-вывод включён явно: `WINPLAYER_OUTPUT=shared`
    /// (старый алиас `WINPLAYER_EXCLUSIVE=0`). Exclusive-клиент не
    /// открывается никогда, поэтому конфликта за устройство нет.
    SharedRequested,
    /// Shared-вывод включён автоматически: в системе работает программа
    /// записи (OBS и т.п.), которой нужен loopback из микшера Windows.
    SharedForCapture,
}

impl OutputMode {
    /// Открывается ли сейчас exclusive-клиент.
    pub fn is_exclusive(self) -> bool {
        matches!(self, OutputMode::Exclusive)
    }
}

/// Текущий режим вывода с учётом настроек и запущенных программ записи.
///
/// Порядок проверок:
/// 1. Переменные окружения — явная настройка важнее автоопределения.
/// 2. Запущенная программа записи (см. [`crate::capture::recording_app`]) —
///    её loopback-захват работает только при shared-выводе.
/// 3. Иначе — exclusive.
///
/// Функция вызывается из аудиопотока, поэтому список процессов кэшируется
/// на пару секунд: переключение происходит с той же задержкой.
pub fn mode() -> OutputMode {
    if let Some(exclusive) = env_override() {
        return if exclusive {
            OutputMode::Exclusive
        } else {
            OutputMode::SharedRequested
        };
    }
    if crate::capture::recording_app().is_some() {
        OutputMode::SharedForCapture
    } else {
        OutputMode::Exclusive
    }
}

/// Явная настройка режима из переменных окружения.
///
/// `None` — переменные не заданы, режим выбирается автоматически.
fn env_override() -> Option<bool> {
    if let Ok(value) = std::env::var("WINPLAYER_OUTPUT") {
        return Some(!matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "shared" | "0" | "false" | "no" | "off"
        ));
    }
    match std::env::var("WINPLAYER_EXCLUSIVE") {
        Ok(value) => Some(!matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off"
        )),
        Err(_) => None,
    }
}

#[cfg(test)]
mod tests;
