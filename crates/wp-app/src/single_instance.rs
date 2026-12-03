//! Один экземпляр WINPLAYER.
//!
//! Повторный запуск (двойной клик по ярлыку, «Открыть с помощью» при уже
//! работающем плеере) не должен создавать второе окно и второй аудиопоток.
//! Процесс проверяет именованный мьютекс, активирует главное окно первого
//! экземпляра и завершается. Префикс `Local\` оставляет мьютекс в пределах
//! сеанса пользователя: другой пользователь на той же машине сможет запустить
//! свой плеер независимо.

use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, IsIconic, SW_RESTORE, SetForegroundWindow, ShowWindow,
};
use windows::core::{PCWSTR, w};

/// Имя мьютекса. `Local\` — на сеанс входа, а не на всю систему.
const MUTEX_NAME: PCWSTR = w!("Local\\WINPLAYER.SingleInstance");
/// Заголовок главного окна: по нему второй экземпляр находит первый.
const MAIN_WINDOW_TITLE: PCWSTR = w!("WINPLAYER");
/// Сколько раз и с каким интервалом искать окно первого экземпляра.
///
/// Второй процесс может стартовать, пока первый ещё создаёт окно: несколько
/// коротких попыток дешевле, чем «ничего не произошло» при быстром двойном
/// запуске.
const ACTIVATE_ATTEMPTS: usize = 20;
const ACTIVATE_INTERVAL: Duration = Duration::from_millis(100);

/// Результат проверки единственного экземпляра.
pub(crate) enum Acquire {
    /// Мьютекс захвачен: этот процесс — первый. Дескриптор нужно держать до
    /// конца работы приложения.
    Primary(InstanceGuard),
    /// WINPLAYER уже запущен; вызывающий должен активировать его и выйти.
    AlreadyRunning,
    /// Проверка не удалась (например, система не дала создать мьютекс).
    /// Работаем как обычно: лучше два окна, чем отказ запуска.
    Unavailable,
}

/// Держит дескриптор мьютекса живым, пока живёт приложение.
pub(crate) struct InstanceGuard(HANDLE);

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        // Закрытие последнего дескриптора уничтожает мьютекс: следующий
        // запуск снова станет «первым».
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Проверяет, не запущен ли уже WINPLAYER.
pub(crate) fn acquire() -> Acquire {
    let handle = match unsafe { CreateMutexW(None, false, MUTEX_NAME) } {
        Ok(handle) => handle,
        Err(error) => {
            log::warn!("single instance: не удалось создать мьютекс: {error}");
            return Acquire::Unavailable;
        }
    };
    // `CreateMutexW` всегда возвращает валидный дескриптор; признак уже
    // существующего мьютекса приходит через `GetLastError`. Читаем его сразу,
    // пока другие вызовы Win32 не успели перезаписать код ошибки.
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        // Свой дескриптор больше не нужен: мьютекс живёт у первого процесса.
        unsafe {
            let _ = CloseHandle(handle);
        }
        Acquire::AlreadyRunning
    } else {
        Acquire::Primary(InstanceGuard(handle))
    }
}

/// Поднимает и выводит на передний план окно уже запущенного WINPLAYER.
pub(crate) fn activate_existing() {
    for attempt in 0..ACTIVATE_ATTEMPTS {
        // Класс окна winit генерирует сам, поэтому ищем по точному заголовку:
        // у главного окна он ровно `WINPLAYER`, у остальных — с суффиксом.
        let window: HWND = match unsafe { FindWindowW(PCWSTR::null(), MAIN_WINDOW_TITLE) } {
            Ok(window) => window,
            Err(_) => {
                // Первый экземпляр мог ещё не создать окно — ждём немного.
                if attempt + 1 < ACTIVATE_ATTEMPTS {
                    std::thread::sleep(ACTIVATE_INTERVAL);
                }
                continue;
            }
        };
        unsafe {
            if IsIconic(window).0 != 0 {
                let _ = ShowWindow(window, SW_RESTORE);
            }
            // `SetForegroundWindow` может быть отклонён, если система занята
            // другим приложением; окно всё равно уже восстановлено, поэтому
            // ошибку здесь не считаем фатальной.
            let _ = SetForegroundWindow(window);
        }
        log::info!("single instance: активировано существующее окно");
        return;
    }
    log::warn!("single instance: окно WINPLAYER не найдено");
}
