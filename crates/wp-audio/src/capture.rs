//! Определение запущенных программ записи звука (OBS, Audacity и т.п.).
//!
//! Зачем это нужно. Exclusive-вывод (`AUDCLNT_SHAREMODE_EXCLUSIVE`) забирает
//! устройство в монопольное владение, и Windows-микшер для него не работает.
//! Loopback-захват, которым OBS пишет «Desktop Audio» / «Audio Output
//! Capture», берёт звук как раз из микшера — а раз микшер не задействован,
//! в запись попадает тишина. Поэтому при запущенной программе записи плеер
//! переключается на shared-вывод (см. [`crate::exclusive::OutputMode`]).
//!
//! Проверка идёт через снимок процессов ToolHelp32: перечисление имён
//! исполняемых файлов и сравнение с известным списком. Список заведомо
//! неполный — он нужен только для автоопределения; явные настройки
//! (`WINPLAYER_OUTPUT=shared`) работают независимо от него.

#![cfg(windows)]

use std::sync::Mutex;
use std::time::{Duration, Instant};

use log::{info, warn};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};

/// Как часто пересматривать список процессов.
///
/// Перечисление процессов стоит доли миллисекунды, но вызывается из
/// аудиопотока (раз в ~80 мс), поэтому результат кэшируется: задержка
/// реакции на запуск/закрытие OBS не должна превышать эту величину.
const CACHE_TTL: Duration = Duration::from_secs(2);

/// Имена процессов программ, которые записывают системный звук.
///
/// Сравнение регистронезависимое по полному имени файла (`obs64.exe`), без
/// пути: одна и та же сборка может лежать где угодно.
const RECORDING_APPS: &[&str] = &[
    // OBS Studio (64/32-битные сборки, включая переименованные portable).
    "obs64.exe",
    "obs32.exe",
    "obs.exe",
    // Захват системного звука встроен или доступен по умолчанию.
    "audacity.exe",
    "obs-browser.exe",
    "streamlabs obs.exe",
    // Прочие редакторы/рекордеры, которые пишут loopback.
    "reaper.exe",
    "audiorelay.exe",
    "vmix64.exe",
    "xsplit.core.exe",
    "bandicam.exe",
    "action.exe",
];

/// Последний результат проверки и время его получения.
static CACHE: Mutex<Option<(Instant, Option<String>)>> = Mutex::new(None);

/// Имя запущенной программы записи, если она есть.
///
/// Возвращает имя процесса ровно в том виде, в каком его отдал ToolHelp32
/// (`obs64.exe`), — это удобно выводить в лог. Результат кэшируется на
/// [`CACHE_TTL`], так что частые вызовы не тормозят аудиопоток.
///
/// Ошибки перечисления процессов не считаются критичными: если снимок не
/// удался, возвращается `None` (плеер останется на exclusive-выводе, как
/// если бы проверки не было вовсе).
pub fn recording_app() -> Option<String> {
    let mut cache = CACHE.lock().unwrap_or_else(|error| error.into_inner());
    if let Some((stamp, app)) = cache.as_ref()
        && stamp.elapsed() < CACHE_TTL
    {
        return app.clone();
    }

    let previous = cache.as_ref().and_then(|(_, app)| app.clone());
    let app = find_recording_app();
    // Лог только на изменение: при открытом OBS опрос идёт раз в пару
    // секунд, и построчные «обнаружено» засорили бы файл за вечер.
    if app != previous {
        match app.as_deref() {
            Some(name) => info!("Capture app detected: {name}"),
            None => info!(
                "Capture app closed: {}",
                previous.as_deref().unwrap_or("unknown")
            ),
        }
    }
    *cache = Some((Instant::now(), app.clone()));
    app
}

/// Однократный обход списка процессов без кэша.
fn find_recording_app() -> Option<String> {
    with_process_snapshot(|snapshot| find_process(snapshot, &is_recording_app)).flatten()
}

/// Открывает снимок процессов ToolHelp32, отдаёт его в `visit` и закрывает.
///
/// `None` — снимок получить не удалось (крайне маловероятно: права на
/// перечисление процессов есть у любого пользователя).
fn with_process_snapshot<T>(visit: impl FnOnce(HANDLE) -> T) -> Option<T> {
    let snapshot = match unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) } {
        Ok(handle) => handle,
        Err(error) => {
            warn!("Cannot enumerate processes for capture detection: {error}");
            return None;
        }
    };
    let result = visit(snapshot);
    unsafe {
        let _ = CloseHandle(snapshot);
    }
    Some(result)
}

/// Перебирает имена процессов в снимке, пока `matches` не даст `true`.
fn find_process(snapshot: HANDLE, matches: &dyn Fn(&str) -> bool) -> Option<String> {
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };

    // `Process32FirstW`/`Process32NextW` возвращают Err и по концу списка,
    // и по настоящей ошибке — различать их здесь незачем: конец списка
    // означает «процесс не найден».
    if unsafe { Process32FirstW(snapshot, &mut entry) }.is_err() {
        return None;
    }

    loop {
        let name = exe_name(&entry);
        if !name.is_empty() && matches(&name) {
            return Some(name);
        }
        if unsafe { Process32NextW(snapshot, &mut entry) }.is_err() {
            return None;
        }
    }
}

/// Достаёт имя исполняемого файла из `PROCESSENTRY32W` (UTF-16 до нуля).
fn exe_name(entry: &PROCESSENTRY32W) -> String {
    let len = entry
        .szExeFile
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(entry.szExeFile.len());
    String::from_utf16_lossy(&entry.szExeFile[..len])
}

/// Сравнивает имя процесса со списком известных программ записи.
fn is_recording_app(name: &str) -> bool {
    let name = name.trim().to_ascii_lowercase();
    RECORDING_APPS.contains(&name.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_known_capture_apps() {
        assert!(is_recording_app("obs64.exe"));
        assert!(is_recording_app("OBS64.EXE"));
        assert!(is_recording_app(" Streamlabs OBS.exe "));
        assert!(is_recording_app("Audacity.exe"));
    }

    #[test]
    fn ignores_other_processes() {
        assert!(!is_recording_app("explorer.exe"));
        assert!(!is_recording_app("winplayer.exe"));
        assert!(!is_recording_app(""));
    }

    #[test]
    fn reads_wide_exe_name() {
        let mut entry = PROCESSENTRY32W::default();
        for (slot, unit) in entry.szExeFile.iter_mut().zip("obs64.exe".encode_utf16()) {
            *slot = unit;
        }
        assert_eq!(exe_name(&entry), "obs64.exe");
    }

    /// Живая проверка ToolHelp32: в снимке процессов обязан быть сам тест.
    #[test]
    fn snapshot_lists_own_process() {
        let own = std::env::current_exe()
            .ok()
            .and_then(|path| {
                path.file_name()
                    .map(|name| name.to_string_lossy().into_owned())
            })
            .expect("own executable name");
        let found = with_process_snapshot(|snapshot| {
            find_process(snapshot, &|name| name.eq_ignore_ascii_case(&own))
        })
        .expect("process snapshot");
        assert_eq!(found.as_deref(), Some(own.as_str()));
    }
}
