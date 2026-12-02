//! Основной цикл polling-рендера exclusive-выхода.

use super::sink::{Dither, Opened, Shared};
use super::*;

fn take_seek(seek: &AtomicU64) -> Option<Duration> {
    let value = seek.swap(0, Ordering::AcqRel);
    (value != 0).then(|| Duration::from_millis(value - 1))
}

/// Основной цикл: polling `GetCurrentPadding`, заполнение свободного места.
pub(super) fn render_loop(
    client: &IAudioClient,
    render: &IAudioRenderClient,
    info: &Opened,
    shared: &Shared,
    mut source: Box<dyn Source<Item = f32> + Send>,
) {
    let out_channels = info.channels as usize;
    let in_channels = (source.channels() as usize).clamp(1, MAX_CHANNELS as usize);
    let mut frame = vec![0.0f32; in_channels];
    let mut dither = Dither::new();
    let mut started = false;
    // Драйвер может переоткрыть поток на лету и вернуть другой размер буфера;
    // тогда прежний `info.buffer_frames` даёт `AUDCLNT_E_BUFFER_TOO_LARGE`.
    // Держим рабочую копию и обновляем её по `GetBufferSize`.
    let mut buffer_frames = info.buffer_frames;
    // Потолок одного запроса к `GetBuffer`. Полный буфер сразу после `Start`
    // обязателен: драйвер, получивший за первую запись меньше полного буфера,
    // «замирает» — `GetCurrentPadding` уходит в `buffer_frames` и больше не
    // убывает, то есть секунды в интерфейсе идут, а музыки нет. Поэтому
    // стартовый потолок — весь буфер, и уменьшается он только если драйвер
    // действительно ответил `AUDCLNT_E_BUFFER_TOO_LARGE`.
    let mut write_cap = buffer_frames.max(1);
    let mut write_successes = 0u32;
    let mut buffer_failures = 0u32;
    let mut buffer_resizes = 0u32;
    // Диагностика «тишины»: сколько кадров реально отдано устройству и
    // каков пик сигнала. Без этого молчащий поток неотличим от исправного
    // по логу — обе ситуации не пишут ничего.
    let mut frames_total = 0u64;
    let mut frames_since_log = 0u64;
    let mut peak_since_log = 0.0f32;
    // Кадры и момент старта текущего сеанса рендера — для сверки темпа с часами
    // (см. [`MAX_RENDER_LEAD_SECS`]).
    let mut frames_session = 0u64;
    let mut session_start = Instant::now();
    // Сколько из записей интервала получили целиком свободный буфер
    // (`GetCurrentPadding` вернул 0). В норме такое бывает только на старте
    // потока; если так происходит постоянно — устройство не выбирает буфер,
    // и рендер идёт быстрее реального времени.
    let mut empty_buffer_writes = 0u32;
    let mut interval_writes = 0u32;
    let mut last_level_log = Instant::now();
    // Сколько цикл стоит с полностью заполненным буфером.
    let mut stall_since: Option<Instant> = None;
    // Перезапуски устройства за текущий интервал отчёта.
    let mut stall_restarts = 0u32;
    // Когда поток перезапускали в последний раз (см. [`STALL_RESTART_BACKOFF_MS`]).
    let mut last_restart: Option<Instant> = None;
    // Одна строка на вход в простой: иначе пауза забивает лог каждые 5 мс.
    let mut idle_logged = false;

    'render: loop {
        if shared.stop.load(Ordering::Acquire) {
            break;
        }

        if let Some(position) = take_seek(&shared.seek_ms)
            && let Err(error) = source.try_seek(position)
        {
            warn!("WASAPI exclusive seek failed: {error}");
        }

        // Эффекты «Ноты» звучат независимо от трека: на паузе устройство
        // продолжает рендерить тишину с подмешанными щелчками, пока микшер
        // не опустеет. Без эффектов пауза по-прежнему отпускает устройство.
        let effects_active = !shared
            .effects
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_empty();

        let paused = shared.paused.load(Ordering::Acquire);
        if paused && !effects_active {
            if started {
                // Пауза: останавливаем устройство и чистим буфер, чтобы
                // после продолжения не прозвучал старый хвост.
                unsafe {
                    let _ = client.Stop();
                    let _ = client.Reset();
                }
                started = false;
            }
            if !idle_logged {
                info!("WASAPI exclusive: idle (paused) — device released, nothing rendered");
                idle_logged = true;
            }
            thread::sleep(Duration::from_millis(5));
            continue;
        }
        idle_logged = false;

        if !started {
            unsafe {
                let _ = client.Reset();
            }
            if let Err(error) = unsafe { client.Start() } {
                warn!("WASAPI exclusive start failed: {error}");
                shared.ended.store(true, Ordering::Release);
                break;
            }
            info!("WASAPI exclusive: render started");
            // Отсчёт диагностического интервала — от старта рендера: иначе
            // первый отчёт после паузы покрывал бы простой и объявлял тишиной
            // один-два кадра на входе в трек.
            last_level_log = Instant::now();
            peak_since_log = 0.0;
            frames_since_log = 0;
            empty_buffer_writes = 0;
            interval_writes = 0;
            frames_session = 0;
            session_start = Instant::now();
            started = true;
        }

        // На паузе основной источник не двигаем: пишем только эффекты.
        let mut source_done = paused || shared.ended.load(Ordering::Acquire);
        if source_done && !effects_active {
            // Источник закончился: даём буферу доиграть и выходим.
            let deadline = Instant::now() + Duration::from_millis(DRAIN_GRACE_MS);
            while Instant::now() < deadline {
                let padding = unsafe { client.GetCurrentPadding() }.unwrap_or(0);
                if padding == 0 {
                    break;
                }
                thread::sleep(Duration::from_millis(5));
            }
            break;
        }

        let padding = match unsafe { client.GetCurrentPadding() } {
            Ok(padding) => padding,
            Err(error) => {
                warn!("WASAPI exclusive GetCurrentPadding failed: {error}");
                break;
            }
        };
        let free = buffer_frames.saturating_sub(padding);
        if free == 0 {
            // Буфер заполнен до предела — писать некуда. Исправное устройство
            // выбирает кадры непрерывно, поэтому это состояние живёт единицы
            // миллисекунд. Если оно не рассасывается, клиент «залип»: `Start`
            // вернул S_OK, но выборка не пошла. Так бывает после простоя —
            // Windows усыпляет неиспользуемый эндпоинт, и первый `Start`
            // свежеоткрытого клиента его не будит: секунды в интерфейсе идут,
            // а музыки нет (и `GetCurrentPadding` честно показывает полный
            // буфер). Перезапуск заставляет движок заново открыть поток:
            // `Reset` сбрасывает зависший пакет, `Start` возвращает выборку.
            let stalled = *stall_since.get_or_insert_with(Instant::now);
            let backoff_passed = last_restart
                .is_none_or(|at| at.elapsed() >= Duration::from_millis(STALL_RESTART_BACKOFF_MS));
            if backoff_passed && stalled.elapsed() >= Duration::from_millis(STALL_RESTART_MS) {
                stall_since = None;
                last_restart = Some(Instant::now());
                stall_restarts += 1;
                // Только последовательно: `Reset` требует остановленного клиента.
                let stopped = unsafe { client.Stop() };
                let reset = unsafe { client.Reset() };
                let restarted = unsafe { client.Start() };
                // После перезапуска буфер пуст: первый кусок снова должен быть
                // во весь буфер, иначе драйвер получит маленькую первую запись.
                write_cap = buffer_frames.max(1);
                write_successes = 0;
                // Часы темпа — заново: простой не должен выглядеть отставанием.
                frames_session = 0;
                session_start = Instant::now();
                match restarted {
                    Ok(()) => {
                        if stall_restarts == 1 {
                            warn!(
                                "WASAPI exclusive: device stopped consuming the buffer (padding {padding} of {buffer_frames} frames for {} ms); stream restarted",
                                stalled.elapsed().as_millis()
                            );
                        } else {
                            debug!(
                                "WASAPI exclusive: device stalled again ({stall_restarts} restarts, stop {stopped:?}, reset {reset:?})"
                            );
                        }
                    }
                    Err(error) => {
                        warn!("WASAPI exclusive: stream restart failed: {error}");
                        shared.ended.store(true, Ordering::Release);
                        break;
                    }
                }
            }
            thread::sleep(Duration::from_millis(2));
            continue;
        }
        stall_since = None;

        // Темп: не отдаём устройству больше, чем оно могло бы выбрать по часам.
        // Пока `GetCurrentPadding` честно показывает занятость, лишнего не
        // запишешь, но сразу после `Start` устройство не всегда начинает
        // выборку, и свободного места в буфере оказывается «на всё» —
        // разогнавшийся цикл уводит источник вперёд на десятки секунд, а
        // звук потом проматывается рывком.
        let lead = frames_session as f64 / info.rate as f64 - session_start.elapsed().as_secs_f64();
        if lead > MAX_RENDER_LEAD_SECS {
            thread::sleep(Duration::from_millis(2));
            continue;
        }

        // Раз за разом отдаём драйверу всё свободное место буфера: устройство
        // стартует только после того, как получило полный буфер, а дальше
        // экономит на пересылках. Потолок `write_cap` — страховка на случай
        // `AUDCLNT_E_BUFFER_TOO_LARGE`; он восстанавливается, как только
        // драйвер согласен на крупные куски.
        let mut request = free.min(write_cap);
        let buffer = loop {
            match unsafe { render.GetBuffer(request) } {
                Ok(buffer) => {
                    buffer_failures = 0;
                    // Удачная запись — прогресс: бюджет перечитываний размера
                    // возвращается, иначе через несколько смен буфера за сеанс
                    // реальная смена размера осталась бы незамеченной.
                    buffer_resizes = 0;
                    // Потолок запроса подрастает обратно до полного буфера:
                    // одна ошибка `AUDCLNT_E_BUFFER_TOO_LARGE` не должна
                    // навсегда приковывать поток к маленькому куску. Считаем
                    // именно удачные записи, а не «полные» запросы: на ходу
                    // свободного места в буфере всегда меньше потолка, и по
                    // размеру запроса рост никогда бы не сработал.
                    if write_cap < buffer_frames {
                        write_successes += 1;
                        if write_successes >= WRITE_CAP_GROWTH_STEPS {
                            write_successes = 0;
                            write_cap = (write_cap * 2).min(buffer_frames);
                            debug!(
                                "WASAPI exclusive: write cap restored to {write_cap} of {buffer_frames} frames"
                            );
                        }
                    }
                    break buffer;
                }
                Err(error) if error.code().0 == AUDCLNT_E_BUFFER_TOO_LARGE && request > 1 => {
                    // Устройство живо, просто не отдаёт такой большой кусок.
                    let smaller = (request / 2).max(1);
                    debug!(
                        "WASAPI exclusive: GetBuffer({request}) too large (buffer {buffer_frames}, padding {padding}), retrying with {smaller} frames"
                    );
                    request = smaller;
                    write_cap = smaller;
                    write_successes = 0;
                    buffer_failures = 0;
                }
                Err(error) => {
                    // Размер буфера мог измениться под нами. Перечитываем его
                    // и пробуем ещё раз.
                    let reported = unsafe { client.GetBufferSize() }.unwrap_or(0);
                    if reported != 0 && reported != buffer_frames && buffer_resizes < BUFFER_RETRIES
                    {
                        buffer_resizes += 1;
                        warn!(
                            "WASAPI exclusive buffer size changed: {buffer_frames} -> {reported} frames ({error})"
                        );
                        buffer_frames = reported;
                        write_cap = reported.max(1);
                        write_successes = 0;
                        buffer_failures = 0;
                        continue 'render;
                    }
                    buffer_failures += 1;
                    if buffer_failures <= BUFFER_RETRIES {
                        warn!(
                            "WASAPI exclusive GetBuffer({request}) failed: {error} (buffer {buffer_frames} frames, padding {padding}); retry {buffer_failures}/{BUFFER_RETRIES}"
                        );
                        // Перезапускаем поток: после сбоя в буфере мог остаться
                        // «висящий» пакет, из-за которого `GetBuffer` будет падать
                        // и дальше.
                        unsafe {
                            let _ = client.Stop();
                            let _ = client.Reset();
                        }
                        started = false;
                        thread::sleep(Duration::from_millis(2));
                        continue 'render;
                    }
                    warn!(
                        "WASAPI exclusive GetBuffer({request}) failed: {error} (buffer {buffer_frames} frames, padding {padding}); giving up"
                    );
                    break 'render;
                }
            }
        };

        let mut mixer = shared
            .effects
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut effects_on = !mixer.is_empty();
        let mut frames_written = 0usize;
        let mut exhausted = false;
        while frames_written < request as usize {
            if source_done && !effects_on {
                break;
            }

            let mut frame_valid = false;
            if !source_done {
                let mut complete = true;
                for sample in frame.iter_mut() {
                    match source.next() {
                        Some(value) => *sample = value,
                        None => {
                            complete = false;
                            break;
                        }
                    }
                }
                if complete {
                    frame_valid = true;
                } else {
                    exhausted = true;
                    source_done = true;
                }
            }

            let (mut effect_l, mut effect_r) = (0.0, 0.0);
            if effects_on {
                mixer.mix(info.rate, &mut effect_l, &mut effect_r);
                if mixer.is_empty() {
                    effects_on = false;
                }
            }

            let base = frames_written * out_channels;
            for channel in 0..out_channels {
                // Для моно→стерео дублируем единственный канал источника.
                let source_value = if frame_valid {
                    frame[channel.min(in_channels - 1)]
                } else {
                    0.0
                };
                let effect_value = if out_channels == 1 {
                    (effect_l + effect_r) * 0.5
                } else if channel == 0 {
                    effect_l
                } else if channel == 1 {
                    effect_r
                } else {
                    0.0
                };
                peak_since_log = peak_since_log.max((source_value + effect_value).abs());
                unsafe {
                    info.format.write(
                        buffer,
                        base + channel,
                        source_value + effect_value,
                        &mut dither,
                    )
                };
            }
            frames_written += 1;
        }
        drop(mixer);

        // Остаток свободного места — тишина.
        let total_samples = request as usize * out_channels;
        let mut index = frames_written * out_channels;
        while index < total_samples {
            unsafe { info.format.write_silent(buffer, index) };
            index += 1;
        }

        if let Err(error) = unsafe { render.ReleaseBuffer(request, 0) } {
            warn!("WASAPI exclusive ReleaseBuffer failed: {error}");
            break;
        }

        frames_total += request as u64;
        frames_since_log += request as u64;
        frames_session += request as u64;
        interval_writes += 1;
        if padding == 0 {
            empty_buffer_writes += 1;
        }
        let interval = last_level_log.elapsed();
        if interval >= LEVEL_LOG_INTERVAL {
            // Темп рендера: сколько секунд звука отдано за секунду реального
            // времени. Устройство тянет буфер в своём темпе, поэтому норма —
            // около 1.0. Заметно больше — признак того, что буфер не
            // выбирается (после `Reset`/`Start` устройство ещё не пошло),
            // и поток пишет вхолостую: часы и VU идут, а звука нет.
            // Сам разгон ограничен [`MAX_RENDER_LEAD_SECS`], поэтому выход за
            // 1.5× означает, что устройство молчит уже дольше четверти секунды.
            let audio_secs = frames_since_log as f64 / info.rate as f64;
            let pace = audio_secs / interval.as_secs_f64().max(1e-3);
            info!(
                "WASAPI exclusive: {frames_total} frames rendered ({:.1}s), last request {request} wrote {frames_written}, pace {pace:.2}x, empty-buffer {empty_buffer_writes}/{interval_writes} writes, peak {peak_since_log:.4}",
                frames_total as f64 / info.rate as f64,
            );
            // Пик ровно ноль при заполненном буфере — признак того, что
            // источник отдаёт тишину (например, громкость в 0). Проверяем
            // только интервалы с реальным рендером (≥ 0.5 с): пара кадров
            // на входе в трек тишиной не считается.
            if peak_since_log == 0.0 && frames_since_log * 2 >= info.rate as u64 {
                warn!(
                    "WASAPI exclusive: {frames_since_log} frames of pure silence in last interval (source or volume is zero)"
                );
            }
            if pace > 1.5 {
                warn!(
                    "WASAPI exclusive: render pace {pace:.2}x over {:.1}s — device is not consuming the buffer, frames are being dropped",
                    interval.as_secs_f64()
                );
            }
            peak_since_log = 0.0;
            frames_since_log = 0;
            empty_buffer_writes = 0;
            interval_writes = 0;
            stall_restarts = 0;
            last_level_log = Instant::now();
        }

        if exhausted {
            shared.ended.store(true, Ordering::Release);
        }
    }

    if started {
        unsafe {
            let _ = client.Stop();
        }
    }
}
