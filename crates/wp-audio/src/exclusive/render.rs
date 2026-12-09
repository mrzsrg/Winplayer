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
    let mut in_channels = (source.channels() as usize).clamp(1, MAX_CHANNELS as usize);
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
    // Выбирало ли устройство кадры после последнего `Start`.
    //
    // Если нет — в буфере ещё нечего терять (он только что заполнен, но не
    // играл), и первый же рестарт может безопасно сделать `Reset`, который
    // надёжно будит уснувший эндпоинт. Если да — сначала пробуем `Stop`+
    // `Start` без сброса: в буфере может лежать уже подмешанный щелчок.
    let mut consumed_since_start = false;
    // Сколько кадров записано после последнего `Start` (нужно, чтобы не
    // принять пустой буфер сразу после старта за признак выборки).
    let mut frames_since_start = 0u64;
    // Одна строка на вход в простой: иначе пауза забивает лог каждые 2 мс.
    let mut idle_logged = false;
    // Прошлое состояние паузы — чтобы при возобновлении начать новый
    // диагностический интервал, не приписав тишину паузы воспроизведению.
    let mut previously_paused = true;
    // Был ли в текущем диагностическом интервале реальный сигнал (трек или
    // эффект). Пауза рендерит непрерывную тишину, и без этого флага лог
    // получал бы строку каждые две секунды.
    let mut had_output = false;
    // Отладочный дамп того, что реально уходит в устройство: путь в
    // `WINPLAYER_DUMP`. Пишет сырые f32 LE (конвертируется ffmpeg'ом через
    // `-f f32le`); по умолчанию выключено и в рабочем цикле не участвует.
    let mut dump_file = std::env::var("WINPLAYER_DUMP")
        .ok()
        .and_then(|path| std::fs::File::create(path).ok());
    let mut dump_samples: Vec<f32> = Vec::new();

    'render: loop {
        if shared.stop.load(Ordering::Acquire) {
            break;
        }

        // Смена темпа ленты: плеер кладёт новую цепочку в `Shared`, не
        // трогая устройство. Забираем её здесь, до обработки перемотки, чтобы
        // источник уже был новым к моменту записи буфера.
        if let Some(replacement) = shared.replacement.lock_ok().take() {
            let new_channels = (replacement.channels() as usize).clamp(1, MAX_CHANNELS as usize);
            if new_channels != in_channels {
                in_channels = new_channels;
                frame.resize(new_channels, 0.0);
            }
            source = replacement;
            info!("WASAPI exclusive: source swapped in place (tape speed change)");
        }

        if let Some(position) = take_seek(&shared.seek_ms)
            && let Err(error) = source.try_seek(position)
        {
            warn!("WASAPI exclusive seek failed: {error}");
        }

        // Эффекты «Ноты» звучат независимо от трека. На паузе поток не
        // останавливаем: устройство продолжает выбирать цифровую тишину, а
        // щелчок подмешивается в ближайший свободный буфер. Раньше пауза
        // делала `Stop`+`Reset`, и каждый клик заново заполнял буфер с нуля:
        // это добавляло к задержке полный буфер и могло срезать уже
        // подмешанный эффект при перезапуске после простоя.
        let effects_active = !shared
            .effects
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_empty();

        let paused = shared.paused.load(Ordering::Acquire);
        if paused && !effects_active {
            if !idle_logged {
                info!("WASAPI exclusive: idle (paused) — rendering silence, device kept running");
                idle_logged = true;
            }
        } else if !paused {
            // Снимаем отметку только при реальном возобновлении: иначе каждый
            // дозвучавший щелчок писал бы «idle» заново.
            idle_logged = false;
        }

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
            frames_since_start = 0;
            consumed_since_start = false;
            started = true;
        }

        if previously_paused && !paused {
            // Возобновление: пауза рендерила тишину, и её кадры не должны
            // попадать в отчёт как «играем, а пик ноль». Новый интервал
            // начинается с первого кадра реального трека.
            last_level_log = Instant::now();
            peak_since_log = 0.0;
            frames_since_log = 0;
            empty_buffer_writes = 0;
            interval_writes = 0;
            had_output = false;
        }
        previously_paused = paused;

        // На паузе основной источник не двигаем: пишем только эффекты.
        let ended = shared.ended.load(Ordering::Acquire);
        let mut source_done = paused || ended;
        // Пауза без эффектов — это не конец трека: продолжаем рендерить
        // тишину, чтобы устройство оставалось разогретым. Выходим только
        // когда источник действительно исчерпан.
        if ended && !effects_active {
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
                // Если после последнего старта устройство не выбрало ни
                // одного кадра, в буфере ещё нечего терять: `Reset` надёжно
                // будит уснувший эндпоинт. Если уже играло — сначала
                // обходимся без `Reset`, чтобы не выбросить подмешанный
                // щелчок; сброс остаётся следующей попытке.
                let reset = !consumed_since_start;
                // Только последовательно: `Reset` требует остановленного клиента.
                let stopped = unsafe { client.Stop() };
                let reset_result = if reset {
                    unsafe { client.Reset() }
                } else {
                    Ok(())
                };
                let restarted = unsafe { client.Start() };
                // Новый старт: выборку и объём записанного считаем заново.
                frames_since_start = 0;
                consumed_since_start = false;
                if reset {
                    // После сброса буфер пуст: первый кусок снова должен быть
                    // во весь буфер, иначе драйвер получит маленькую первую
                    // запись.
                    write_cap = buffer_frames.max(1);
                    write_successes = 0;
                    // Часы темпа — заново: простой не должен выглядеть
                    // отставанием.
                    frames_session = 0;
                    session_start = Instant::now();
                }
                match restarted {
                    Ok(()) => {
                        if stall_restarts == 1 {
                            warn!(
                                "WASAPI exclusive: device stopped consuming the buffer (padding {padding} of {buffer_frames} frames for {} ms); stream restarted{}",
                                stalled.elapsed().as_millis(),
                                if reset { " after reset" } else { "" },
                            );
                        } else {
                            debug!(
                                "WASAPI exclusive: device stalled again ({stall_restarts} restarts, stop {stopped:?}, reset {reset_result:?})"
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
        // Устройство реально выбирает данные: следующий рестарт (если он
        // понадобится) снова может обойтись без `Reset`. Нулевой padding
        // сразу после старта — ещё не выборка, поэтому ждём, пока поток
        // успеет записать хотя бы один буфер.
        if frames_since_start > 0 {
            consumed_since_start = true;
        }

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
            // Пауза или остановка могли быть выставлены между итерациями
            // цикла. Громкость возвращается сразу после смены флага, поэтому
            // без повторной проверки в уже начатый буфер успел бы попасть
            // кусок трека на полной громкости. Проверяем перед каждым кадром.
            if !source_done
                && (shared.paused.load(Ordering::Acquire) || shared.stop.load(Ordering::Acquire))
            {
                source_done = true;
            }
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

            let mixed_effect = effects_on;
            let (mut effect_l, mut effect_r) = (0.0, 0.0);
            if effects_on {
                mixer.mix(info.rate, &mut effect_l, &mut effect_r);
                if mixer.is_empty() {
                    effects_on = false;
                }
            }
            if frame_valid || mixed_effect {
                had_output = true;
            }

            let base = frames_written * out_channels;
            if dump_file.is_some() {
                dump_samples.resize(base + out_channels, 0.0);
            }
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
                if dump_file.is_some() {
                    dump_samples[base + channel] = source_value + effect_value;
                }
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
        if let Some(file) = dump_file.as_mut() {
            use std::io::Write;
            let samples = &dump_samples[..frames_written * out_channels];
            let bytes = unsafe {
                std::slice::from_raw_parts(samples.as_ptr() as *const u8, samples.len() * 4)
            };
            let _ = file.write_all(bytes);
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
        frames_since_start += request as u64;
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
            // Пауза теперь рендерит непрерывную цифровую тишину. Писать о ней
            // строку каждые две секунды — забивать лог; отчёт нужен только
            // интервалам, в которых был трек или эффект.
            if !paused || had_output {
                info!(
                    "WASAPI exclusive: {frames_total} frames rendered ({:.1}s), last request {request} wrote {frames_written}, pace {pace:.2}x, empty-buffer {empty_buffer_writes}/{interval_writes} writes, peak {peak_since_log:.4}",
                    frames_total as f64 / info.rate as f64,
                );
                // Пик ровно ноль при заполненном буфере — признак того, что
                // источник отдаёт тишину (например, громкость в 0). Проверяем
                // только интервалы с реальным рендером (≥ 0.5 с): пара кадров
                // на входе в трек тишиной не считается. На паузе тишина —
                // нормальное состояние и предупреждения не заслуживает.
                if peak_since_log == 0.0 && frames_since_log * 2 >= info.rate as u64 && !paused {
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
            }
            peak_since_log = 0.0;
            frames_since_log = 0;
            empty_buffer_writes = 0;
            interval_writes = 0;
            stall_restarts = 0;
            had_output = false;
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
