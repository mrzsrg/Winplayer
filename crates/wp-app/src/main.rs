#![windows_subsystem = "windows"] // никакого консольного окна терминала при запуске

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalPosition, LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::{CursorIcon, Fullscreen, Window, WindowId};

// Оконные атрибуты Windows: перетаскивание файлов на окно (OLE drag-and-drop)
// по умолчанию выключено и включается отдельным флагом.
use winit::platform::windows::WindowAttributesExtWindows;

use wp_audio::{AudioDriver, AudioPlaylist, PlaybackState as AudioPlaybackState, RepeatMode};
use wp_core::WindowKind;
use wp_ui::{
    ButtonAction, GpuContext, NotaStatus, NotaTransport, PlaylistRow, PowerState, RenderError,
    Renderer, VideoSurface,
};
use wp_video::VideoPlayer;

/// Настройка оформления окна через DWM (Windows 11).
///
/// Скругление углов (`DWMWCP_ROUND`) и цветная рамка окна (`DWMWA_BORDER_COLOR`)
/// рисуются DWM **поверх** клиентской области: по всему периметру появляется
/// полупрозрачная серая кайма ~1-2 px (в масштабе 150 % — ровно 2 px с каждой
/// стороны), которая просвечивает на прозрачных участках и портит уголки
/// фонового спрайта. Поэтому скругление отключается (`DWMWCP_DONOTROUND`),
/// а рамка становится невидимой (`DWMWA_COLOR_NONE`): форму окна целиком
/// задаёт альфа-канал фонового PNG.
#[cfg(target_os = "windows")]
const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;

#[cfg(target_os = "windows")]
const DWMWA_BORDER_COLOR: u32 = 34;

#[cfg(target_os = "windows")]
const DWMWCP_DONOTROUND: u32 = 1;

/// Специальное значение «цвет отсутствует» для `DWMWA_BORDER_COLOR`.
#[cfg(target_os = "windows")]
const DWMWA_COLOR_NONE: u32 = 0xFFFF_FFFE;

#[cfg(target_os = "windows")]
#[link(name = "dwmapi")]
unsafe extern "system" {
    fn DwmSetWindowAttribute(
        hwnd: isize,
        dw_attribute: u32,
        pv_attribute: *const u32,
        cb_attribute: u32,
    ) -> i32;
    fn DwmEnableBlurBehindWindow(hwnd: isize, bb: *const DWM_BLURBEHIND) -> i32;
}

/// `DWM_BLURBEHIND` — параметры blur-behind окна.
#[cfg(target_os = "windows")]
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct DWM_BLURBEHIND {
    flags: u32,
    enable: i32,
    blur_region: isize,
    transition_on_maximized: i32,
}

#[cfg(target_os = "windows")]
const DWM_BB_ENABLE: u32 = 0x1;

/// Отключает DWM-оформление рамки окна: скругление углов и цветную границу.
/// Форма окна задаётся альфа-каналом фонового спрайта, а DWM-кайма добавляла
/// полупрозрачную серую полосу по периметру (артефакты в уголках). На системах
/// старше Windows 11 атрибуты неизвестны, и вызовы безопасно игнорируются.
fn disable_dwm_frame(window: &Window) {
    #[cfg(target_os = "windows")]
    {
        let Ok(handle) = window.window_handle() else {
            return;
        };
        let RawWindowHandle::Win32(win32) = handle.as_raw() else {
            return;
        };
        let hwnd: isize = win32.hwnd.get();
        let corner: u32 = DWMWCP_DONOTROUND;
        let border: u32 = DWMWA_COLOR_NONE;
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &corner as *const u32,
                std::mem::size_of::<u32>() as u32,
            );
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_BORDER_COLOR,
                &border as *const u32,
                std::mem::size_of::<u32>() as u32,
            );
        }
    }
}

/// Прямоугольник региона окна (Win32 `RECT`).
#[cfg(target_os = "windows")]
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct WinRect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

/// Заголовок `RGNDATA`: сразу за ним идёт массив `RECT`.
#[cfg(target_os = "windows")]
#[repr(C)]
struct RgnDataHeader {
    dw_size: u32,
    i_type: u32,
    n_count: u32,
    n_rgn_size: u32,
    rc_bound: WinRect,
}

/// Тип данных региона в `RGNDATA`: массив прямоугольников.
#[cfg(target_os = "windows")]
const RDH_RECTANGLES: u32 = 1;

#[cfg(target_os = "windows")]
#[link(name = "user32")]
unsafe extern "system" {
    fn SetWindowRgn(hwnd: isize, h_rgn: isize, redraw: i32) -> i32;
}

#[cfg(target_os = "windows")]
#[link(name = "gdi32")]
unsafe extern "system" {
    fn ExtCreateRegion(xform: *const u8, count: u32, rgn_data: *const u8) -> isize;
    fn DeleteObject(object: isize) -> i32;
}

/// Задаёт форму окна по строкам контура: `(y, x0, x1)` в физических пикселях.
///
/// Применяется только там, где поверхность не умеет premultiplied alpha
/// (DX12, WARP, GL): без региона прозрачные уголки фонового PNG выводятся
/// чёрным прямоугольником. После успешного `SetWindowRgn` регион принадлежит
/// системе и удалять его не нужно.
///
/// `redraw` — перерисовывать ли окно сразу. При живом изменении размера регион
/// задаётся с `redraw = false`: инвалидация всего окна на каждый шаг мыши
/// заставляла бы DWM перерисовывать кадр чаще, чем приложение успевает его
/// собрать (см. [`RESIZE_FRAME`]), а видимый результат даёт ближайший кадр.
fn apply_window_shape(window: &Window, spans: &[(u32, u32, u32)], redraw: bool) {
    #[cfg(target_os = "windows")]
    {
        if spans.is_empty() {
            return;
        }
        let Ok(handle) = window.window_handle() else {
            return;
        };
        let RawWindowHandle::Win32(win32) = handle.as_raw() else {
            return;
        };
        let hwnd: isize = win32.hwnd.get();
        let mut rects: Vec<WinRect> = Vec::with_capacity(spans.len());
        let mut bound = WinRect {
            left: i32::MAX,
            top: i32::MAX,
            right: i32::MIN,
            bottom: i32::MIN,
        };
        for &(y, x0, x1) in spans {
            if x1 <= x0 {
                continue;
            }
            let rect = WinRect {
                left: x0 as i32,
                top: y as i32,
                right: x1 as i32,
                bottom: y as i32 + 1,
            };
            bound.left = bound.left.min(rect.left);
            bound.top = bound.top.min(rect.top);
            bound.right = bound.right.max(rect.right);
            bound.bottom = bound.bottom.max(rect.bottom);
            rects.push(rect);
        }
        if rects.is_empty() {
            return;
        }
        let header_size = std::mem::size_of::<RgnDataHeader>();
        let rect_size = std::mem::size_of::<WinRect>();
        let header = RgnDataHeader {
            dw_size: header_size as u32,
            i_type: RDH_RECTANGLES,
            n_count: rects.len() as u32,
            n_rgn_size: 0,
            rc_bound: bound,
        };
        let mut data = Vec::with_capacity(header_size + rects.len() * rect_size);
        // SAFETY: `RgnDataHeader` и `WinRect` — `#[repr(C)]` POD-структуры без
        // указателей; копируем их байты как есть, выравнивание внутри Vec не
        // требуется (Win32 читает данные из этого буфера).
        unsafe {
            data.extend_from_slice(std::slice::from_raw_parts(
                &header as *const RgnDataHeader as *const u8,
                header_size,
            ));
            data.extend_from_slice(std::slice::from_raw_parts(
                rects.as_ptr() as *const u8,
                rects.len() * rect_size,
            ));
        }
        let region = unsafe { ExtCreateRegion(std::ptr::null(), data.len() as u32, data.as_ptr()) };
        if region == 0 {
            log::warn!("ExtCreateRegion failed: window shape is not applied");
            return;
        }
        if unsafe { SetWindowRgn(hwnd, region, i32::from(redraw)) } == 0 {
            unsafe { DeleteObject(region) };
            log::warn!("SetWindowRgn failed: window shape is not applied");
        } else {
            log::info!(
                "window shape applied: {} rects, bound {}x{}",
                rects.len(),
                bound.right - bound.left,
                bound.bottom - bound.top
            );
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (window, spans, redraw);
    }
}
/// Пересобирает силуэт окна «Ноты» после смены состояния ленты.
///
/// Без треков катушек нет, поэтому силуэт окна становится уже: регион,
/// посчитанный при создании окна, устаревает (см. `Renderer::set_nota_tracks`).
/// Там, где поверхность умеет premultiplied alpha, силуэт не нужен вовсе, и
/// `window_shape` вернёт `None`.
fn refresh_nota_shape(state: &mut WindowState) {
    let Some(spans) = state.renderer.window_shape() else {
        return;
    };
    apply_window_shape(&state.window, &spans, true);
}



// --- Слоистое окно «Ноты» ---------------------------------------------------
//
// На системах, где поверхность окна умеет только `Opaque` (DX12, GL, WARP,
// часть Vulkan-драйверов), прозрачные пиксели кадра выводятся чёрными. Оконный
// регион спасает только внешний контур: у «Ноты» прозрачные окна катушек лежат
// ВНУТРИ силуэта, и регион заливал их чёрным. Поэтому кадр «Ноты» рисуется в
// текстуру, копируется в память и отдаётся системе через `UpdateLayeredWindow`:
// слоистое окно компонуется с рабочим столом попиксельно, как поверхность с
// premultiplied alpha.

/// Точка Win32.
#[cfg(target_os = "windows")]
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct WinPoint {
    x: i32,
    y: i32,
}

/// Размер Win32.
#[cfg(target_os = "windows")]
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct WinSize {
    cx: i32,
    cy: i32,
}

/// Заголовок `BITMAPINFO`.
#[cfg(target_os = "windows")]
#[repr(C)]
struct WinBitmapInfoHeader {
    bi_size: u32,
    bi_width: i32,
    bi_height: i32,
    bi_planes: u16,
    bi_bit_count: u16,
    bi_compression: u32,
    bi_size_image: u32,
    bi_x_pels: i32,
    bi_y_pels: i32,
    bi_clr_used: u32,
    bi_clr_important: u32,
}

/// Описание DIB-секции для `CreateDIBSection`.
#[cfg(target_os = "windows")]
#[repr(C)]
struct WinBitmapInfo {
    header: WinBitmapInfoHeader,
    /// Таблица цветов не нужна для 32-битного `BI_RGB`, но место под неё
    /// должно быть: Win32 читает структуру целиком.
    colors: [u32; 3],
}

/// `BLENDFUNCTION` для `UpdateLayeredWindow`.
#[cfg(target_os = "windows")]
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct WinBlendFunction {
    blend_op: u8,
    blend_flags: u8,
    source_constant_alpha: u8,
    alpha_format: u8,
}

#[cfg(target_os = "windows")]
const AC_SRC_OVER: u8 = 0x00;
#[cfg(target_os = "windows")]
const AC_SRC_ALPHA: u8 = 0x01;
#[cfg(target_os = "windows")]
const ULW_ALPHA: u32 = 0x02;
#[cfg(target_os = "windows")]
const BI_RGB: u32 = 0;
#[cfg(target_os = "windows")]
const DIB_RGB_COLORS: u32 = 0;
#[cfg(target_os = "windows")]
const GWL_EXSTYLE: i32 = -20;
#[cfg(target_os = "windows")]
const WS_EX_LAYERED: isize = 0x0008_0000;
#[cfg(target_os = "windows")]
const SWP_FRAMECHANGED: u32 = 0x0020;

#[cfg(target_os = "windows")]
#[link(name = "user32")]
unsafe extern "system" {
    fn GetDC(hwnd: isize) -> isize;
    fn ReleaseDC(hwnd: isize, hdc: isize) -> i32;
    #[allow(clippy::too_many_arguments)]
    fn UpdateLayeredWindow(
        hwnd: isize,
        hdc_dst: isize,
        dst: *const WinPoint,
        size: *const WinSize,
        hdc_src: isize,
        src: *const WinPoint,
        key: u32,
        blend: *const WinBlendFunction,
        flags: u32,
    ) -> i32;
    fn SetWindowLongPtrW(hwnd: isize, index: i32, value: isize) -> isize;
    fn GetWindowLongPtrW(hwnd: isize, index: i32) -> isize;
    fn IsWindowVisible(hwnd: isize) -> i32;
}

#[cfg(target_os = "windows")]
#[link(name = "gdi32")]
unsafe extern "system" {
    fn CreateCompatibleDC(hdc: isize) -> isize;
    fn DeleteDC(hdc: isize) -> i32;
    fn CreateDIBSection(
        hdc: isize,
        info: *const WinBitmapInfo,
        usage: u32,
        bits: *mut *mut std::ffi::c_void,
        section: isize,
        offset: u32,
    ) -> isize;
    fn SelectObject(hdc: isize, object: isize) -> isize;
}

#[cfg(target_os = "windows")]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetLastError() -> u32;
    fn SetLastError(code: u32);
}

/// Дескриптор окна (`HWND`) как целое — в стиле остального Win32-кода файла.
#[cfg(target_os = "windows")]
fn window_hwnd(window: &Window) -> Option<isize> {
    let handle = window.window_handle().ok()?;
    let RawWindowHandle::Win32(win32) = handle.as_raw() else {
        return None;
    };
    Some(win32.hwnd.get())
}

/// Помечает окно слоистым: его содержимое задаёт `UpdateLayeredWindow`.
///
/// `WS_EX_LAYERED`, выставленный через `SetWindowLongPtrW`, применяется только
/// после `SetWindowPos(SWP_FRAMECHANGED)`: часть стилей окно кэширует, и без
/// этого вызова система продолжает считать окно обычным, а
/// `UpdateLayeredWindow` отвечает `ERROR_INVALID_PARAMETER` (87).
///
/// Вызывается один раз при создании окна; здесь же гасится DWM blur-behind,
/// включённый winit'ом для прозрачного окна.
#[cfg(target_os = "windows")]
fn make_layered_window(window: &Window) {
    let Some(hwnd) = window_hwnd(window) else {
        return;
    };
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        if style & WS_EX_LAYERED == 0 {
            set_layered_style(hwnd, style);
        }
        let after = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        // winit для прозрачного окна включает DWM blur-behind с пустым
        // регионом. У слоистого окна содержимое задаёт `UpdateLayeredWindow`,
        // и включённый blur-behind может мешать ему (окно уже «прозрачное» на
        // уровне DWM). Выключаем — прозрачность даёт альфа-канал кадра.
        let blur = DWM_BLURBEHIND {
            flags: DWM_BB_ENABLE,
            enable: 0,
            blur_region: 0,
            transition_on_maximized: 0,
        };
        let hr = DwmEnableBlurBehindWindow(hwnd, &blur);
        log::info!(
            "layered window: exstyle {style:#x} -> {after:#x} (WS_EX_LAYERED set: {}), \
             blur-behind off hr={hr:#x}",
            after & WS_EX_LAYERED != 0
        );
    }
}

/// Возвращает `WS_EX_LAYERED`, если его сбросил winit.
///
/// winit собирает стили окна заново из собственных флагов
/// (`WindowState::apply_diff` пишет `GWL_EXSTYLE` целиком) при каждом
/// `set_visible`/`set_transparent`. Выставленный однажды `WS_EX_LAYERED`
/// пропадает при первом же показе окна: `UpdateLayeredWindow` начинает
/// отвечать `ERROR_INVALID_PARAMETER` (87), кадр не показывается вовсе, и
/// вместо «Ноты» остаётся пустое место. Поэтому стиль проверяется перед
/// каждым кадром — `GetWindowLongPtrW` дешёвый, а переустанавливается он
/// только когда его действительно сбросили.
#[cfg(target_os = "windows")]
fn ensure_layered_window(window: &Window) {
    let Some(hwnd) = window_hwnd(window) else {
        return;
    };
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        if style & WS_EX_LAYERED == 0 {
            set_layered_style(hwnd, style);
            use std::sync::atomic::{AtomicBool, Ordering};
            static REPORTED: AtomicBool = AtomicBool::new(false);
            if !REPORTED.swap(true, Ordering::Relaxed) {
                log::info!(
                    "layered window: winit сбросил WS_EX_LAYERED при смене флагов окна — \
                     стиль возвращён"
                );
            }
        }
    }
}

/// Ставит `WS_EX_LAYERED` и заставляет систему применить стиль к окну.
#[cfg(target_os = "windows")]
fn set_layered_style(hwnd: isize, style: isize) {
    unsafe {
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style | WS_EX_LAYERED);
        SetWindowPos(
            hwnd,
            0,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
}

/// Кадр «Ноты», который система забирает из памяти.
///
/// Пиксели лежат в DIB-секции: BGRA, premultiplied alpha, строки сверху вниз.
/// Секция пересоздаётся при смене размера окна (она же задаёт размер кадра).
#[cfg(target_os = "windows")]
struct LayeredWindow {
    hwnd: isize,
    /// Хендлы хранятся ровно такими, какими их вернула система: на x64 GDI
    /// отдаёт 32-битный хендл со знаковым расширением в старших битах, и
    /// усечение до `u32` превращает его в другое (невалидное) значение.
    screen_dc: isize,
    mem_dc: isize,
    bitmap: isize,
    /// Адрес пикселей DIB (а не указатель — структура остаётся `Send`).
    bits: usize,
    width: u32,
    height: u32,
}

#[cfg(target_os = "windows")]
impl LayeredWindow {
    fn new(hwnd: isize, width: u32, height: u32) -> Option<Self> {
        let width = width.max(1);
        let height = height.max(1);
        unsafe {
            let screen_dc = GetDC(0);
            if screen_dc == 0 {
                return None;
            }
            let mem_dc = CreateCompatibleDC(screen_dc);
            if mem_dc == 0 {
                ReleaseDC(0, screen_dc);
                return None;
            }
            let info = WinBitmapInfo {
                header: WinBitmapInfoHeader {
                    bi_size: std::mem::size_of::<WinBitmapInfoHeader>() as u32,
                    bi_width: width as i32,
                    // Отрицательная высота — строки сверху вниз, как в кадре.
                    bi_height: -(height as i32),
                    bi_planes: 1,
                    bi_bit_count: 32,
                    bi_compression: BI_RGB,
                    bi_size_image: 0,
                    bi_x_pels: 0,
                    bi_y_pels: 0,
                    bi_clr_used: 0,
                    bi_clr_important: 0,
                },
                colors: [0; 3],
            };
            let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
            let bitmap = CreateDIBSection(mem_dc, &info, DIB_RGB_COLORS, &mut bits, 0, 0);
            if bitmap == 0 || bits.is_null() {
                if bitmap != 0 {
                    DeleteObject(bitmap);
                }
                DeleteDC(mem_dc);
                ReleaseDC(0, screen_dc);
                return None;
            }
            let old = SelectObject(mem_dc, bitmap);
            log::info!("layered window: DIB {width}x{height} created (old bitmap {old})");
            Some(Self {
                hwnd,
                screen_dc,
                mem_dc,
                bitmap,
                bits: bits as usize,
                width,
                height,
            })
        }
    }

    /// Копирует кадр в DIB и показывает его системе.
    fn present(&self, pixels: &[u8]) {
        let row = self.width as usize * 4;
        let len = row * self.height as usize;
        if self.bits == 0 || pixels.len() < len {
            return;
        }
        let size = WinSize {
            cx: self.width as i32,
            cy: self.height as i32,
        };
        let src = WinPoint { x: 0, y: 0 };
        let blend = WinBlendFunction {
            blend_op: AC_SRC_OVER,
            blend_flags: 0,
            source_constant_alpha: 255,
            alpha_format: AC_SRC_ALPHA,
        };
        unsafe {
            std::ptr::copy_nonoverlapping(pixels.as_ptr(), self.bits as *mut u8, len);
            SetLastError(0);
            let ok = UpdateLayeredWindow(
                self.hwnd,
                self.screen_dc,
                std::ptr::null(),
                &size,
                self.mem_dc,
                &src,
                0,
                &blend,
                ULW_ALPHA,
            );
            if ok != 0 {
                return;
            }
            let err = GetLastError();
            use std::sync::atomic::{AtomicBool, Ordering};
            static WARNED: AtomicBool = AtomicBool::new(false);
            if WARNED.swap(true, Ordering::Relaxed) {
                return;
            }
            // Без `WS_EX_LAYERED` (его сбрасывает winit) система отвечает
            // `ERROR_INVALID_PARAMETER`, и кадр не показывается вовсе — стиль
            // возвращает `ensure_layered_window` перед каждым кадром.
            let ex_style = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE);
            log::warn!(
                "UpdateLayeredWindow failed: error={err}, exstyle={ex_style:#x} \
                 (WS_EX_LAYERED: {}), visible={}, size={}x{}",
                ex_style & WS_EX_LAYERED != 0,
                IsWindowVisible(self.hwnd),
                self.width,
                self.height
            );
        }
    }
}

#[cfg(target_os = "windows")]
impl Drop for LayeredWindow {
    fn drop(&mut self) {
        unsafe {
            DeleteObject(self.bitmap);
            DeleteDC(self.mem_dc);
            ReleaseDC(0, self.screen_dc);
        }
    }
}

/// Заглушка для систем, где слоистого окна нет: кадр идёт через swapchain.
#[cfg(not(target_os = "windows"))]
struct LayeredWindow;

#[cfg(not(target_os = "windows"))]
impl LayeredWindow {
    fn new(_hwnd: isize, _width: u32, _height: u32) -> Option<Self> {
        None
    }

    fn present(&self, _pixels: &[u8]) {}
}

#[cfg(not(target_os = "windows"))]
fn window_hwnd(_window: &Window) -> Option<isize> {
    None
}

#[cfg(not(target_os = "windows"))]
fn make_layered_window(_window: &Window) {}

#[cfg(not(target_os = "windows"))]
fn ensure_layered_window(_window: &Window) {}

const TICKER_INTERVAL: Duration = Duration::from_millis(400);
/// Кадр анимации питания (включение/выключение прибора).
const POWER_FRAME: Duration = Duration::from_millis(16);
const SPECTRUM_INTERVAL: Duration = Duration::from_millis(30);
const CLOCK_INTERVAL: Duration = Duration::from_millis(250);
/// Период выборки кадров видео: 60 Гц хватает для любого контента, а
/// повторный кадр в рендер не заливается (`set_video_frame` сверяет `seq`).
const VIDEO_INTERVAL: Duration = Duration::from_millis(16);
/// Окно распознавания двойного клика мышью (winit не сообщает click count).
const DOUBLE_CLICK_DELAY: Duration = Duration::from_millis(400);
/// Допустимое смещение курсора между кликами двойного клика, физические px.
const DOUBLE_CLICK_DISTANCE: f64 = 6.0;
/// Сколько кадр видео уступает место показаниям при регулировке громкости
/// и баланса.
const VIDEO_PEEK: Duration = Duration::from_secs(1);
const DROP_DELAY: Duration = Duration::from_millis(120);
const SEEK_THROTTLE: Duration = Duration::from_millis(100);

/// Шаг громкости: одна цифра индикатора «VOL LVL» (0..10).
const VOLUME_STEP: f32 = 0.1;
/// Шаг баланса: одна из девяти рисок шкалы (4 шага в каждую сторону от центра).
const BALANCE_STEP: f32 = 0.125;
/// Шаг изменения bass/treble в дБ.
const TONE_STEP_DB: f32 = 2.0;
/// Задержка перед автоповтором удержания кнопки-регулятора.
const HOLD_DELAY: Duration = Duration::from_millis(320);
/// Период автоповтора: удержание VOL/BALANCE/BASS/TREBLE «крутит» ручку.
const HOLD_REPEAT: Duration = Duration::from_millis(60);
/// Шаг перемотки при удержании NEXT/PREV (в секундах за одно срабатывание).
const SEEK_HOLD_STEP_SECS: f64 = 1.0;
/// Период автоповтора перемотки: удержание NEXT/PREV тянет позицию трека.
const SEEK_HOLD_REPEAT: Duration = Duration::from_millis(100);
/// Минимальный интервал между применениями размера при перетаскивании угла.
///
/// События мыши приходят с частотой 125–1000 Гц, и без ограничения каждое из
/// них давало бы `SetWindowPos` + перестройку геометрии. Промежуточные шаги
/// мельче пикселя курсора не нужны, поэтому 4 мс (≈250 шагов/с) — это уже
/// «пиксель в пиксель», но очередь событий не забивается.
const RESIZE_STEP: Duration = Duration::from_millis(4);

/// Как часто во время перетаскивания перерисовывается содержимое окна.
///
/// Кадр нельзя запрашивать на каждый шаг мыши: `WM_PAINT` приходит на каждое
/// изменение размера окна, а полный кадр стоит пересоздания swapchain'а
/// (`Renderer::sync_target`), отрисовки и `present`. Замеры на 150 % DPI:
/// без ограничения цикл обрабатывает ~34 движения мыши за 0,4 с, с шагом
/// 16 мс — ~54. Шаг 16 мс оставляет содержимое плавным (кадр на каждый
/// интервал вертикальной синхронизации), а размер окна применяется чаще:
/// ~120 раз в секунду вместо ~110. Более редкие кадры (33–100 мс) дают ещё
/// десяток шагов, но картинка начинает заметно отставать от курсора.
const RESIZE_FRAME: Duration = Duration::from_millis(16);

/// Звуки «Ноты» лежат рядом со спрайтами, в отдельной папке.
const NOTA_AUDIO_DIR: &str = "assets/sprites/audio for nota_202";
/// Скорость быстрой перемотки «Ноты» относительно реального времени:
/// за секунду удержания Prev/Next плёнка проходит 16 секунд записи.
const NOTA_REWIND_SPEED: f64 = 16.0;

/// Что делать с файлами, выбранными в диалоге.
///
/// Диалоги открываются из разных мест, и раньше это различие выражалось
/// булевым `autoplay_first`, из-за чего кнопка EJECT/OPEN просто дописывала
/// выбранный трек в конец плейлиста: в «деке» оставался прежний файл, и Play
/// играл его вместо только что выбранного.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FileIntent {
    /// Только добавить в плейлист: текущий трек и «дека» не меняются
    /// (перетаскивание файлов, «Добавить треки», папки из библиотеки).
    AddOnly,
    /// Загрузить первый выбранный файл в «деку» — он становится текущим,
    /// звук пойдёт по кнопке Play (кнопка EJECT/OPEN в главном окне).
    LoadFirst,
}

/// События из фоновых потоков (диалоги выбора файлов).
#[derive(Debug)]
enum AppEvent {
    /// Пользователь выбрал файлы и указал, что с ними делать.
    FilesChosen {
        paths: Vec<PathBuf>,
        intent: FileIntent,
    },
    /// Выбран сохранённый плейлист (M3U/M3U8) для добавления в текущий.
    PlaylistChosen(PathBuf),
    /// Выбран путь для сохранения текущего плейлиста.
    PlaylistSavePath(PathBuf),
    /// Прогресс фонового поиска папок с музыкой (окно библиотеки).
    LibraryScanProgress { found: usize, scanned: usize },
    /// Поиск завершён: найденные папки с числом аудиофайлов.
    LibraryScanDone { folders: Vec<LibraryFolder> },
    /// Диалог закрыт без выбора.
    DialogClosed,
}

const AUDIO_EXTENSIONS: &[&str] = &[
    "mp3", "flac", "wav", "ogg", "oga", "opus", "m4a", "m4b", "aac", "wma", "aiff", "aif", "alac",
    "mp4", "mka", "ape", "wv",
];

/// Похоже ли расширение файла на поддерживаемый аудиоформат.
fn is_audio_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| {
            AUDIO_EXTENSIONS
                .iter()
                .any(|known| known.eq_ignore_ascii_case(extension))
        })
        .unwrap_or(false)
}

/// Рекурсивно собирает аудиофайлы из каталога.
fn collect_audio_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            collect_audio_files(&path, out);
        } else if is_audio_path(&path) {
            out.push(path);
        }
    }
}

/// Папка, непосредственно содержащая аудиофайлы (альбом), и их количество.
#[derive(Clone, Debug)]
struct LibraryFolder {
    path: PathBuf,
    tracks: usize,
}

/// Каталоги, в которых заведомо нет пользовательской музыки. Обход диска
/// целиком занимал бы минуты, поэтому системные и служебные папки пропускаем.
const LIBRARY_SKIP_DIRS: &[&str] = &[
    "Windows",
    "Program Files",
    "Program Files (x86)",
    "ProgramData",
    "$Recycle.Bin",
    "System Volume Information",
    "Recovery",
    "PerfLogs",
    "Windows.old",
    "AppData",
    "node_modules",
    ".git",
    "target",
    "Temp",
];

/// Максимальная глубина обхода. Альбомы обычно лежат не глубже
/// `Диск:\Музыка\Исполнитель\Альбом`, а полный обход больших дисков
/// без ограничения занимает слишком долго.
const LIBRARY_MAX_DEPTH: usize = 8;

/// Стоит ли заходить в подкаталог при поиске музыки.
fn library_should_descend(path: &Path, name: &str) -> bool {
    if name.starts_with('.') || name.starts_with('$') {
        return false;
    }
    if LIBRARY_SKIP_DIRS
        .iter()
        .any(|skip| skip.eq_ignore_ascii_case(name))
    {
        return false;
    }
    // Скрытые и системные каталоги не трогаем: там лежат служебные данные
    // Windows, а не музыка.
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
        const FILE_ATTRIBUTE_SYSTEM: u32 = 0x4;
        if let Ok(metadata) = std::fs::symlink_metadata(path) {
            let attributes = metadata.file_attributes();
            if attributes & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM) != 0 {
                return false;
            }
        }
    }
    true
}

/// Локальные диски, которые имеет смысл обходить (fixed/removable/RAM).
fn library_drives() -> Vec<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        const DRIVE_REMOVABLE: u32 = 2;
        const DRIVE_FIXED: u32 = 3;
        const DRIVE_RAMDISK: u32 = 6;
        let mask = unsafe { GetLogicalDrives() };
        let mut drives = Vec::new();
        for index in 0..26u32 {
            if mask & (1 << index) == 0 {
                continue;
            }
            let letter = (b'A' + index as u8) as char;
            let root = format!("{letter}:\\");
            let wide: Vec<u16> = root.encode_utf16().chain(std::iter::once(0)).collect();
            let kind = unsafe { GetDriveTypeW(wide.as_ptr()) };
            if matches!(kind, DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_RAMDISK) {
                drives.push(PathBuf::from(root));
            }
        }
        drives
    }
    #[cfg(not(target_os = "windows"))]
    {
        vec![PathBuf::from("/")]
    }
}

/// Фоновый поиск папок, непосредственно содержащих аудиофайлы.
///
/// Обход идёт в ширину-в-глубину по стеку и не блокирует UI: прогресс и
/// итоговый список приходят в цикл событий через `proxy`.
fn scan_library(proxy: EventLoopProxy<AppEvent>) {
    let mut stack: Vec<(PathBuf, usize)> = library_drives()
        .into_iter()
        .map(|drive| (drive, 0))
        .collect();
    let mut found: Vec<LibraryFolder> = Vec::new();
    let mut scanned = 0usize;
    let mut last_report = Instant::now();
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        scanned += 1;
        let mut tracks = 0usize;
        let mut subdirs = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                if depth < LIBRARY_MAX_DEPTH {
                    let name = entry.file_name();
                    let name = name.to_string_lossy();
                    if library_should_descend(&path, &name) {
                        subdirs.push(path);
                    }
                }
            } else if file_type.is_file() && is_audio_path(&path) {
                tracks += 1;
            }
        }
        if tracks > 0 {
            found.push(LibraryFolder {
                path: dir.clone(),
                tracks,
            });
        }
        stack.extend(subdirs.into_iter().map(|sub| (sub, depth + 1)));
        if last_report.elapsed() >= Duration::from_millis(250) {
            last_report = Instant::now();
            let progress = AppEvent::LibraryScanProgress {
                found: found.len(),
                scanned,
            };
            if proxy.send_event(progress).is_err() {
                // Цикл событий закрыт — дальше сканировать незачем.
                return;
            }
        }
    }
    found.sort_by(|a, b| a.path.cmp(&b.path));
    if proxy
        .send_event(AppEvent::LibraryScanDone { folders: found })
        .is_err()
    {
        log::warn!("Failed to send library scan result: event loop is closed");
    }
}

/// Файл кеша библиотеки: `%LOCALAPPDATA%\WINPLAYER\library.txt`.
fn library_cache_path() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(base).join("WINPLAYER").join("library.txt"))
}

/// Читает кеш библиотеки: строки вида `количество<TAB>путь`.
fn load_library_cache() -> Vec<LibraryFolder> {
    let Some(path) = library_cache_path() else {
        return Vec::new();
    };
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let mut folders = Vec::new();
    for line in text.lines() {
        let Some((count, dir)) = line.split_once('\t') else {
            continue;
        };
        let Ok(tracks) = count.trim().parse::<usize>() else {
            continue;
        };
        let dir = dir.trim();
        if dir.is_empty() {
            continue;
        }
        folders.push(LibraryFolder {
            path: PathBuf::from(dir),
            tracks,
        });
    }
    log::info!(
        "Library cache: {} folder(s) from {}",
        folders.len(),
        path.display()
    );
    folders
}

/// Сохраняет кеш библиотеки. Пути Windows не содержат табов и переводов
/// строк, поэтому формат `количество<TAB>путь` однозначен.
fn save_library_cache(folders: &[LibraryFolder]) {
    let Some(path) = library_cache_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut text = String::new();
    for folder in folders {
        text.push_str(&format!("{}\t{}\n", folder.tracks, folder.path.display()));
    }
    match std::fs::write(&path, text) {
        Ok(()) => log::info!("Library cache saved: {} folder(s)", folders.len()),
        Err(error) => log::warn!("Failed to save library cache {}: {error}", path.display()),
    }
}

/// Стандартная папка «Музыка» текущего пользователя.
///
/// Физическое имя каталога — `Music` на любой локали Windows; если папки нет,
/// отдаём профиль пользователя, чтобы диалог всё равно не открывался в
/// случайном месте, запомненном Windows.
fn music_folder() -> Option<PathBuf> {
    let profile = PathBuf::from(std::env::var_os("USERPROFILE")?);
    let music = profile.join("Music");
    Some(if music.is_dir() { music } else { profile })
}

// §5.1: масштаб окна s в диапазоне 0.5..3.0; зона захвата нижнего правого
// угла ("болтика") — max(16 * s * dpi_scale, 14) physical px.
const SCALE_MIN: f64 = 0.5;
const SCALE_MAX: f64 = 3.0;

#[cfg(target_os = "windows")]
#[repr(C)]
struct Win32Point {
    x: i32,
    y: i32,
}

#[cfg(target_os = "windows")]
#[link(name = "user32")]
unsafe extern "system" {
    fn GetCursorPos(point: *mut Win32Point) -> i32;
    fn SetCapture(hwnd: isize) -> isize;
    fn ReleaseCapture() -> i32;
}

// Перечисление дисков для библиотеки. Типы дисков: 2 — съёмный,
// 3 — фиксированный, 6 — RAM-диск. Сетевые и CD-ROM пропускаем: их обход
// либо очень медленный, либо вообще не имеет смысла без носителя.
#[cfg(target_os = "windows")]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetLogicalDrives() -> u32;
    fn GetDriveTypeW(root_path_name: *const u16) -> u32;
}

fn global_cursor_position() -> Option<PhysicalPosition<i32>> {
    #[cfg(target_os = "windows")]
    {
        let mut point = Win32Point { x: 0, y: 0 };
        if unsafe { GetCursorPos(&mut point) } != 0 {
            return Some(PhysicalPosition::new(point.x, point.y));
        }
    }
    None
}

#[cfg(target_os = "windows")]
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Win32Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[cfg(target_os = "windows")]
#[repr(C)]
struct Win32MonitorInfo {
    cb_size: u32,
    rc_monitor: Win32Rect,
    rc_work: Win32Rect,
    flags: u32,
}

#[cfg(target_os = "windows")]
const MONITOR_DEFAULTTONEAREST: u32 = 2;

#[cfg(target_os = "windows")]
#[link(name = "user32")]
unsafe extern "system" {
    fn MonitorFromWindow(hwnd: isize, flags: u32) -> isize;
    fn GetMonitorInfoW(monitor: isize, info: *mut Win32MonitorInfo) -> i32;
}

/// Рабочая область монитора окна в физических пикселях: `[x0, y0, x1, y1]`.
///
/// `winit` отдаёт полный размер монитора — вместе с панелью задач. Окно,
/// прижатое к нижней грани монитора (библиотека ставится справа от плейлиста
/// и упирается в край), прячет нижний блок кнопок под панелью задач: кнопка
/// «ADD SELECTED» физически недоступна для мыши. Поэтому все прижатия к краю
/// считаются по `rcWork`, а не по габаритам монитора.
fn monitor_work_area(window: &Window) -> Option<[i32; 4]> {
    #[cfg(target_os = "windows")]
    {
        let Ok(handle) = window.window_handle() else {
            return None;
        };
        let RawWindowHandle::Win32(win32) = handle.as_raw() else {
            return None;
        };
        let hwnd: isize = win32.hwnd.get();
        let mut info = Win32MonitorInfo {
            cb_size: std::mem::size_of::<Win32MonitorInfo>() as u32,
            rc_monitor: Win32Rect::default(),
            rc_work: Win32Rect::default(),
            flags: 0,
        };
        unsafe {
            let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            if monitor != 0 && GetMonitorInfoW(monitor, &mut info) != 0 {
                return Some([
                    info.rc_work.left,
                    info.rc_work.top,
                    info.rc_work.right,
                    info.rc_work.bottom,
                ]);
            }
        }
    }
    let _ = window;
    None
}

#[cfg(target_os = "windows")]
#[link(name = "user32")]
unsafe extern "system" {
    fn SetWindowPos(
        hwnd: isize,
        insert_after: isize,
        x: i32,
        y: i32,
        cx: i32,
        cy: i32,
        flags: u32,
    ) -> i32;
    fn GetWindowRect(hwnd: isize, rect: *mut Win32Rect) -> i32;
}

#[cfg(target_os = "windows")]
const SWP_NOSIZE: u32 = 0x0001;
#[cfg(target_os = "windows")]
const SWP_NOMOVE: u32 = 0x0002;
#[cfg(target_os = "windows")]
const SWP_NOZORDER: u32 = 0x0004;
#[cfg(target_os = "windows")]
const SWP_NOACTIVATE: u32 = 0x0010;
#[cfg(target_os = "windows")]
const SWP_SHOWWINDOW: u32 = 0x0040;
/// `HWND_TOPMOST` для `SetWindowPos`.
#[cfg(target_os = "windows")]
const HWND_TOPMOST: isize = -1;

/// Перемещает окно по физическим координатам левого верхнего угла.
///
/// `winit::set_outer_position` шлёт `SWP_ASYNCWINDOWPOS`, и на старте запрос
/// терялся: окно оставалось в позиции создания (плейлист при этом
/// переезжал). Здесь тот же `SetWindowPos`, но синхронный, поэтому раскладка
/// применяется до следующего показа окна.
fn move_window(window: &Window, x: i32, y: i32) {
    #[cfg(target_os = "windows")]
    {
        if let Ok(handle) = window.window_handle()
            && let RawWindowHandle::Win32(win32) = handle.as_raw()
        {
            let hwnd: isize = win32.hwnd.get();
            unsafe {
                SetWindowPos(
                    hwnd,
                    0,
                    x,
                    y,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            return;
        }
    }
    window.set_outer_position(PhysicalPosition::new(x, y));
}

/// Поднимает окно поверх всех остальных и передаёт ему фокус.
///
/// Нужно полноэкранному видео: оно создаётся позже остальных окон и без
/// явного `SetWindowPos(HWND_TOPMOST)` остаётся под главным окном и
/// плейлистом — на экране видна только рамка интерфейса.
fn raise_window_topmost(window: &Window) {
    #[cfg(target_os = "windows")]
    {
        if let Ok(handle) = window.window_handle()
            && let RawWindowHandle::Win32(win32) = handle.as_raw()
        {
            let hwnd: isize = win32.hwnd.get();
            unsafe {
                SetWindowPos(
                    hwnd,
                    HWND_TOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
                );
            }
        }
    }
    window.focus_window();
}

/// Габариты окна на экране (физические пиксели): `[x0, y0, x1, y1]`.
fn window_rect(window: &Window) -> Option<[i32; 4]> {
    #[cfg(target_os = "windows")]
    {
        if let Ok(handle) = window.window_handle()
            && let RawWindowHandle::Win32(win32) = handle.as_raw()
        {
            let hwnd: isize = win32.hwnd.get();
            let mut rect = Win32Rect::default();
            if unsafe { GetWindowRect(hwnd, &mut rect) } != 0 {
                return Some([rect.left, rect.top, rect.right, rect.bottom]);
            }
        }
    }
    let _ = window;
    None
}

/// Захват/освобождение мыши окном на время перетаскивания и изменения размера.
///
/// Без `SetCapture` Windows присылает `WM_MOUSEMOVE` только пока курсор внутри
/// окна. При перетаскивании угла окно физически не может успевать за мышью на
/// обеих осях сразу (пропорции жёстко зафиксированы), курсор выходит за границу
/// и событие `CursorMoved` перестаёт приходить — ресайз замирает, пока мышь не
/// вернётся внутрь окна. С захватом поток событий не прерывается, и окно
/// продолжает тянуться, даже если курсор убежал далеко за его пределы.
fn capture_cursor(window: &Window, capture: bool) {
    #[cfg(target_os = "windows")]
    {
        let Ok(handle) = window.window_handle() else {
            return;
        };
        let RawWindowHandle::Win32(win32) = handle.as_raw() else {
            return;
        };
        let hwnd: isize = win32.hwnd.get();
        unsafe {
            if capture {
                let _ = SetCapture(hwnd);
            } else {
                let _ = ReleaseCapture();
            }
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (window, capture);
    }
}

struct App {
    states: Vec<WindowState>,
    next_ticker: Instant,
    next_spectrum: Instant,
    /// Момент последнего тика индикаторов: по нему считается `dt`, поэтому
    /// анимация не замедляется, если цикл проснулся позже срока.
    last_spectrum_tick: Instant,
    next_clock: Instant,
    modifiers: ModifiersState,
    audio: AudioDriver,
    playlist: AudioPlaylist,
    pending_drops: Vec<PathBuf>,
    drop_deadline: Option<Instant>,
    /// Пути из командной строки, добавляются после создания окон.
    startup_paths: Vec<PathBuf>,
    last_seek: Instant,
    last_logged_path: Option<PathBuf>,
    /// Какие окна были видимы до перехода в режим кассеты.
    kassette_hidden: Vec<WindowKind>,
    /// Защита от быстрых повторных кликов в режиме кассеты.
    last_track_change: Instant,
    /// Кнопка, которую пользователь держит нажатой (автоповтор/перемотка).
    hold: Option<HoldRepeat>,
    /// Активная перемотка «Ноты» (Prev/Next) по общему таймлайну плейлиста.
    nota_rewind: Option<NotaRewind>,
    /// Корень ресурсов (каталог, внутри которого лежит `assets`).
    assets: PathBuf,
    /// Открыт ли сейчас диалог выбора файлов (второй не запускаем).
    dialog_open: bool,
    /// Последняя папка, выбранная в диалогах этой сессии. Нужна, чтобы
    /// проводник не открывался в случайном месте, запомненном Windows.
    dialog_dir: Option<PathBuf>,
    /// Прокси event loop: диалоги работают в фоновом потоке и возвращают
    /// результат событием, не блокируя отрисовку и закрытие окон.
    proxy: EventLoopProxy<AppEvent>,
    /// Общий GPU-контекст (Instance, Adapter, Device, Queue) на все окна.
    gpu: GpuContext,
    /// Момент прошлого шага анимации питания (включение/выключение прибора).
    last_power_tick: Instant,
    /// Найденные папки с аудиофайлами для окна библиотеки.
    library: Vec<LibraryFolder>,
    /// Идёт ли сейчас фоновый обход дисков.
    library_scanning: bool,
    /// Сколько папок уже найдено в текущем обходе (для строки статуса).
    library_found: usize,
    /// Сколько каталогов уже просмотрено в текущем обходе.
    library_scanned: usize,
    /// Декодер видеопотока текущего файла (Media Foundation).
    video: VideoPlayer,
    /// Главное окно сейчас показывает видео: показания ЖК-дисплея в поле
    /// погашены, а подложка `video_window` стала чёрным экраном.
    video_active: bool,
    /// Номер последнего кадра, отданного в рендер.
    video_seq: u64,
    /// Когда в следующий раз забрать кадр из декодера.
    next_video: Instant,
    /// Полноэкранное окно видео (открывается двойным кликом в видеополе).
    video_fullscreen: Option<FullscreenVideo>,
    /// Время и позиция последнего левого клика по видеополю: по паре
    /// кликов распознаётся двойной (winit не отдаёт click count).
    video_click: Option<(Instant, PhysicalPosition<f64>)>,
    /// Время и позиция последнего левого клика в полноэкранном окне видео.
    fullscreen_click: Option<(Instant, PhysicalPosition<f64>)>,
    /// Курсор в полноэкранном окне (для распознавания двойного клика).
    fullscreen_cursor: PhysicalPosition<f64>,
    /// До какого момента кадр видео скрыт, чтобы показать громкость/баланс.
    video_peek_until: Option<Instant>,
    /// Последние применённые громкость и баланс — по их изменению включается
    /// временный показ показаний. `None` до первой синхронизации.
    last_volume: Option<f64>,
    last_balance: Option<f64>,
}

/// Состояние удержания кнопки (автоповтор регулятора или перемотка).
#[derive(Clone, Copy, Debug)]
struct HoldRepeat {
    action: ButtonAction,
    window: WindowId,
    /// Момент следующего срабатывания автоповтора.
    next: Instant,
    /// Был ли уже хотя бы один автоповтор (тогда клик при отпускании не считается).
    repeated: bool,
}

impl HoldRepeat {
    /// Повторяются только ступенчатые регуляторы (громкость/баланс/тембр).
    fn is_repeatable(action: ButtonAction) -> bool {
        matches!(
            action,
            ButtonAction::VolumeUp
                | ButtonAction::VolumeDown
                | ButtonAction::BalanceLeft
                | ButtonAction::BalanceRight
                | ButtonAction::BassUp
                | ButtonAction::BassDown
                | ButtonAction::TrebleUp
                | ButtonAction::TrebleDown
        )
    }

    /// Удержание NEXT/PREV включает перемотку вместо переключения трека.
    fn is_seek(action: ButtonAction) -> bool {
        matches!(action, ButtonAction::Next | ButtonAction::Previous)
    }

    /// Кнопки, для которых удержание имеет собственное действие.
    fn is_holdable(action: ButtonAction) -> bool {
        Self::is_repeatable(action) || Self::is_seek(action)
    }
}

/// Активная перемотка «Ноты».
///
/// Prev/Next — не переключение трека, а быстрая перемотка плёнки: позиция
/// двигается по общему таймлайну плейлиста, а при пересечении границы трека
/// открывается соседний файл и ставится на нужное место.
struct NotaRewind {
    /// `+1` — вперёд (Next), `-1` — назад (Prev).
    direction: i8,
    /// Позиция от начала плейлиста, секунды.
    position: f64,
}

struct WindowState {
    kind: WindowKind,
    window: Arc<Window>,
    renderer: Renderer,
    cursor: PhysicalPosition<f64>,
    scale: f64,
    /// Логический размер окна (у кассеты зависит от выбранного скина).
    base_size: [f32; 2],
    drag: Option<WindowDrag>,
    resize: Option<WindowResize>,
    /// Зона изменения размера под курсором (угол или нижняя грань).
    resize_hover: Option<ResizeEdge>,
    /// Слоистое окно «Ноты» (`None` — кадр идёт через swapchain).
    layered: Option<LayeredWindow>,
    /// Когда окно рисовало кадр в последний раз (троттлинг живого ресайза).
    last_frame: Instant,
}

impl WindowState {
    /// Рисует кадр и, если окно слоистое, отдаёт его системе.
    ///
    /// Для слоистого окна пиксели кадра копируются в DIB-секцию и уходят в
    /// `UpdateLayeredWindow` — это единственный путь получить попиксельную
    /// прозрачность там, где поверхность умеет только `Opaque`.
    fn render_frame(&mut self) -> Result<(), RenderError> {
        self.renderer.render()?;
        let Some((pixels, size)) = self.renderer.layered_frame() else {
            return Ok(());
        };
        let Some(hwnd) = window_hwnd(&self.window) else {
            return Ok(());
        };
        // winit пересобирает `GWL_EXSTYLE` из своих флагов при каждом
        // `set_visible`: стиль возвращается перед каждым кадром, иначе
        // `UpdateLayeredWindow` отвечает 87 и окно остаётся пустым.
        ensure_layered_window(&self.window);
        let matches = self
            .layered
            .as_ref()
            .is_some_and(|layered| layered.width == size.width && layered.height == size.height);
        if !matches {
            self.layered = LayeredWindow::new(hwnd, size.width, size.height);
            if self.layered.is_none() {
                log::warn!(
                    "layered window: не удалось создать DIB {}x{}",
                    size.width,
                    size.height
                );
                return Ok(());
            }
        }
        if let Some(layered) = self.layered.as_ref() {
            layered.present(pixels);
        }
        Ok(())
    }
}

/// Полноэкранное окно видео. Живёт отдельно от [`WindowState`]: у него нет
/// спрайтов и png-фона, только поверхность с кадром.
struct FullscreenVideo {
    window: Arc<Window>,
    surface: VideoSurface,
    /// Номер кадра, уже загруженного в `surface`.
    seq: u64,
}

#[derive(Clone)]
struct WindowDrag {
    last_cursor: PhysicalPosition<i32>,
    attached: Vec<WindowKind>,
    moved: bool,
}

/// За какую грань тянется окно.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResizeEdge {
    /// Правый нижний угол: пропорциональное масштабирование (соотношение сторон).
    Corner,
    /// Нижняя грань: меняется только высота, ширина остаётся прежней.
    Bottom,
}

#[derive(Clone)]
struct WindowResize {
    edge: ResizeEdge,
    start_cursor: PhysicalPosition<i32>,
    start_outer: PhysicalPosition<i32>,
    start_size: PhysicalSize<u32>,
    attached: Vec<(WindowKind, PhysicalPosition<i32>)>,
    /// Когда размер применялся в последний раз (троттлинг живого ресайза).
    last_apply: Instant,
}

impl App {
    fn new(startup_paths: Vec<PathBuf>, gpu: GpuContext, proxy: EventLoopProxy<AppEvent>) -> Self {
        let now = Instant::now();
        Self {
            states: Vec::new(),
            next_ticker: now + TICKER_INTERVAL,
            next_spectrum: now + SPECTRUM_INTERVAL,
            last_spectrum_tick: now,
            next_clock: now + CLOCK_INTERVAL,
            modifiers: ModifiersState::default(),
            audio: AudioDriver::new().expect("audio driver init"),
            playlist: AudioPlaylist::new(),
            pending_drops: Vec::new(),
            drop_deadline: None,
            startup_paths,
            last_seek: Instant::now(),
            last_logged_path: None,
            kassette_hidden: Vec::new(),
            last_track_change: Instant::now(),
            hold: None,
            nota_rewind: None,
            assets: asset_root(),
            dialog_open: false,
            dialog_dir: None,
            proxy,
            gpu,
            last_power_tick: now,
            library: load_library_cache(),
            library_scanning: false,
            library_found: 0,
            library_scanned: 0,
            video: VideoPlayer::new(),
            video_active: false,
            video_seq: 0,
            next_video: now,
            video_fullscreen: None,
            video_click: None,
            fullscreen_click: None,
            fullscreen_cursor: PhysicalPosition::new(0.0, 0.0),
            video_peek_until: None,
            last_volume: None,
            last_balance: None,
        }
    }

    fn state_mut(&mut self, window_id: WindowId) -> Option<&mut WindowState> {
        self.states
            .iter_mut()
            .find(|state| state.window.id() == window_id)
    }

    fn state_index(&self, window_id: WindowId) -> Option<usize> {
        self.states
            .iter()
            .position(|state| state.window.id() == window_id)
    }

    fn main_mut(&mut self) -> Option<&mut WindowState> {
        self.states
            .iter_mut()
            .find(|state| state.kind == WindowKind::Main)
    }

    /// Нужен ли цикл на каждый тик индикаторов ([`SPECTRUM_INTERVAL`]).
    ///
    /// Пока идёт воспроизведение или стрелки затухают, окно будится 33 раза в
    /// секунду; в тишине (пауза, стоп, погашенный прибор) — нет.
    fn spectrum_active(&self) -> bool {
        if self.audio.state() == AudioPlaybackState::Playing || self.nota_rewind.is_some() {
            return true;
        }
        self.states
            .iter()
            .filter(|state| state.window.is_visible() == Some(true))
            .any(|state| !state.renderer.indicators_idle())
    }

    fn handle_button_action(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        action: ButtonAction,
    ) {
        match action {
            ButtonAction::Close => {
                let main = self
                    .states
                    .iter()
                    .any(|state| state.window.id() == window_id && state.kind == WindowKind::Main);
                if main {
                    event_loop.exit();
                } else if let Some(state) = self.state_mut(window_id) {
                    state.window.set_visible(false);
                }
            }
            ButtonAction::TogglePlaylist => self.toggle_window(event_loop, WindowKind::Playlist),
            ButtonAction::ToggleKassette => self.toggle_kassette_mode(event_loop),
            // Механические клавиши «Ноты»: защёлки, звуки, аудио и перемотка.
            ButtonAction::NotaPower
            | ButtonAction::NotaRecord
            | ButtonAction::NotaSpeed9
            | ButtonAction::NotaSpeed19
            | ButtonAction::NotaKey(_)
            | ButtonAction::NotaCounterReset
            | ButtonAction::NotaStop
            | ButtonAction::NotaPrev
            | ButtonAction::NotaPlay
            | ButtonAction::NotaNext
            | ButtonAction::NotaPause => self.handle_nota_action(window_id, action),
            ButtonAction::Power => {
                // Питание прибора целиком (стрелки, дисплей, спектр, лампочка
                // кнопки) — та же сеть, что у клавиши «СЕТЬ» магнитофона.
                // Нажатие во время анимации разворачивает её обратно.
                if let Some(on) = self
                    .states
                    .iter()
                    .find(|state| state.window.id() == window_id && state.kind == WindowKind::Main)
                    .map(|state| {
                        !matches!(
                            state.renderer.power_state(),
                            PowerState::On | PowerState::Booting
                        )
                    })
                {
                    self.set_app_power(on);
                }
            }
            ButtonAction::ToggleShuffle => {
                self.toggle_shuffle();
                if let Some(state) = self.state_mut(window_id) {
                    state.window.request_redraw();
                }
            }
            ButtonAction::Play => self.play_current(),
            ButtonAction::Pause => self.toggle_pause(),
            ButtonAction::TogglePlayPause => self.toggle_pause(),
            ButtonAction::Stop => self.stop_playback(),
            ButtonAction::StopEject => {
                if self.audio.state() == AudioPlaybackState::Stopped {
                    self.eject_file();
                } else {
                    self.stop_playback();
                }
            }
            ButtonAction::Previous => self.previous_track(),
            ButtonAction::Next => self.next_track(),
            ButtonAction::Eject => self.eject_file(),
            ButtonAction::VolumeUp
            | ButtonAction::VolumeDown
            | ButtonAction::BalanceLeft
            | ButtonAction::BalanceRight
            | ButtonAction::BassUp
            | ButtonAction::BassDown
            | ButtonAction::TrebleUp
            | ButtonAction::TrebleDown => {
                self.step_control(window_id, action);
            }
            ButtonAction::PlAddTracks => self.open_library(event_loop),
            ButtonAction::PlAdd => self.load_playlist_async(),
            ButtonAction::PlSaveAs => self.save_playlist_async(),
            ButtonAction::PlClear => self.clear_playlist(),
            ButtonAction::LibAddSelected => self.add_library_selection(),
            // Системный обход каталогов остаётся запасным вариантом: он
            // добавляет треки сразу, минуя библиотеку.
            ButtonAction::LibBrowse => self.pick_folders_async(),
            ButtonAction::LibRefresh => self.start_library_scan(true),
        }
        for state in &self.states {
            state.window.request_redraw();
        }
    }

    /// Обрабатывает нажатие механической клавиши «Ноты».
    ///
    /// `nota_press` меняет защёлки; по его результату здесь звучат эффекты,
    /// а затем аудиодвижок приводится в соответствие с новым состоянием:
    /// Play запускает трек, Prev/Next включают перемотку, Stop и выключение
    /// питания ставят звук на паузу.
    fn handle_nota_action(&mut self, window_id: WindowId, action: ButtonAction) {
        let press = {
            let Some(state) = self.state_mut(window_id) else {
                return;
            };
            if state.kind != WindowKind::Nota {
                return;
            }
            state.renderer.nota_press(action)
        };

        if press.stop {
            self.play_nota_sound("stop.mp3", false);
        }
        if press.pressed {
            self.play_nota_sound("pressed.mp3", false);
        }
        if press.power {
            self.play_nota_sound("pressed_on.mp3", false);
        }

        // Повторное нажатие уже защёлкнутой клавиши молчит и ничего не меняет.
        if !press.changed && !press.stop && !press.power {
            return;
        }

        match action {
            ButtonAction::NotaPower => self.nota_apply_power(press.status),
            ButtonAction::NotaPause => self.nota_apply_pause(press.status),
            ButtonAction::NotaSpeed9 | ButtonAction::NotaSpeed19 => {
                self.nota_apply_speed(press.status)
            }
            ButtonAction::NotaStop
            | ButtonAction::NotaPrev
            | ButtonAction::NotaPlay
            | ButtonAction::NotaNext => self.nota_apply_transport(press.status),
            // Запись и маленькие клавиши — только защёлки и щелчки, звук не
            // трогаем.
            _ => {}
        }
    }

    /// Скорость ленты «Ноты»: 19,05 см/с — обычный темп (1.0x), 9,53 —
    /// вдвое медленнее (0.5x, звук на октаву ниже).
    fn nota_apply_speed(&mut self, status: NotaStatus) {
        self.audio
            .set_speed(if status.speed_19 { 1.0 } else { 0.5 });
    }

    fn nota_sound_path(&self, name: &str) -> PathBuf {
        self.assets.join(NOTA_AUDIO_DIR).join(name)
    }

    fn play_nota_sound(&self, name: &str, looped: bool) {
        self.audio.play_effect(&self.nota_sound_path(name), looped);
    }

    /// Питание «Ноты» — это сеть всего прибора.
    ///
    /// Клавиша «СЕТЬ» на магнитофоне включает и выключает ту же сеть, что и
    /// кнопка питания главного окна: главное окно проходит свою анимацию
    /// включения (в мини-режиме оно скрыто), а лампа, шкалы и мотор
    /// магнитофона реагируют сразу. Звук появляется, когда питание поднимется
    /// (см. [`App::nota_on_power_up`]).
    fn nota_apply_power(&mut self, status: NotaStatus) {
        self.set_app_power(status.power_on);
        // Прибор мог быть уже включён (защёлки разошлись): тогда ленту
        // досводим сразу, не дожидаясь конца анимации.
        if status.power_on && self.is_power_on() {
            self.nota_on_power_up();
        }
    }

    /// Включает или выключает прибор целиком.
    ///
    /// Сеть одна на все окна, поэтому здесь же приводится к ней питание
    /// магнитофона. Выключение сразу снимает перемотку и ставит трек на
    /// паузу; короткие щелчки дозвучивают.
    fn set_app_power(&mut self, on: bool) {
        let current = self
            .main_mut()
            .map(|state| state.renderer.power_state())
            .unwrap_or(PowerState::Off);
        let is_on = matches!(current, PowerState::On | PowerState::Booting);
        if on == is_on {
            return;
        }
        let toggled = self
            .main_mut()
            .is_some_and(|state| state.renderer.toggle_power());
        if !toggled {
            return;
        }
        if let Some(main) = self.main_mut() {
            main.window.request_redraw();
        }
        self.last_power_tick = Instant::now();
        self.sync_nota_power(on);
        log::info!("Power: {}", if on { "on" } else { "off" });
        if !on {
            // На выключенном приборе не должно быть слышно музыки. Короткие
            // щелчки не глушим: нажатие «СЕТЬ» само играет `pressed_on.mp3`,
            // и оно должно дозвучать.
            self.cancel_nota_rewind(false);
            self.audio.pause();
            // Кадр видео гаснет вместе с табло: иначе последний кадр
            // остаётся поверх окна и закрывает выключение.
            self.hide_video();
        }
        self.set_playback_ui();
    }

    /// Приводит питание окна «Ноты» к состоянию прибора.
    fn sync_nota_power(&mut self, on: bool) {
        for state in &mut self.states {
            if state.kind == WindowKind::Nota && state.renderer.set_nota_power(on) {
                state.window.request_redraw();
            }
        }
    }

    /// Сообщает окну «Ноты», заправлена ли лента: есть ли треки в плейлисте.
    ///
    /// На пустом плейлисте магнитофон стоит без катушек и плёнки — это
    /// состояние ведёт приложение, потому что катушки рисует только `wp-ui`
    /// (см. `Renderer::set_nota_tracks`). Проверка дешёвая, поэтому она
    /// выполняется на каждом витке цикла событий: так состояние не разойдётся
    /// ни с добавлением треков, ни с очисткой плейлиста.
    fn sync_nota_tracks(&mut self) {
        let tracks = !self.playlist.is_empty();
        for state in &mut self.states {
            if state.kind == WindowKind::Nota && state.renderer.set_nota_tracks(tracks) {
                // Вместе с лентой меняется и силуэт окна: катушки свисают за
                // корпус, и без них оконный регион должен стать уже.
                refresh_nota_shape(state);
                state.window.request_redraw();
            }
        }
    }

    /// Останавливает магнитофон, если у него нажата клавиша транспорта.
    ///
    /// Нужен, когда лента на приборе появилась: крутить пустой магнитофон
    /// больше нечего, защёлка транспорта должна отщёлкнуться, а механика —
    /// опуститься. Нажатие идёт тем же путём, что и клик по Stop, поэтому
    /// звучит щелчок, а аудио приводится в соответствие с новой защёлкой.
    fn stop_nota_transport(&mut self) {
        let Some(window_id) = self
            .states
            .iter()
            .find(|state| {
                state.kind == WindowKind::Nota
                    && state
                        .renderer
                        .nota_status()
                        .is_some_and(|status| status.transport != NotaTransport::None)
            })
            .map(|state| state.window.id())
        else {
            return;
        };
        log::info!("Nota: tape loaded, transport stops");
        self.handle_nota_action(window_id, ButtonAction::NotaStop);
        if let Some(state) = self.state_mut(window_id) {
            state.window.request_redraw();
        }
    }

    /// Питание поднялось: магнитофон досводит ленту.
    ///
    /// Запускается уже вставшая под головки лента, если на магнитофоне
    /// защёлкнут Play. Нажатая пауза уважается: Play с паузой остаётся
    /// молчащим.
    fn nota_on_power_up(&mut self) {
        let Some(state) = self.states.iter().find(|state| {
            state.kind == WindowKind::Nota && state.window.is_visible() == Some(true)
        }) else {
            return;
        };
        let Some(status) = state.renderer.nota_status() else {
            return;
        };
        match status.transport {
            NotaTransport::Play if !status.paused => {
                log::info!("Nota: power up, tape starts");
                self.play_current();
            }
            NotaTransport::Prev => self.begin_nota_rewind(-1),
            NotaTransport::Next => self.begin_nota_rewind(1),
            _ => {}
        }
    }

    /// Пауза управляет только защёлкой Play и не отжимает её.
    fn nota_apply_pause(&mut self, status: NotaStatus) {
        if status.power_on && status.transport == NotaTransport::Play {
            if status.paused {
                self.audio.pause();
            } else {
                self.play_current();
            }
            self.set_playback_ui();
        }
    }

    /// Stop/Prev/Play/Next: приводит аудио к новой защёлке транспорта.
    fn nota_apply_transport(&mut self, status: NotaStatus) {
        if !status.power_on {
            self.cancel_nota_rewind(true);
            self.audio.pause();
            self.set_playback_ui();
            return;
        }
        match status.transport {
            NotaTransport::Play => {
                self.cancel_nota_rewind(false);
                if status.paused {
                    self.audio.pause();
                } else {
                    self.play_current();
                }
            }
            NotaTransport::Prev => self.begin_nota_rewind(-1),
            NotaTransport::Next => self.begin_nota_rewind(1),
            NotaTransport::None => {
                self.cancel_nota_rewind(false);
                self.audio.pause();
            }
        }
        // Любая смена защёлки — повод перерисовать катушки сразу, не дожидаясь
        // очередного тика индикаторов: иначе между нажатием и первым кадром
        // вращения (или кивком после Stop) виден простой.
        self.next_spectrum = Instant::now();
        self.last_spectrum_tick = self.next_spectrum;
        self.set_playback_ui();
    }

    /// Останавливает перемотку и снимает зацикленный `rewind.mp3`.
    fn cancel_nota_rewind(&mut self, pause: bool) {
        self.nota_rewind = None;
        self.audio.clear_looped_effects();
        if pause {
            self.audio.pause();
        }
    }

    /// Начинает быструю перемотку в заданную сторону.
    fn begin_nota_rewind(&mut self, direction: i8) {
        // Перемотка идёт без звука трека: ставим его на паузу с сохранением
        // позиции. Эффект мотора живёт в отдельном микшере и слышен на паузе.
        self.audio.pause();
        self.audio.clear_looped_effects();
        self.set_playback_ui();
        let position = self.nota_timeline_position();
        self.nota_rewind = Some(NotaRewind {
            direction,
            position,
        });
        self.play_nota_sound("rewind.mp3", true);
    }

    /// Текущая позиция на общем таймлайне плейлиста (секунды).
    fn nota_timeline_position(&self) -> f64 {
        let entries = self.playlist.entries();
        if entries.is_empty() {
            return 0.0;
        }
        let index = self
            .playlist
            .current_index()
            .unwrap_or(0)
            .min(entries.len() - 1);
        let before: f64 = entries[..index]
            .iter()
            .map(|entry| entry.duration_secs.max(0.0))
            .sum();
        let duration = entries[index].duration_secs.max(0.0);
        let within = if self.audio.has_track() {
            self.audio.position_secs().clamp(0.0, duration)
        } else {
            0.0
        };
        before + within
    }

    /// Раскладывает позицию таймлайна на индекс трека и локальное время.
    fn nota_split_position(&self, position: f64) -> (usize, f64) {
        let entries = self.playlist.entries();
        if entries.is_empty() {
            return (0, 0.0);
        }
        let mut before = 0.0;
        for (index, entry) in entries.iter().enumerate() {
            let duration = entry.duration_secs.max(0.0);
            if position < before + duration || index + 1 == entries.len() {
                // Не встаём ровно на конец: иначе трек тут же сообщит
                // о завершении и обработчик конца переключит плейлист.
                let local = (position - before).clamp(0.0, (duration - 0.05).max(0.0));
                return (index, local);
            }
            before += duration;
        }
        let last = entries.len() - 1;
        (last, entries[last].duration_secs.max(0.0))
    }

    /// Продвигает перемотку по таймлайну.
    ///
    /// Возвращает `true`, если позиция изменилась и окно нужно перерисовать.
    fn tick_nota_rewind(&mut self, dt_secs: f32) -> bool {
        let Some(rewind) = self.nota_rewind.as_ref() else {
            return false;
        };
        let total = self.playlist.total_duration_secs().max(0.0);
        if total <= 0.0 {
            return false;
        }
        let delta = rewind.direction as f64 * NOTA_REWIND_SPEED * dt_secs as f64;
        let position = (rewind.position + delta).clamp(0.0, total);
        let (index, local) = self.nota_split_position(position);
        let current = self.playlist.current_index();
        if let Some(rewind) = self.nota_rewind.as_mut() {
            rewind.position = position;
        }

        if Some(index) != current && index < self.playlist.entries().len() {
            // Пересекли границу трека: открываем соседний, но не запускаем
            // его — перемотка продолжает двигать позицию через seek.
            self.open_entry(index, false);
        }
        self.audio.seek_secs(local);
        self.video.seek(local);
        self.last_seek = Instant::now();
        true
    }

    /// Один шаг ступенчатого регулятора (громкость, баланс, bass, treble)
    /// и сразу же отправка значения в аудиодвижок.
    ///
    /// Используется и одиночным кликом, и автоповтором удержания кнопки,
    /// поэтому шаг везде одинаковый: громкость — 0.1 (одна цифра «VOL LVL»),
    /// баланс — 1/8 (одна риска шкалы), тембр — 2 дБ.
    fn step_control(&mut self, window_id: WindowId, action: ButtonAction) {
        let Some(state) = self.state_mut(window_id) else {
            return;
        };
        match action {
            ButtonAction::VolumeUp => state.renderer.nudge_volume(VOLUME_STEP),
            ButtonAction::VolumeDown => state.renderer.nudge_volume(-VOLUME_STEP),
            ButtonAction::BalanceLeft => state.renderer.nudge_balance(-BALANCE_STEP),
            ButtonAction::BalanceRight => state.renderer.nudge_balance(BALANCE_STEP),
            ButtonAction::BassUp => state.renderer.nudge_bass(TONE_STEP_DB),
            ButtonAction::BassDown => state.renderer.nudge_bass(-TONE_STEP_DB),
            ButtonAction::TrebleUp => state.renderer.nudge_treble(TONE_STEP_DB),
            ButtonAction::TrebleDown => state.renderer.nudge_treble(-TONE_STEP_DB),
            _ => return,
        }
        self.sync_ui_to_audio(window_id, false);
    }

    /// Применяет изменения UI к аудиодвижку (громкость, баланс, seek, тембр).
    fn sync_ui_to_audio(&mut self, window_id: WindowId, force_seek: bool) {
        let can_seek = force_seek || self.last_seek.elapsed() >= SEEK_THROTTLE;
        let (kind, volume, balance, seek, bass, treble) = {
            let Some(state) = self.state_mut(window_id) else {
                return;
            };
            let kind = state.kind;
            let volume = state.renderer.volume() as f64;
            let balance = (state.renderer.balance() as f64 - 0.5) * 2.0;
            let seek = if can_seek {
                state.renderer.take_seek()
            } else {
                None
            };
            let bass = state.renderer.bass_db() as f64;
            let treble = state.renderer.treble_db() as f64;
            (kind, volume, balance, seek, bass, treble)
        };
        match kind {
            WindowKind::Main => {
                self.audio.set_volume(volume);
                self.audio.set_balance(balance);
                self.audio.set_tone(bass as f32, treble as f32);
                // Регулировка громкости/баланса прячет кадр на секунду:
                // иначе поле видео закрывает именно те показания, по которым
                // пользователь выставляет уровень.
                let changed = self
                    .last_volume
                    .is_some_and(|last| (last - volume).abs() > 1e-4)
                    || self
                        .last_balance
                        .is_some_and(|last| (last - balance).abs() > 1e-4);
                self.last_volume = Some(volume);
                self.last_balance = Some(balance);
                if changed {
                    self.peek_video();
                }
                if let Some(seek) = seek {
                    let duration = self.audio.duration_secs();
                    let target = seek as f64 * duration;
                    self.audio.seek_secs(target);
                    self.video.seek(target);
                    self.last_seek = Instant::now();
                }
            }
            WindowKind::Playlist | WindowKind::Library => {}
            WindowKind::Kassette => {}
            WindowKind::Nota => {
                // Регуляторы «СПРОИЗВЕДЕНИЕ» магнитофона — уровни каналов
                // поверх общей громкости. В кортеже выше их нет (там ручки
                // главного окна), поэтому забираем отдельно.
                let levels = self
                    .states
                    .iter()
                    .find(|state| state.window.id() == window_id)
                    .map(|state| state.renderer.nota_play_levels())
                    .unwrap_or([1.0, 1.0]);
                self.audio
                    .set_channel_levels(levels[0] as f64, levels[1] as f64);
            }
        }
    }

    /// Прячет кадр видео на [`VIDEO_PEEK`], чтобы были видны показания
    /// громкости и баланса. Текстура кадра при этом не выбрасывается:
    /// декодер продолжает обновлять её, и по истечении паузы кадр
    /// возвращается без мигания.
    fn peek_video(&mut self) {
        if !self.video_active {
            return;
        }
        self.video_peek_until = Some(Instant::now() + VIDEO_PEEK);
        if let Some(main) = self.main_mut() {
            main.renderer.set_video_suppressed(true);
            main.window.request_redraw();
        }
    }

    /// Синхронизирует тембр из аудиодвижка обратно в UI.
    ///
    /// Возвращает `true`, если обновились показания на табло: смена пути
    /// означает новые метаданные, тикер и позицию, то есть нужен кадр.
    /// Тихое обновление тембра само по себе ничего не рисует — значения
    /// забирает [`Self::bass_db`]/[`Self::treble_db`] при отрисовке.
    fn sync_audio_to_ui(&mut self) -> bool {
        let (bass, treble) = self.audio.tone_snapshot();
        for state in &mut self.states {
            if state.kind == WindowKind::Main {
                state
                    .renderer
                    .set_tone_from_audio(bass as f64, treble as f64);
            }
        }

        // Асинхронный open() означает, что track_info ещё недоступен сразу.
        // Логируем метаданные, когда путь сменится, и синхронизируем UI
        // (тикер/название/позиция) — sync_track_ui проверяет изменение пути
        // и не перестраивает лишний раз, поэтому безопасно вызвать каждые 250 мс.
        let mut changed = false;
        if self.audio.has_track() && !self.playlist.is_empty() {
            let new_path = self.audio.current_path();
            if new_path != self.last_logged_path {
                self.last_logged_path = new_path.clone();
                if let Some(path) = &new_path {
                    let info = self.audio.track_info();
                    log::info!(
                        "Opened: {} ({} kbps, {} Hz, {} ch, {})",
                        path.display(),
                        info.bitrate_kbps,
                        info.sample_rate_hz,
                        info.channels,
                        info.format.to_uppercase(),
                    );
                }
                // Путь сменился — обновляем бегущую строку и метаданные
                // (track_info становится доступным после асинхронного open()).
                self.sync_track_ui();
                changed = true;
            }
        }
        changed
    }

    fn current_index(&self) -> Option<usize> {
        self.playlist
            .current_index()
            .or_else(|| (!self.playlist.is_empty()).then_some(0))
    }

    /// Включён ли прибор (питание полностью поднялось). Пока идёт анимация
    /// включения, воспроизведение ещё не запускаем: пользователь должен
    /// сначала включить плеер и нажать Play.
    fn is_power_on(&self) -> bool {
        self.states
            .iter()
            .find(|state| state.kind == WindowKind::Main)
            .is_some_and(|state| state.renderer.power_state() == PowerState::On)
    }

    /// Открывает трек по индексу плейлиста.
    fn open_entry(&mut self, index: usize, autoplay: bool) {
        let Some(entry) = self.playlist.entries().get(index).cloned() else {
            log::warn!("open_entry: index {index} out of bounds");
            return;
        };
        // Добавление/выбор трека на выключенном приборе только загружает его:
        // звук должен появиться лишь после включения и нажатия Play.
        let autoplay = autoplay && self.is_power_on();
        log::info!("open_entry: index={index} path={}", entry.path.display());
        self.playlist.select(index);
        // Отправляем асинхронную команду на аудиопоток.
        self.audio.open(&entry.path);
        // Видео декодируется отдельным потоком: SourceReader сам решит,
        // есть ли в файле видеопоток (для mp3 просто ничего не покажет).
        self.video.open(&entry.path);
        self.last_logged_path = None; // Сбрасываем, чтобы залогировать при смене трека.
        if autoplay {
            self.audio.play();
            log::info!("Playback started for {}", entry.display_title());
        }
        self.sync_playlist_ui();
        self.sync_track_ui();
        self.set_playback_ui();
    }

    fn play_current(&mut self) {
        if !self.is_power_on() {
            return;
        }
        let Some(index) = self.current_index() else {
            return;
        };
        let path = self.playlist.entries()[index].path.clone();
        if self.audio.has_track() && self.audio.current_path().as_deref() == Some(path.as_path()) {
            self.audio.play();
            self.set_playback_ui();
        } else {
            self.open_entry(index, true);
        }
    }

    fn toggle_pause(&mut self) {
        if !self.is_power_on() {
            return;
        }
        match self.audio.state() {
            AudioPlaybackState::Playing => self.audio.pause(),
            AudioPlaybackState::Paused | AudioPlaybackState::Stopped => self.play_current(),
        }
        self.set_playback_ui();
    }

    fn stop_playback(&mut self) {
        self.audio.stop();
        self.video.stop();
        let duration = self.audio.duration_secs();
        self.set_playback_ui();
        if let Some(main) = self.main_mut() {
            main.renderer.set_seek_from_audio(0.0, duration);
        }
    }

    /// Минимальный интервал между переключениями треков (защита от спама кликами в кассетном режиме).
    const TRACK_CHANGE_MIN_INTERVAL_MS: u64 = 150;

    fn next_track(&mut self) {
        if !self.is_power_on() || self.playlist.is_empty() {
            return;
        }
        // Защита от быстрых повторных кликов в режиме кассеты.
        if self.last_track_change.elapsed().as_millis() < Self::TRACK_CHANGE_MIN_INTERVAL_MS as u128
        {
            return;
        }
        self.last_track_change = Instant::now();
        // Переключение продолжает воспроизведение только если трек уже
        // играл: в остановленном/паузном состоянии кнопка лишь загружает
        // следующий трек, а запуск остаётся за Play.
        let was_playing = self.audio.state() == AudioPlaybackState::Playing;
        let advanced = self.playlist.next_manual().is_some();
        if advanced {
            let index = self.playlist.current_index().unwrap_or(0);
            self.open_entry(index, was_playing);
        } else {
            self.stop_playback();
        }
    }

    fn previous_track(&mut self) {
        if !self.is_power_on() {
            return;
        }
        // Защита от быстрых повторных кликов в режиме кассеты.
        if self.last_track_change.elapsed().as_millis() < Self::TRACK_CHANGE_MIN_INTERVAL_MS as u128
        {
            return;
        }
        self.last_track_change = Instant::now();
        let was_playing = self.audio.state() == AudioPlaybackState::Playing;
        // Как в референсном плеере: если трек играет дольше 3 секунд — начинаем его заново.
        if self.audio.has_track() && self.audio.position_secs() > 3.0 {
            if was_playing {
                self.audio.restart();
            } else {
                self.audio.seek_secs(0.0);
            }
            self.video.seek(0.0);
            self.set_playback_ui();
            return;
        }
        let moved = self.playlist.prev_manual().is_some();
        if moved {
            let index = self.playlist.current_index().unwrap_or(0);
            self.open_entry(index, was_playing);
        } else if was_playing {
            self.audio.restart();
            self.video.seek(0.0);
            self.set_playback_ui();
        } else {
            self.audio.seek_secs(0.0);
            self.video.seek(0.0);
            self.set_playback_ui();
        }
    }

    /// Перемотка удержанием NEXT/PREV. Один шаг — [`SEEK_HOLD_STEP_SECS`]
    /// вперёд для NEXT и назад для PREV; вызывается автоповтором удержания.
    fn seek_hold(&mut self, window_id: WindowId, action: ButtonAction) {
        if !self.is_power_on() || !self.audio.has_track() {
            return;
        }
        let duration = self.audio.duration_secs();
        if duration <= 0.0 {
            return;
        }
        let direction = match action {
            ButtonAction::Next => 1.0,
            ButtonAction::Previous => -1.0,
            _ => return,
        };
        let target =
            (self.audio.position_secs() + direction * SEEK_HOLD_STEP_SECS).clamp(0.0, duration);
        self.audio.seek_secs(target);
        self.video.seek(target);
        self.last_seek = Instant::now();
        if let Some(main) = self.main_mut() {
            main.renderer.set_seek_from_audio(target, duration);
            main.window.request_redraw();
        }
        if let Some(state) = self.state_mut(window_id) {
            state.window.request_redraw();
        }
    }

    /// Перемотка на `delta` секунд (стрелки в полноэкранном видео).
    ///
    /// Полноэкранное окно — отдельное, поэтому обычные клавиши главного окна
    /// до него не доходят; здесь тот же путь: аудио и видео переставляются
    /// вместе, а шкала главного окна обновляется сразу.
    fn seek_by(&mut self, delta: f64) {
        if !self.is_power_on() || !self.audio.has_track() {
            return;
        }
        let duration = self.audio.duration_secs();
        if duration <= 0.0 {
            return;
        }
        let target = (self.audio.position_secs() + delta).clamp(0.0, duration);
        self.audio.seek_secs(target);
        self.video.seek(target);
        self.last_seek = Instant::now();
        if let Some(main) = self.main_mut() {
            main.renderer.set_seek_from_audio(target, duration);
            main.window.request_redraw();
        }
    }

    fn eject_file(&mut self) {
        // В окне «Открытие» можно выделить несколько треков (Ctrl/Shift):
        // первый сразу загружается в «деку», остальные добавляются в плейлист.
        // Воспроизведение не запускается — звук появляется по кнопке Play при
        // включённом приборе, но играет уже новый файл, а не прежний.
        self.pick_files_async(FileIntent::LoadFirst);
    }

    /// Стартовая папка для системных диалогов.
    ///
    /// Без явного `set_directory` Windows открывает проводник в последней
    /// папке, запомненной системой, — из-за этого «Добавить треки» могло
    /// открыться в случайном пустом каталоге. Выбираем по порядку:
    /// последняя папка этой сессии, папка текущего трека, папка первого
    /// трека плейлиста, стандартная папка «Музыка».
    fn dialog_start_dir(&self) -> Option<PathBuf> {
        if let Some(dir) = &self.dialog_dir
            && dir.is_dir()
        {
            return Some(dir.clone());
        }
        if let Some(dir) = self
            .audio
            .current_path()
            .and_then(|path| path.parent().map(Path::to_path_buf))
            && dir.is_dir()
        {
            return Some(dir);
        }
        if let Some(dir) = self
            .playlist
            .entries()
            .first()
            .and_then(|entry| entry.path.parent().map(Path::to_path_buf))
            && dir.is_dir()
        {
            return Some(dir);
        }
        music_folder()
    }

    /// Запоминает папку, из которой пользователь только что выбирал файлы.
    fn remember_dialog_dir(&mut self, path: &Path) {
        let dir = if path.is_dir() {
            path.to_path_buf()
        } else {
            match path.parent() {
                Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
                _ => return,
            }
        };
        if dir.is_dir() {
            self.dialog_dir = Some(dir);
        }
    }

    /// Открывает системное окно выбора папок с музыкой.
    ///
    /// Пользователь может отметить несколько каталогов; после подтверждения
    /// каждый из них рекурсивно сканируется на поддерживаемые аудиофайлы и
    /// найденные треки добавляются в плейлист.
    fn pick_folders_async(&mut self) {
        if self.dialog_open {
            log::info!("Folder dialog is already open, ignoring request");
            return;
        }
        self.dialog_open = true;
        let start_dir = self.dialog_start_dir();
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            let mut dialog = rfd::FileDialog::new().set_title("Add music folders");
            if let Some(dir) = start_dir {
                dialog = dialog.set_directory(dir);
            }
            let picked = dialog.pick_folders();
            let event = match picked {
                Some(paths) => AppEvent::FilesChosen {
                    paths,
                    intent: FileIntent::AddOnly,
                },
                None => AppEvent::DialogClosed,
            };
            if proxy.send_event(event).is_err() {
                log::warn!("Failed to send folder dialog result: event loop is closed");
            }
        });
    }

    /// Открывает диалог выбора сохранённого плейлиста (M3U/M3U8).
    fn load_playlist_async(&mut self) {
        if self.dialog_open {
            log::info!("Playlist dialog is already open, ignoring request");
            return;
        }
        self.dialog_open = true;
        let start_dir = self.dialog_start_dir();
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            let mut dialog = rfd::FileDialog::new()
                .set_title("Add saved playlist")
                .add_filter("Playlist", &["m3u", "m3u8"]);
            if let Some(dir) = start_dir {
                dialog = dialog.set_directory(dir);
            }
            let picked = dialog.pick_file();
            let event = match picked {
                Some(path) => AppEvent::PlaylistChosen(path),
                None => AppEvent::DialogClosed,
            };
            if proxy.send_event(event).is_err() {
                log::warn!("Failed to send playlist dialog result: event loop is closed");
            }
        });
    }

    /// Открывает диалог сохранения текущего плейлиста.
    fn save_playlist_async(&mut self) {
        if self.dialog_open {
            log::info!("Save dialog is already open, ignoring request");
            return;
        }
        if self.playlist.is_empty() {
            log::info!("Playlist is empty, nothing to save");
            return;
        }
        self.dialog_open = true;
        let start_dir = self.dialog_start_dir();
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            let mut dialog = rfd::FileDialog::new()
                .set_title("Save playlist as")
                .set_file_name("playlist.m3u8")
                .add_filter("Playlist", &["m3u8", "m3u"]);
            if let Some(dir) = start_dir {
                dialog = dialog.set_directory(dir);
            }
            let picked = dialog.save_file();
            let event = match picked {
                Some(path) => AppEvent::PlaylistSavePath(path),
                None => AppEvent::DialogClosed,
            };
            if proxy.send_event(event).is_err() {
                log::warn!("Failed to send save dialog result: event loop is closed");
            }
        });
    }

    /// Читает M3U/M3U8 и добавляет найденные треки в плейлист.
    fn load_playlist_file(&mut self, path: &Path) {
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) => {
                log::warn!("Failed to read playlist {}: {error}", path.display());
                return;
            }
        };
        let text = String::from_utf8_lossy(&bytes);
        let base = path.parent().unwrap_or_else(|| Path::new(""));
        let mut paths = Vec::new();
        for line in text.lines() {
            let line = line.trim().trim_start_matches('\u{feff}');
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let entry = PathBuf::from(line);
            let entry = if entry.is_absolute() {
                entry
            } else {
                base.join(entry)
            };
            if entry.is_file() {
                paths.push(entry);
            } else {
                log::warn!(
                    "Playlist {}: track not found: {}",
                    path.display(),
                    entry.display()
                );
            }
        }
        if paths.is_empty() {
            log::info!("Playlist {} contained no playable tracks", path.display());
            return;
        }
        log::info!(
            "Playlist {}: adding {} track(s)",
            path.display(),
            paths.len()
        );
        self.add_paths(&paths, FileIntent::AddOnly);
    }

    /// Сохраняет текущий плейлист в формате M3U8.
    fn save_playlist_file(&self, path: &Path) {
        let mut target = path.to_path_buf();
        if target.extension().is_none() {
            target.set_extension("m3u8");
        }
        let mut text = String::from("#EXTM3U\n");
        for entry in self.playlist.entries() {
            text.push_str(&format!(
                "#EXTINF:{:.0},{}\n{}\n",
                entry.duration_secs,
                entry.display_title(),
                entry.path.display()
            ));
        }
        match std::fs::write(&target, text) {
            Ok(()) => log::info!(
                "Playlist saved: {} ({} track(s))",
                target.display(),
                self.playlist.len()
            ),
            Err(error) => log::warn!("Failed to save playlist {}: {error}", target.display()),
        }
    }

    /// Открывает системный диалог выбора файлов в фоновом потоке.
    ///
    /// Раньше диалог вызывался синхронно на потоке event loop: пока он был
    /// открыт, окно не перерисовывалось и не закрывалось (плеер «зависал»).
    /// Теперь результат приходит событием [`AppEvent`], а цикл событий
    /// продолжает работать.
    fn pick_files_async(&mut self, intent: FileIntent) {
        if self.dialog_open {
            log::info!("File dialog is already open, ignoring request");
            return;
        }
        self.dialog_open = true;
        let start_dir = self.dialog_start_dir();
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            let mut dialog = rfd::FileDialog::new().add_filter(
                "Audio files",
                &[
                    "mp3", "flac", "wav", "ogg", "oga", "opus", "m4a", "m4b", "mp4", "aac",
                ],
            );
            if let Some(dir) = start_dir {
                dialog = dialog.set_directory(dir);
            }
            let picked = dialog.pick_files();
            let event = match picked {
                Some(paths) => AppEvent::FilesChosen { paths, intent },
                None => AppEvent::DialogClosed,
            };
            if proxy.send_event(event).is_err() {
                log::warn!("Failed to send file dialog result: event loop is closed");
            }
        });
    }

    fn add_paths(&mut self, paths: &[PathBuf], intent: FileIntent) {
        let mut files: Vec<PathBuf> = Vec::new();
        for path in paths {
            if path.is_dir() {
                collect_audio_files(path, &mut files);
            } else if is_audio_path(path) {
                files.push(path.clone());
            }
        }
        self.add_audio_files(files, intent);
    }

    /// Добавляет готовый список аудиофайлов в плейлист.
    ///
    /// Новые строки только появляются в списке: текущий трек в «деке» не
    /// меняется и звук не включается. Исключения — пустой плейлист (первому
    /// добавленному треку нужно быть готовым к Play) и открытие через
    /// EJECT/OPEN (`FileIntent::LoadFirst`).
    fn add_audio_files(&mut self, files: Vec<PathBuf>, intent: FileIntent) {
        let was_empty = self.playlist.is_empty();
        let indices = self.playlist.add_many(&files);
        let Some(&first) = indices.first() else {
            return;
        };
        // EJECT/OPEN загружает выбранный трек в «деку»: иначе там оставался
        // прежний файл и Play запускал его вместо только что открытого.
        if intent == FileIntent::LoadFirst || was_empty {
            // Список был пуст: первый добавленный трек становится текущим и
            // загружается (но не играет), Play запустит именно его.
            self.open_entry(first, false);
            return;
        }
        self.sync_playlist_ui();
        if let Some(state) = self
            .states
            .iter_mut()
            .find(|state| state.kind == WindowKind::Playlist)
        {
            state.renderer.select_row(first);
        }
        self.set_playback_ui();
    }

    fn remove_selected(&mut self) {
        // Удаляем только явно выделенные строки: пустое выделение — no-op,
        // иначе повторные нажатия REM удаляют текущий трек и стирают плейлист.
        let indices = self
            .states
            .iter()
            .find(|state| state.kind == WindowKind::Playlist)
            .map(|state| state.renderer.playlist_selection().to_vec())
            .unwrap_or_default();
        if indices.is_empty() {
            return;
        }
        self.playlist.remove_many(&indices);
        if self.playlist.is_empty() {
            // Плейлист пуст: гасим звук и полностью очищаем экран, иначе
            // бегущая строка продолжает показывать удалённый трек.
            self.audio.unload();
            self.clear_track_ui();
        } else {
            // Если текущий трек был удалён (или его больше нет в списке),
            // загружаем оставшийся, но не запускаем его.
            let current_path = self.audio.current_path();
            let still_present = current_path.as_ref().is_some_and(|path| {
                self.playlist
                    .entries()
                    .iter()
                    .any(|entry| &entry.path == path)
            });
            if !still_present {
                self.audio.stop();
                let index = self.playlist.current_index().unwrap_or(0);
                self.open_entry(index, false);
            }
        }
        self.sync_playlist_ui();
        if let Some(state) = self
            .states
            .iter_mut()
            .find(|state| state.kind == WindowKind::Playlist)
        {
            state.renderer.set_playlist_selection(Vec::new());
        }
        self.set_playback_ui();
    }

    /// Полностью очищает плейлист по кнопке CLEAR: убирает все треки,
    /// останавливает и выгружает текущий звук, гасит экран текущего трека.
    fn clear_playlist(&mut self) {
        if self.playlist.is_empty() {
            return;
        }
        self.playlist.clear();
        self.audio.unload();
        self.clear_track_ui();
        self.sync_playlist_ui();
        if let Some(state) = self
            .states
            .iter_mut()
            .find(|state| state.kind == WindowKind::Playlist)
        {
            state.renderer.set_playlist_selection(Vec::new());
            state.window.request_redraw();
        }
        self.set_playback_ui();
        log::info!("Playlist cleared");
    }

    fn toggle_shuffle(&mut self) {
        let next = !self.playlist.shuffle();
        self.playlist.set_shuffle(next);
        // Подсветка кнопки RANDOM должна показывать реальное состояние
        // случайного порядка, поэтому флаг пробрасываем во все окна.
        for state in &mut self.states {
            state.renderer.set_shuffle(next);
            state.window.request_redraw();
        }
        log::info!("Shuffle: {}", if next { "on" } else { "off" });
    }

    fn cycle_repeat(&mut self) {
        let mode = self.playlist.repeat().cycle();
        self.playlist.set_repeat(mode);
        log::info!("Repeat: {mode:?}");
    }

    fn sync_playlist_ui(&mut self) {
        let rows: Vec<PlaylistRow> = self
            .playlist
            .entries()
            .iter()
            .map(|entry| PlaylistRow {
                title: entry.display_title(),
                duration_secs: entry.duration_secs,
                detail: None,
            })
            .collect();
        let current = self.playlist.current_index();
        let total = self.playlist.total_duration_secs();
        if let Some(state) = self
            .states
            .iter_mut()
            .find(|state| state.kind == WindowKind::Playlist)
        {
            state.renderer.set_playlist(rows, current, total);
        }
    }

    fn sync_track_ui(&mut self) {
        let info = self.audio.track_info();
        let title = info.display_title();
        let volume = self.audio.volume();
        let balance = self.audio.balance();
        let position = self.audio.position_secs();
        let duration = self.audio.duration_secs();
        let (bass, treble) = self.audio.tone_snapshot();
        if let Some(main) = self.main_mut() {
            main.renderer.set_track_info(
                &info.format,
                info.bitrate_kbps,
                info.sample_rate_hz,
                info.channels,
            );
            main.renderer.set_ticker_text(&title);
            main.renderer.set_mix_from_audio(volume, balance);
            main.renderer.set_seek_from_audio(position, duration);
            main.renderer
                .set_tone_from_audio(bass as f64, treble as f64);
        }
        if let Some(state) = self
            .states
            .iter_mut()
            .find(|state| state.kind == WindowKind::Playlist)
        {
            state.renderer.set_playlist_position(position);
        }
        self.sync_kassette_title(&title);
    }

    /// Полностью очищает отображение текущего трека (бегущая строка, формат,
    /// время, этикетка кассеты), когда воспроизводить больше нечего.
    fn clear_track_ui(&mut self) {
        if let Some(main) = self.main_mut() {
            main.renderer.set_ticker_text("");
            main.renderer.set_track_info("", 0, 0, 0);
            main.renderer.set_seek_from_audio(0.0, 0.0);
        }
        for state in &mut self.states {
            if state.kind == WindowKind::Playlist {
                state.renderer.set_playlist_position(0.0);
            }
        }
        self.sync_kassette_title("");
    }

    /// Обновляет название трека на этикетке кассеты. Если трек сменился,
    /// визуализация кассеты выбирается случайно, а окно подгоняется под
    /// пропорции нового скина.
    fn sync_kassette_title(&mut self, title: &str) {
        let Some(state) = self
            .states
            .iter_mut()
            .find(|state| state.kind == WindowKind::Kassette)
        else {
            return;
        };
        if !state.renderer.set_kassette_title(title) {
            return;
        }
        if let Some(name) = state.renderer.kassette_skin_name() {
            state
                .window
                .set_title(&format!("{} — {name}", WindowKind::Kassette.title()));
        }
        if let Some(base) = state.renderer.kassette_base_size() {
            state.base_size = base;
            let dpi = state.window.scale_factor();
            let target = PhysicalSize::new(
                (base[0] as f64 * dpi * state.scale).round().max(1.0) as u32,
                (base[1] as f64 * dpi * state.scale).round().max(1.0) as u32,
            );
            let _ = state.window.request_inner_size(target);
            state.window.request_redraw();
        }
    }

    /// Переключает минималистичный режим: все окна скрываются, показывается
    /// кассета. Повторный вызов (кнопка KASSETTE) возвращает всё как было;
    /// правый клик по кассете открывает «Ноту-202», а правый клик по её
    /// логотипу возвращает главное окно.
    fn toggle_kassette_mode(&mut self, event_loop: &ActiveEventLoop) {
        let active = self.states.iter().any(|state| {
            matches!(state.kind, WindowKind::Kassette | WindowKind::Nota)
                && state.window.is_visible() == Some(true)
        });
        if active {
            self.exit_kassette_mode();
        } else {
            self.enter_kassette_mode(event_loop);
        }
    }

    fn enter_kassette_mode(&mut self, event_loop: &ActiveEventLoop) {
        if !self
            .states
            .iter()
            .any(|state| state.kind == WindowKind::Kassette)
        {
            match create_state(event_loop, &self.gpu, WindowKind::Kassette) {
                Ok(state) => self.states.push(state),
                Err(error) => {
                    log::error!("failed to create kassette window: {error:#}");
                    return;
                }
            }
        }

        // Запоминаем, какие окна были открыты, чтобы вернуть их обратно.
        self.kassette_hidden = self
            .states
            .iter()
            .filter(|state| {
                state.kind != WindowKind::Kassette && state.window.is_visible() == Some(true)
            })
            .map(|state| state.kind)
            .collect();

        let main_rect = self.rect_of(WindowKind::Main);
        let title = self.audio.track_info().display_title();
        if let Some(state) = self
            .states
            .iter_mut()
            .find(|state| state.kind == WindowKind::Kassette)
        {
            state.renderer.set_kassette_title(&title);
            if let Some(name) = state.renderer.kassette_skin_name() {
                state
                    .window
                    .set_title(&format!("{} — {name}", WindowKind::Kassette.title()));
            }
            if let Some(base) = state.renderer.kassette_base_size() {
                state.base_size = base;
            }
            let dpi = state.window.scale_factor();
            let width = (state.base_size[0] as f64 * dpi * state.scale)
                .round()
                .max(1.0) as u32;
            let height = (state.base_size[1] as f64 * dpi * state.scale)
                .round()
                .max(1.0) as u32;
            let _ = state
                .window
                .request_inner_size(PhysicalSize::new(width, height));

            if let Some(main) = main_rect {
                let x = main[0] + ((main[2] - main[0]) - width as i32) / 2;
                let y = main[1] + ((main[3] - main[1]) - height as i32) / 2;
                state.window.set_outer_position(PhysicalPosition::new(x, y));
            }

            state.window.set_visible(true);
            state.window.focus_window();
            state.window.request_redraw();
        }
        for state in &self.states {
            if state.kind != WindowKind::Kassette {
                state.window.set_visible(false);
            }
        }
        // Кнопка KASSETTE в главном окне остаётся подсвеченной, пока режим включён.
        if let Some(main) = self.main_mut() {
            main.renderer.set_kassette_mode(true);
            main.window.request_redraw();
        }
        log::info!("kassette mode: on");
    }

    /// Открывает катушечный магнитофон «Нота-202» поверх мини-режима.
    ///
    /// Вызывается правым кликом по кассете. Окно создаётся один раз и дальше
    /// только показывается/скрывается: так сохраняются углы катушек, питание
    /// и выбранная скорость.
    fn open_nota_view(&mut self, event_loop: &ActiveEventLoop) {
        if !self
            .states
            .iter()
            .any(|state| state.kind == WindowKind::Nota)
        {
            match create_state(event_loop, &self.gpu, WindowKind::Nota) {
                Ok(state) => self.states.push(state),
                Err(error) => {
                    log::error!("failed to create nota window: {error:#}");
                    return;
                }
            }
        }

        let reference = self
            .rect_of(WindowKind::Kassette)
            .or_else(|| self.rect_of(WindowKind::Main));
        // Питание у магнитофона то же, что у главного окна: если прибор
        // выключен, мини-режим открывается тёмным — лампа, шкалы и катушки
        // обесточены, пока не нажата «СЕТЬ».
        let power_on = self.is_power_on();
        // Лента на магнитофоне есть только при непустом плейлисте: катушки и
        // плёнка появляются вместе с первым треком (см. `sync_nota_tracks`).
        let tracks = !self.playlist.is_empty();
        let Some(state) = self
            .states
            .iter_mut()
            .find(|state| state.kind == WindowKind::Nota)
        else {
            return;
        };
        let dpi = state.window.scale_factor();
        let window_id = state.window.id();
        state.renderer.set_nota_power(power_on);
        if state.renderer.set_nota_tracks(tracks) {
            refresh_nota_shape(state);
        }
        // Музыка могла играть ещё до входа в мини-режим: защёлки «Ноты»
        // подтягиваются к плееру, иначе катушки стоят под музыку, а клавиша
        // Play не подсвечена.
        state.renderer.set_playback(match self.audio.state() {
            AudioPlaybackState::Playing => wp_ui::PlaybackState::Playing,
            AudioPlaybackState::Paused => wp_ui::PlaybackState::Paused,
            AudioPlaybackState::Stopped => wp_ui::PlaybackState::Stopped,
        });
        // На выключенном приборе пауза плеера — это следствие выключения, а не
        // нажатая клавиша паузы: защёлки не трогаем, иначе включение «СЕТИ»
        // оставило бы магнитолу молчащей с подсвеченной паузой.
        if power_on {
            state.renderer.sync_nota_playback();
        }
        let nota_status = state.renderer.nota_status();
        let width = (state.base_size[0] as f64 * dpi * state.scale)
            .round()
            .max(1.0) as u32;
        let height = (state.base_size[1] as f64 * dpi * state.scale)
            .round()
            .max(1.0) as u32;
        let _ = state
            .window
            .request_inner_size(PhysicalSize::new(width, height));
        if let Some(rect) = reference {
            let x = rect[0] + ((rect[2] - rect[0]) - width as i32) / 2;
            let y = rect[1] + ((rect[3] - rect[1]) - height as i32) / 2;
            state.window.set_outer_position(PhysicalPosition::new(x, y));
        }
        state.window.set_visible(true);
        state.window.focus_window();
        state.window.request_redraw();
        // Окно помнит выбранную скорость: приводим к ней темп плеера, иначе
        // после выхода из мини-режима трек играл бы быстрее, чем показывают
        // катушки (и наоборот).
        if let Some(status) = nota_status {
            self.audio
                .set_speed(if status.speed_19 { 1.0 } else { 0.5 });
        }
        // Регуляторы «СПРОИЗВЕДЕНИЕ» — уровни каналов: звук приводим к тому,
        // что нарисовано на панели, чтобы окно открывалось с теми же уровнями,
        // которые остались с прошлого раза.
        self.sync_ui_to_audio(window_id, false);
        // В мини-режиме остаётся видимым только одно окно.
        for other in &self.states {
            if other.kind != WindowKind::Nota {
                other.window.set_visible(false);
            }
        }
        if let Some(main) = self.main_mut() {
            main.renderer.set_kassette_mode(true);
            main.window.request_redraw();
        }
        log::info!("nota mode: on");
    }

    fn exit_kassette_mode(&mut self) {
        // «Нота» — отдельный аппарат: вне мини-режима трек играет с обычной
        // скоростью (19,05 см/с).
        self.audio.set_speed(1.0);
        // Регуляторы каналов есть только у магнитофона: в главном окне их нет,
        // поэтому убранный в ноль канал остался бы приглушённым навсегда.
        // Возвращаем полный проход; нарисованные положения ручек запоминаются,
        // и при следующем открытии «Ноты» уровень снова уйдёт в звук.
        self.audio.set_channel_levels(1.0, 1.0);
        // Перемотка «Ноты» не должна продолжать звучать после выхода из
        // мини-режима: снимаем её зацикленный эффект.
        self.cancel_nota_rewind(false);
        for state in &mut self.states {
            if matches!(state.kind, WindowKind::Kassette | WindowKind::Nota) {
                state.window.set_visible(false);
            }
        }
        let mut restore = std::mem::take(&mut self.kassette_hidden);
        if restore.is_empty() {
            restore.push(WindowKind::Main);
        }
        for kind in restore {
            if let Some(state) = self.states.iter_mut().find(|state| state.kind == kind) {
                state.window.set_visible(true);
                state.window.request_redraw();
                if kind == WindowKind::Main {
                    state.window.focus_window();
                }
            }
        }
        // Кассетный режим выключен — гасим подсветку кнопки KASSETTE.
        if let Some(main) = self.main_mut() {
            main.renderer.set_kassette_mode(false);
            main.window.request_redraw();
        }
        log::info!("kassette mode: off");
    }

    fn set_playback_ui(&mut self) -> bool {
        let state = match self.audio.state() {
            AudioPlaybackState::Playing => wp_ui::PlaybackState::Playing,
            AudioPlaybackState::Paused => wp_ui::PlaybackState::Paused,
            AudioPlaybackState::Stopped => wp_ui::PlaybackState::Stopped,
        };
        let mut changed = false;
        for window in &mut self.states {
            if window.renderer.set_playback(state) {
                changed = true;
            }
        }
        if state == wp_ui::PlaybackState::Stopped {
            let duration = self.audio.duration_secs();
            if let Some(main) = self.main_mut()
                && main.renderer.set_seek_from_audio(0.0, duration)
            {
                changed = true;
            }
        }
        changed
    }

    /// Есть ли в текущем файле видео (или оно ещё открывается) и должен ли
    /// кадр сейчас висеть в поле.
    ///
    /// На выключенном приборе видео не показывается: кадр — такой же элемент
    /// табло, как ЖК-дисплей и спектр, и вместе с ними гаснет при выключении,
    /// чтобы не закрывать анимацию погасания.
    fn video_live(&self) -> bool {
        self.is_power_on() && (self.video.has_video() || self.video.pending())
    }

    /// Гасит видеополе, не трогая открытый файл.
    ///
    /// Вызывается при выключении прибора: кадр исчезает сразу, а не через
    /// [`VIDEO_INTERVAL`], и табло успевает показать анимацию погасания.
    /// Сам декодер остаётся открытым — при включении кадр вернётся на место
    /// (см. [`Self::refresh_video`]).
    fn hide_video(&mut self) {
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
    fn refresh_video(&mut self) -> bool {
        let live = self.video_live();
        let mut redraw = false;
        if self.video_active != live {
            self.video_active = live;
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
        redraw
    }

    /// Открывает полноэкранное окно с текущим кадром.
    fn open_video_fullscreen(&mut self, event_loop: &ActiveEventLoop) {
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
        match VideoSurface::new(&self.gpu, window.clone()) {
            Ok(mut surface) => {
                // Первый кадр показываем сразу, не дожидаясь следующего тика.
                let clock = self.audio.position_secs();
                if let Some(frame) = self.video.frame_at(clock) {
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
                log::info!("video: fullscreen opened");
            }
            Err(error) => log::warn!("video: fullscreen surface: {error:#}"),
        }
    }

    /// Закрывает полноэкранное окно видео.
    fn close_video_fullscreen(&mut self) {
        self.fullscreen_click = None;
        if self.video_fullscreen.take().is_some() {
            log::info!("video: fullscreen closed");
        }
    }

    /// Проверяет, что левый клик по видеополю — второй в двойном клике.
    ///
    /// `winit` не сообщает click count, поэтому пара кликов распознаётся по
    /// времени и смещению курсора. Первый клик запоминается, второй стирает
    /// запись: тройной клик не должен открывать окно ещё раз.
    fn video_double_click(&mut self, window_id: WindowId) -> bool {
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

    /// События полноэкранного окна видео.
    fn fullscreen_event(&mut self, _event_loop: &ActiveEventLoop, event: WindowEvent) {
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
                    Key::Named(NamedKey::Space) => self.toggle_pause(),
                    Key::Named(NamedKey::ArrowRight) => {
                        let duration = self.audio.duration_secs();
                        self.seek_by(duration * 0.02);
                    }
                    Key::Named(NamedKey::ArrowLeft) => {
                        let duration = self.audio.duration_secs();
                        self.seek_by(-duration * 0.02);
                    }
                    _ => {}
                }
            }
            WindowEvent::CursorMoved { position, .. } => self.fullscreen_cursor = position,
            // Выход — такой же двойной клик левой кнопкой, как и вход.
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } => {
                let now = Instant::now();
                let cursor = self.fullscreen_cursor;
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
            _ => {}
        }
    }

    /// Автоматический переход после окончания трека (repeat/shuffle).
    fn handle_track_end(&mut self) {
        // Во время перемотки «Ноты» трек специально открыт на паузе, и
        // пересечение конца файла не должно переключать плейлист.
        if self.nota_rewind.is_some() {
            return;
        }
        if !self.is_power_on() || !self.audio.finished() {
            return;
        }
        log::info!("Track ended, handling repeat/shuffle");
        if self.playlist.repeat() == RepeatMode::One {
            log::info!("Repeat mode: One, restarting current track");
            self.audio.restart();
            self.set_playback_ui();
            return;
        }
        if self.playlist.next_auto().is_some() {
            let index = self.playlist.current_index().unwrap_or(0);
            log::info!("Auto-advancing to track index {index}");
            self.open_entry(index, true);
            return;
        }
        log::info!("No more tracks, stopping playback");
        self.audio.stop();
        self.set_playback_ui();
        self.sync_track_ui();
    }

    fn process_dropped_files(&mut self, now: Instant) {
        let Some(deadline) = self.drop_deadline else {
            return;
        };
        if now < deadline {
            return;
        }
        self.drop_deadline = None;
        let paths = std::mem::take(&mut self.pending_drops);
        if paths.is_empty() {
            return;
        }
        log::info!("Dropped {} file(s)", paths.len());
        // Перетаскивание только добавляет треки в плейлист: ни автозапуска, ни
        // подмены текущего трека в «деке» нет. Магнитофон «Нота» не исключение:
        // брошенный на него файл просто пополняет список, ленту в деку кладёт
        // пользователь (EJECT/OPEN или выбор строки).
        let was_empty = self.playlist.is_empty();
        self.add_paths(&paths, FileIntent::AddOnly);
        // Магнитофон, крутивший пустую ленту, останавливается: трек появился,
        // катушки встают на место, а лента в деку не заправляется — Play
        // остаётся за пользователем.
        if was_empty && !self.playlist.is_empty() {
            self.stop_nota_transport();
        }
    }

    /// Складывает главное окно и плейлист «стопкой»: плейлист стоит вплотную
    /// под главным окном (без зазора) и выровнен по его центру.
    ///
    /// Размеры окон не подгоняются друг под друга. У плейлиста собственные
    /// пропорции макета (2590×2981 — портретное полотно `playlist.psd`), и
    /// растягивание его до размеров главного окна (ландшафт 3007×1189)
    /// сплющивало скин: в списке оставалось две строки вместо восемнадцати,
    /// а нижний блок с кнопками уезжал вверх за пределы окна.
    ///
    /// Группа центрируется в рабочей области монитора — без панели задач,
    /// иначе нижняя грань плейлиста прячется под ней. Вызывается один раз
    /// при старте, после того как плейлист открыт.
    fn arrange_startup_windows(&mut self, event_loop: &ActiveEventLoop) {
        let Some(main) = self
            .states
            .iter()
            .find(|state| state.kind == WindowKind::Main)
        else {
            return;
        };
        let dpi = main.window.scale_factor();
        let main_size = main.window.inner_size();
        if main_size.width == 0 || main_size.height == 0 {
            return;
        }
        let width = main_size.width as i32;
        let height = main_size.height as i32;
        // Плейлист остаётся в размере своего макета (см. `window_layout`).
        let (_, playlist_size) = window_layout(WindowKind::Playlist);
        let playlist_width = (playlist_size.width * dpi).round() as i32;
        let playlist_height = (playlist_size.height * dpi).round() as i32;
        let group_width = width.max(playlist_width);
        let group_height = height + playlist_height;

        // Отступ от краёв берём по рабочей области: winit отдаёт полный
        // размер монитора, и нижняя грань плейлиста иначе уходит под панель
        // задач.
        let area = monitor_work_area(&main.window)
            .or_else(|| {
                main.window
                    .current_monitor()
                    .or_else(|| event_loop.primary_monitor())
                    .map(|monitor| {
                        let position = monitor.position();
                        let size = monitor.size();
                        [
                            position.x,
                            position.y,
                            position.x + size.width as i32,
                            position.y + size.height as i32,
                        ]
                    })
            })
            .unwrap_or([0, 0, group_width, group_height]);
        let [left, top, right, bottom] = area;
        let x = left + ((right - left) - group_width).max(0) / 2;
        let y = top + ((bottom - top) - group_height).max(0) / 2;
        let main_x = x + (group_width - width) / 2;
        let playlist_x = x + (group_width - playlist_width) / 2;
        let playlist_y = y + height;

        if let Some(main) = self
            .states
            .iter_mut()
            .find(|state| state.kind == WindowKind::Main)
        {
            move_window(&main.window, main_x, y);
        }
        if let Some(playlist) = self
            .states
            .iter_mut()
            .find(|state| state.kind == WindowKind::Playlist)
        {
            let _ = playlist.window.request_inner_size(PhysicalSize::new(
                playlist_width as u32,
                playlist_height as u32,
            ));
            move_window(&playlist.window, playlist_x, playlist_y);
            playlist.window.request_redraw();
        }
        log::info!(
            target: "wp_app",
            "startup layout: main {width}x{height} at ({main_x}, {y}), playlist {playlist_width}x{playlist_height} at ({playlist_x}, {playlist_y})"
        );
    }

    fn toggle_window(&mut self, event_loop: &ActiveEventLoop, kind: WindowKind) {
        if let Some(state) = self.states.iter_mut().find(|state| state.kind == kind) {
            let show = state.window.is_visible() != Some(true);
            state.window.set_visible(show);
            if show {
                state.window.request_redraw();
            }
        } else {
            // Ленивое создание окна при первом показе: не тратим время на
            // инициализацию WGPU и загрузку спрайтов при холодном старте.
            match create_state(event_loop, &self.gpu, kind) {
                Ok(mut state) => {
                    if let Err(error) = state.render_frame() {
                        log::warn!("first render for {} failed: {error:?}", kind.title());
                    }
                    state.window.set_visible(true);
                    state.window.request_redraw();
                    self.states.push(state);
                    if kind == WindowKind::Playlist {
                        // Окно плейлиста создаётся лениво, и треки, добавленные
                        // до его открытия (аргументы запуска, drag & drop на
                        // главное окно), иначе не попадали в свежий рендерер —
                        // список выглядел пустым.
                        self.sync_playlist_ui();
                        if let Some(state) = self.states.iter_mut().find(|state| state.kind == kind)
                        {
                            if let Some(current) = self.playlist.current_index() {
                                state.renderer.select_row(current);
                            }
                            state.window.request_redraw();
                        }
                    }
                }
                Err(error) => log::error!("failed to create {}: {error:#}", kind.title()),
            }
        }
        // Кнопка PLAYLIST главного окна светится, пока список открыт.
        if kind == WindowKind::Playlist {
            let visible = self
                .states
                .iter()
                .any(|state| state.kind == kind && state.window.is_visible() == Some(true));
            if let Some(main) = self.main_mut() {
                main.renderer.set_playlist_visible(visible);
                main.window.request_redraw();
            }
        }
    }

    /// Показывает окно, создавая его при необходимости. В отличие от
    /// `toggle_window` повторный вызов не скрывает уже открытое окно.
    fn show_window(&mut self, event_loop: &ActiveEventLoop, kind: WindowKind) {
        if let Some(state) = self.states.iter_mut().find(|state| state.kind == kind) {
            state.window.set_visible(true);
            state.window.focus_window();
            state.window.request_redraw();
            return;
        }
        match create_state(event_loop, &self.gpu, kind) {
            Ok(mut state) => {
                if let Err(error) = state.render_frame() {
                    log::warn!("first render for {} failed: {error:?}", kind.title());
                }
                state.window.set_visible(true);
                state.window.focus_window();
                state.window.request_redraw();
                self.states.push(state);
            }
            Err(error) => log::error!("failed to create {}: {error:#}", kind.title()),
        }
    }

    /// Открывает библиотеку папок с музыкой (кнопка ADD TRACK плейлиста).
    ///
    /// Если кеш пуст, сразу запускается фоновый обход дисков; иначе
    /// показывается сохранённый список, а обновление — по кнопке RESCAN.
    fn open_library(&mut self, event_loop: &ActiveEventLoop) {
        self.show_window(event_loop, WindowKind::Library);
        self.place_library_window(event_loop);
        self.sync_library_ui();
        if self.library.is_empty() && !self.library_scanning {
            self.start_library_scan(true);
        }
    }

    /// Ставит библиотеку справа от плейлиста. Если окно не помещается на
    /// монитор (например, при масштабе 150 %), оно прижимается к правому
    /// краю и может частично перекрыть плейлист — за экран не уезжает.
    fn place_library_window(&mut self, event_loop: &ActiveEventLoop) {
        let Some(playlist) = self.rect_of(WindowKind::Playlist) else {
            return;
        };
        let Some(index) = self
            .states
            .iter()
            .position(|state| state.kind == WindowKind::Library)
        else {
            return;
        };
        let size = self.states[index].window.inner_size();
        let width = size.width as i32;
        let height = size.height as i32;
        let gap = 10;
        let mut x = playlist[2] + gap;
        let mut y = playlist[1];
        // Прижимаем окно к рабочей области, а не к габаритам монитора: иначе
        // нижний блок кнопок уезжает под панель задач и «ADD SELECTED»
        // становится недоступной.
        let monitor = self.states[index]
            .window
            .current_monitor()
            .or_else(|| event_loop.primary_monitor());
        if let Some(area) = monitor_work_area(&self.states[index].window).or_else(|| {
            monitor.map(|monitor| {
                let position = monitor.position();
                let size = monitor.size();
                [
                    position.x,
                    position.y,
                    position.x + size.width as i32,
                    position.y + size.height as i32,
                ]
            })
        }) {
            let [left, top, right, bottom] = area;
            if x + width > right {
                x = (right - width).max(left);
            }
            if y + height > bottom {
                y = (bottom - height).max(top);
            }
        }
        let state = &self.states[index];
        let current = state.window.outer_position().ok().map(|p| (p.x, p.y));
        if current != Some((x, y)) {
            move_window(&state.window, x, y);
        }
    }

    /// Запускает фоновый поиск папок с музыкой.
    ///
    /// `force` игнорирует уже загруженный кеш; без него повторный обход при
    /// непустом кеше не запускается.
    fn start_library_scan(&mut self, force: bool) {
        if self.library_scanning {
            log::info!("Library scan is already running");
            return;
        }
        if !force && !self.library.is_empty() {
            self.sync_library_ui();
            return;
        }
        self.library_scanning = true;
        self.library_found = 0;
        self.library_scanned = 0;
        self.update_library_status();
        let proxy = self.proxy.clone();
        std::thread::spawn(move || scan_library(proxy));
        log::info!("Library scan started");
    }

    /// Строка статуса в нижней панели библиотеки.
    fn library_status_text(&self) -> String {
        if self.library_scanning {
            if self.library_found > 0 {
                return format!(
                    "SCANNING… {} FOLDERS FOUND ({} DIRS)",
                    self.library_found, self.library_scanned
                );
            }
            return "SCANNING DISKS…".to_owned();
        }
        if self.library.is_empty() {
            return "NO MUSIC FOLDERS — PRESS RESCAN".to_owned();
        }
        format!("{} FOLDERS — SELECT AND PRESS ADD", self.library.len())
    }

    /// Обновляет статусную строку в окне библиотеки (если оно открыто).
    fn update_library_status(&mut self) {
        let status = self.library_status_text();
        if let Some(state) = self
            .states
            .iter_mut()
            .find(|state| state.kind == WindowKind::Library)
        {
            state
                .renderer
                .set_library_status(&status, self.library_scanning);
            state.window.request_redraw();
        }
    }

    /// Передаёт найденные папки в окно библиотеки.
    fn sync_library_ui(&mut self) {
        let rows: Vec<PlaylistRow> = self
            .library
            .iter()
            .map(|folder| PlaylistRow {
                title: folder.path.display().to_string(),
                duration_secs: 0.0,
                detail: Some(format!("{} TRACKS", folder.tracks)),
            })
            .collect();
        let status = self.library_status_text();
        if let Some(state) = self
            .states
            .iter_mut()
            .find(|state| state.kind == WindowKind::Library)
        {
            state.renderer.set_playlist(rows, None, 0.0);
            state
                .renderer
                .set_library_status(&status, self.library_scanning);
            state.window.request_redraw();
        }
    }

    /// Добавляет в плейлист папки, отмеченные в библиотеке.
    fn add_library_selection(&mut self) {
        let indices = self
            .states
            .iter()
            .find(|state| state.kind == WindowKind::Library)
            .map(|state| state.renderer.playlist_selection().to_vec())
            .unwrap_or_default();
        if indices.is_empty() {
            log::info!("Library: no folders selected");
            return;
        }
        let mut paths = Vec::with_capacity(indices.len());
        for index in indices {
            if let Some(folder) = self.library.get(index) {
                paths.push(folder.path.clone());
            }
        }
        if paths.is_empty() {
            return;
        }
        log::info!("Library: adding {} folder(s)", paths.len());
        // Из библиотеки папки только добавляются: «дека» не трогается.
        self.add_paths(&paths, FileIntent::AddOnly);
        if let Some(state) = self
            .states
            .iter_mut()
            .find(|state| state.kind == WindowKind::Library)
        {
            state.renderer.set_playlist_selection(Vec::new());
            state.window.request_redraw();
        }
    }

    fn toggle_double_size(&mut self) {
        let kinds: Vec<_> = self.states.iter().map(|state| state.kind).collect();
        for kind in kinds {
            let Some(scale) = self
                .states
                .iter()
                .find(|state| state.kind == kind)
                .map(|state| state.scale)
            else {
                continue;
            };
            let next = if scale < 1.5 {
                scale * 2.0
            } else {
                scale * 0.5
            };
            self.set_window_scale(kind, next);
        }
    }

    fn set_window_scale(&mut self, kind: WindowKind, scale: f64) {
        let Some(state) = self.states.iter_mut().find(|state| state.kind == kind) else {
            return;
        };
        let scale = scale.clamp(SCALE_MIN, SCALE_MAX);
        let dpi = state.window.scale_factor();
        let [base_width, base_height] = state.base_size;
        let width = (base_width as f64 * dpi * scale).round().max(1.0) as u32;
        let height = (base_height as f64 * dpi * scale).round().max(1.0) as u32;
        let target = PhysicalSize::new(width, height);
        state.scale = scale;
        state.renderer.set_scale(scale);
        let _ = state.window.request_inner_size(target);
        state.window.request_redraw();
    }

    fn begin_window_drag(&mut self, window_id: WindowId) {
        let Some(index) = self.state_index(window_id) else {
            return;
        };
        let kind = self.states[index].kind;
        let cursor = self.states[index].cursor;
        let outer = self.states[index]
            .window
            .outer_position()
            .unwrap_or(PhysicalPosition::new(0, 0));
        let attached = if kind == WindowKind::Main {
            self.attached_group(kind)
        } else {
            vec![kind]
        };
        let last_cursor = global_cursor_position().unwrap_or_else(|| {
            PhysicalPosition::new(
                (outer.x as f64 + cursor.x).round() as i32,
                (outer.y as f64 + cursor.y).round() as i32,
            )
        });
        self.states[index].drag = Some(WindowDrag {
            last_cursor,
            attached,
            moved: false,
        });
        self.states[index].window.focus_window();
        // Захват мыши: окно тянется за курсором, но при быстром движении
        // курсор успевает выйти за границу — без захвата CursorMoved
        // прекратился бы и окно «залипло» на полпути.
        capture_cursor(&self.states[index].window, true);
    }

    fn drag_window_move(&mut self, window_id: WindowId) {
        let Some(index) = self.state_index(window_id) else {
            return;
        };
        let Some(cursor) = global_cursor_position() else {
            return;
        };
        let Some(drag) = self.states[index].drag.as_ref() else {
            return;
        };
        let dx = cursor.x - drag.last_cursor.x;
        let dy = cursor.y - drag.last_cursor.y;
        if dx == 0 && dy == 0 {
            return;
        }
        let attached = drag.attached.clone();
        self.move_group(&attached, dx, dy);
        if let Some(drag) = self.states[index].drag.as_mut() {
            drag.last_cursor = cursor;
            drag.moved = true;
        }
    }

    fn end_window_drag(&mut self, window_id: WindowId) {
        let Some(index) = self.state_index(window_id) else {
            return;
        };
        capture_cursor(&self.states[index].window, false);
        let Some(drag) = self.states[index].drag.take() else {
            return;
        };
        if !drag.moved {
            return;
        }
        let kind = self.states[index].kind;
        let (sx, sy) = self.snap_group(kind, &drag.attached);
        if sx != 0 || sy != 0 {
            self.move_group(&drag.attached, sx, sy);
        }
    }

    fn begin_window_resize(&mut self, window_id: WindowId, edge: ResizeEdge) {
        let Some(index) = self.state_index(window_id) else {
            return;
        };
        let cursor = self.states[index].cursor;
        let kind = self.states[index].kind;
        let outer = self.states[index]
            .window
            .outer_position()
            .unwrap_or(PhysicalPosition::new(0, 0));
        let start_cursor = global_cursor_position().unwrap_or_else(|| {
            PhysicalPosition::new(
                (outer.x as f64 + cursor.x).round() as i32,
                (outer.y as f64 + cursor.y).round() as i32,
            )
        });
        let start_size = self.states[index].window.inner_size();
        let group = self.attached_group(kind);
        let mut attached = Vec::new();
        for member in group {
            if member == kind {
                continue;
            }
            if let Some(state) = self.states.iter().find(|state| state.kind == member)
                && let Ok(position) = state.window.outer_position()
            {
                attached.push((member, position));
            }
        }
        self.states[index].resize = Some(WindowResize {
            edge,
            start_cursor,
            start_outer: outer,
            start_size,
            attached,
            last_apply: Instant::now(),
        });
        // Первый кадр после нажатия нужен сразу, без ожидания шага
        // [`RESIZE_FRAME`].
        self.states[index].last_frame = Instant::now()
            .checked_sub(RESIZE_FRAME)
            .unwrap_or_else(Instant::now);
        self.states[index].window.focus_window();
        self.states[index].window.set_cursor(match edge {
            ResizeEdge::Corner => CursorIcon::NwseResize,
            ResizeEdge::Bottom => CursorIcon::NsResize,
        });
        // Без захвата мыши ресайз обрывается, как только курсор выходит за
        // границу окна (угол с фиксированными пропорциями не может успевать
        // за мышью на обеих осях сразу).
        capture_cursor(&self.states[index].window, true);
    }

    /// Изменение размера по движению мыши (с троттлингом).
    ///
    /// События `CursorMoved` приходят сотни раз в секунду; применять размер на
    /// каждое из них бессмысленно — очередь событий забивается, и окно начинает
    /// отставать от курсора. Поэтому размер применяется не чаще, чем раз в
    /// [`RESIZE_STEP`], а отложенное положение доводится в `about_to_wait`.
    fn resize_window_move(&mut self, window_id: WindowId) {
        self.apply_window_resize(window_id, false);
    }

    /// Применяет размер по текущему положению курсора.
    /// `force` — применить немедленно, не глядя на троттлинг (отпускание мыши).
    fn apply_window_resize(&mut self, window_id: WindowId, force: bool) {
        let Some(index) = self.state_index(window_id) else {
            return;
        };
        let Some(resize) = self.states[index].resize.clone() else {
            return;
        };
        if !force && resize.last_apply.elapsed() < RESIZE_STEP {
            return;
        }
        let Some(cursor) = global_cursor_position() else {
            log::debug!("resize: global cursor position unavailable, keeping current size");
            return;
        };
        let dx = cursor.x - resize.start_cursor.x;
        let dy = cursor.y - resize.start_cursor.y;
        if dx == 0 && dy == 0 {
            return;
        }
        let dpi = self.states[index].window.scale_factor();
        let [base_width, base_height] = self.states[index].base_size;

        if resize.edge == ResizeEdge::Bottom {
            // Нижняя грань: меняется только высота. Ширина и левый верхний
            // угол окна остаются прежними, поэтому окно можно и сжимать,
            // и растягивать по вертикали.
            let min_height = (base_height as f64 * dpi * SCALE_MIN).round().max(1.0) as i64;
            let max_height = (base_height as f64 * dpi * SCALE_MAX).round().max(1.0) as i64;
            let height =
                (resize.start_size.height as i64 + dy as i64).clamp(min_height, max_height) as u32;
            let target = PhysicalSize::new(resize.start_size.width, height);
            if self.states[index].window.inner_size() == target {
                return;
            }
            let _ = self.states[index].window.request_inner_size(target);
            pin_window_origin(&self.states[index], resize.start_outer);
            if let Some(active) = self.states[index].resize.as_mut() {
                active.last_apply = Instant::now();
            }
            self.request_resize_frame(index);

            let delta_height = height as i32 - resize.start_size.height as i32;
            let bottom = resize.start_outer.y + resize.start_size.height as i32;
            for (member, start_position) in &resize.attached {
                // Сдвигаем только соседей, приклеенных снизу.
                if start_position.y < bottom - 2 {
                    continue;
                }
                if let Some(state) = self.states.iter().find(|state| state.kind == *member) {
                    state.window.set_outer_position(PhysicalPosition::new(
                        start_position.x,
                        start_position.y + delta_height,
                    ));
                }
            }
            return;
        }

        // Правый нижний угол: пропорционально масштабируем текущий размер
        // окна. Если высота до этого менялась нижней гранью, пропорции
        // сохраняются (без скачка к исходному соотношению сторон).
        let start_width = resize.start_size.width.max(1) as f64;
        let start_height = resize.start_size.height.max(1) as f64;
        let min_width = base_width as f64 * dpi * SCALE_MIN;
        let min_height = base_height as f64 * dpi * SCALE_MIN;
        let max_width = base_width as f64 * dpi * SCALE_MAX;
        let max_height = base_height as f64 * dpi * SCALE_MAX;
        let factor_min = (min_width / start_width).max(min_height / start_height);
        let factor_max = (max_width / start_width).min(max_height / start_height);
        // Пропорции жёстко зафиксированы, поэтому удержать угол ровно под
        // курсором на обеих осях нельзя. Берём ось, которую тянут сильнее:
        // по ней угол идёт точно за мышью, а вторая ось уходит внутрь окна
        // (курсор остаётся над окном). Среднее по осям давало половинный ход
        // и угол «убегал» от курсора даже при обычном перетаскивании.
        let rel_x = dx as f64 / start_width;
        let rel_y = dy as f64 / start_height;
        let rel = if rel_x.abs() >= rel_y.abs() {
            rel_x
        } else {
            rel_y
        };
        let factor = (1.0 + rel).max(factor_min).min(factor_max);
        let width = (start_width * factor).round().max(1.0) as u32;
        let height = (start_height * factor).round().max(1.0) as u32;
        let scale = (width as f64 / (base_width as f64 * dpi)).clamp(SCALE_MIN, SCALE_MAX);
        let target = PhysicalSize::new(width, height);
        if self.states[index].scale == scale && self.states[index].window.inner_size() == target {
            return;
        }
        self.states[index].scale = scale;
        let _ = self.states[index].window.request_inner_size(target);
        pin_window_origin(&self.states[index], resize.start_outer);
        if let Some(active) = self.states[index].resize.as_mut() {
            active.last_apply = Instant::now();
        }
        self.request_resize_frame(index);

        let delta_width = width as i32 - resize.start_size.width as i32;
        let delta_height = height as i32 - resize.start_size.height as i32;
        let split_x = resize.start_outer.x + resize.start_size.width as i32 / 2;
        let split_y = resize.start_outer.y + resize.start_size.height as i32 / 2;
        for (member, start_position) in &resize.attached {
            let shift_x = if start_position.x >= split_x {
                delta_width
            } else {
                0
            };
            let shift_y = if start_position.y >= split_y {
                delta_height
            } else {
                0
            };
            if shift_x == 0 && shift_y == 0 {
                continue;
            }
            if let Some(state) = self.states.iter().find(|state| state.kind == *member) {
                state.window.set_outer_position(PhysicalPosition::new(
                    start_position.x + shift_x,
                    start_position.y + shift_y,
                ));
            }
        }
    }

    /// Просит кадр после изменения размера окна.
    ///
    /// Пока окно тянут за угол, кадр запрашивается не чаще, чем раз в
    /// [`RESIZE_FRAME`]: контур окна и так едет за курсором, а полный кадр
    /// (`surface` + отрисовка + `present`) занимает целый интервал вертикальной
    /// синхронизации и задерживает очередь событий мыши. Решение о том, рисовать
    /// ли кадр, принимает обработчик `RedrawRequested` (см. `frame_due`):
    /// `WM_PAINT` приходит и сам, на каждое изменение размера окна.
    ///
    /// Вне перетаскивания кадр запрашивается сразу: обычный `Resized` (смена
    /// скина, стартовый размер, разворот окна) должен быть виден без задержки.
    fn request_resize_frame(&mut self, index: usize) {
        let live = self.live_resize();
        let due = !live || self.states[index].last_frame.elapsed() >= RESIZE_FRAME;
        if due {
            self.states[index].window.request_redraw();
        }
    }

    /// Идёт ли живое изменение размера хотя бы одного окна.
    fn live_resize(&self) -> bool {
        self.states.iter().any(|state| state.resize.is_some())
    }

    /// Пора ли рисовать кадр.
    ///
    /// Пока хоть одно окно тянут за угол, кадры ограничиваются интервалом
    /// [`RESIZE_FRAME`] у **всех** окон: соседние окна в это время только
    /// переезжают (их содержимое не меняется), а полная перерисовка каждого из
    /// них занимает очередь событий и мешает применять новый размер.
    ///
    /// `true` — рисовать (и запомнить момент кадра), `false` — пропустить.
    fn frame_due(&mut self, index: usize) -> bool {
        if !self.live_resize() {
            return true;
        }
        if self.states[index].last_frame.elapsed() < RESIZE_FRAME {
            return false;
        }
        self.states[index].last_frame = Instant::now();
        true
    }

    /// Доводит размер окна до последнего положения курсора, если шаг
    /// троттлинга уже истёк: события мыши приходят чаще, чем раз в
    /// [`RESIZE_STEP`], и часть из них не применяется сразу.
    ///
    /// Возвращает `true`, пока хотя бы одно окно ещё тянется за угол.
    fn flush_window_resize(&mut self) -> bool {
        let now = Instant::now();
        let pending: Vec<WindowId> = self
            .states
            .iter()
            .filter(|state| {
                state.resize.as_ref().is_some_and(|resize| {
                    now.saturating_duration_since(resize.last_apply) >= RESIZE_STEP
                })
            })
            .map(|state| state.window.id())
            .collect();
        for window_id in pending {
            self.apply_window_resize(window_id, false);
        }
        self.states.iter().any(|state| state.resize.is_some())
    }

    fn end_window_resize(&mut self, window_id: WindowId) {
        let Some(index) = self.state_index(window_id) else {
            return;
        };
        if self.states[index].resize.is_none() {
            return;
        }
        // Последнее положение курсора могло не примениться из-за троттлинга —
        // доводим размер до него и отпускаем захват мыши.
        self.apply_window_resize(window_id, true);
        capture_cursor(&self.states[index].window, false);
        self.states[index].resize = None;
        // Во время перетаскивания надписи растягивались сэмплером: собираем
        // текстовую текстуру заново под итоговый размер окна.
        self.states[index].renderer.finalize_resize();
        // После отпускания мышь обычно остаётся на той же грани — сразу
        // выставляем правильный курсор, не дожидаясь следующего CursorMoved.
        let state = &mut self.states[index];
        let zone = resize_zone(
            state.kind,
            state.window.inner_size(),
            state.scale,
            state.window.scale_factor(),
            state.cursor,
        );
        state.resize_hover = zone;
        state.window.set_cursor(match zone {
            Some(ResizeEdge::Corner) => CursorIcon::NwseResize,
            Some(ResizeEdge::Bottom) => CursorIcon::NsResize,
            None => CursorIcon::Default,
        });
        state.window.request_redraw();
    }

    fn move_group(&mut self, group: &[WindowKind], dx: i32, dy: i32) {
        for kind in group {
            if let Some(state) = self.states.iter().find(|state| state.kind == *kind)
                && let Ok(position) = state.window.outer_position()
            {
                state
                    .window
                    .set_outer_position(PhysicalPosition::new(position.x + dx, position.y + dy));
            }
        }
    }

    fn rect_of(&self, kind: WindowKind) -> Option<[i32; 4]> {
        let state = self.states.iter().find(|state| state.kind == kind)?;
        if state.window.is_visible() != Some(true) {
            return None;
        }
        // Реальные габариты окна: `winit::outer_position` — кеш, который
        // обновляется по `WM_WINDOWPOSCHANGED`, и после асинхронного
        // `set_outer_position` отдаёт старое место (окно «переезжает» позже).
        if let Some(rect) = window_rect(&state.window) {
            return Some(rect);
        }
        let position = state.window.outer_position().ok()?;
        let size = state.window.inner_size();
        Some([
            position.x,
            position.y,
            position.x + size.width as i32,
            position.y + size.height as i32,
        ])
    }

    /// Попадание курсора в зону болтика (нижний правый угол).
    /// Размер зоны по §5.1: max(16 * s * dpi_scale, 14) physical px.
    fn attached_group(&self, kind: WindowKind) -> Vec<WindowKind> {
        let mut group = vec![kind];
        let mut changed = true;
        while changed {
            changed = false;
            for state in &self.states {
                if group.contains(&state.kind) || state.window.is_visible() != Some(true) {
                    continue;
                }
                if group
                    .iter()
                    .any(|member| self.touching(*member, state.kind))
                {
                    group.push(state.kind);
                    changed = true;
                }
            }
        }
        group
    }

    fn touching(&self, left: WindowKind, right: WindowKind) -> bool {
        let (Some(a), Some(b)) = (self.rect_of(left), self.rect_of(right)) else {
            return false;
        };
        let vertical = (a[2] - b[0]).abs() <= 2 || (b[2] - a[0]).abs() <= 2;
        let horizontal = (a[3] - b[1]).abs() <= 2 || (b[3] - a[1]).abs() <= 2;
        let overlap_y = a[1] <= b[3] && b[1] <= a[3];
        let overlap_x = a[0] <= b[2] && b[0] <= a[2];
        (vertical && overlap_y) || (horizontal && overlap_x)
    }

    fn snap_group(&self, dragged: WindowKind, group: &[WindowKind]) -> (i32, i32) {
        let Some(rect) = self.rect_of(dragged) else {
            return (0, 0);
        };
        let mut best_x = 0;
        let mut best_y = 0;
        let mut distance_x = SNAP_DISTANCE + 1;
        let mut distance_y = SNAP_DISTANCE + 1;
        for state in &self.states {
            if group.contains(&state.kind) {
                continue;
            }
            let Some(other) = self.rect_of(state.kind) else {
                continue;
            };
            snap_candidates(
                rect,
                other,
                &mut best_x,
                &mut best_y,
                &mut distance_x,
                &mut distance_y,
            );
        }
        if let Some(monitor) = self
            .states
            .iter()
            .find(|state| state.kind == dragged)
            .and_then(|state| state.window.current_monitor())
        {
            let position = monitor.position();
            let size = monitor.size();
            let screen = [
                position.x,
                position.y,
                position.x + size.width as i32,
                position.y + size.height as i32,
            ];
            snap_candidates(
                rect,
                screen,
                &mut best_x,
                &mut best_y,
                &mut distance_x,
                &mut distance_y,
            );
        }
        (best_x, best_y)
    }
}

impl ApplicationHandler<AppEvent> for App {
    /// Результат диалога выбора файлов, пришедший из фонового потока.
    fn user_event(&mut self, _event_loop: &ActiveEventLoop, event: AppEvent) {
        match event {
            AppEvent::FilesChosen { paths, intent } => {
                self.dialog_open = false;
                log::info!("File dialog: {} path(s) chosen", paths.len());
                if let Some(first) = paths.first() {
                    self.remember_dialog_dir(first);
                }
                self.add_paths(&paths, intent);
                for state in &self.states {
                    state.window.request_redraw();
                }
            }
            AppEvent::PlaylistChosen(path) => {
                self.dialog_open = false;
                log::info!("Playlist dialog: {} chosen", path.display());
                self.remember_dialog_dir(&path);
                self.load_playlist_file(&path);
                for state in &self.states {
                    state.window.request_redraw();
                }
            }
            AppEvent::PlaylistSavePath(path) => {
                self.dialog_open = false;
                log::info!("Save dialog: {} chosen", path.display());
                self.remember_dialog_dir(&path);
                self.save_playlist_file(&path);
            }
            AppEvent::LibraryScanProgress { found, scanned } => {
                self.library_found = found;
                self.library_scanned = scanned;
                self.update_library_status();
            }
            AppEvent::LibraryScanDone { folders } => {
                self.library_scanning = false;
                self.library_found = folders.len();
                log::info!("Library scan done: {} folder(s)", folders.len());
                self.library = folders;
                save_library_cache(&self.library);
                self.sync_library_ui();
            }
            AppEvent::DialogClosed => {
                self.dialog_open = false;
                log::info!("File dialog closed without selection");
            }
        }
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if !self.states.is_empty() {
            return;
        }
        // При старте создаём главное окно, а сразу после него открываем
        // плейлист — плеер должен запускаться уже сложенным «стопкой».
        // Кассета по-прежнему инициализируется лениво.
        match create_state(event_loop, &self.gpu, WindowKind::Main) {
            Ok(mut state) => {
                if let Err(error) = state.render_frame() {
                    log::warn!(
                        "first render for {} failed: {error:?}",
                        WindowKind::Main.title()
                    );
                }
                state.window.set_visible(true);
                state.window.request_redraw();
                self.states.push(state);
            }
            Err(error) => log::error!("failed to create {}: {error:#}", WindowKind::Main.title()),
        }
        if self.states.is_empty() {
            event_loop.exit();
            return;
        }
        let now = Instant::now();
        self.next_ticker = now + TICKER_INTERVAL;
        self.next_spectrum = now + SPECTRUM_INTERVAL;
        self.last_spectrum_tick = now;
        self.next_clock = now + CLOCK_INTERVAL;
        self.sync_playlist_ui();
        self.sync_track_ui();
        self.set_playback_ui();
        let startup_paths = std::mem::take(&mut self.startup_paths);
        if !startup_paths.is_empty() {
            // Файлы из командной строки: плейлист пуст, поэтому первый трек
            // загрузится в «деку» по правилу `was_empty` в `add_audio_files`.
            self.add_paths(&startup_paths, FileIntent::AddOnly);
        }
        // Открываем плейлист под главным окном и центрируем всю группу.
        self.toggle_window(event_loop, WindowKind::Playlist);
        self.arrange_startup_windows(event_loop);
        event_loop.set_control_flow(ControlFlow::WaitUntil(self.next_spectrum));
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let now = Instant::now();
        let mut redraw = false;

        self.process_dropped_files(now);
        // Катушки «Ноты» рисуются только при непустом плейлисте: состояние
        // сверяется здесь, чтобы не расходиться с любым способом его правки.
        self.sync_nota_tracks();
        self.handle_track_end();
        // Изменение размера применяется с троттлингом: доводим его до
        // последнего положения курсора, пока мышь ещё удерживается.
        let resizing = self.flush_window_resize();
        if resizing {
            // Мышь могла замереть на месте: `WM_PAINT` приходит только при
            // изменении размера окна, поэтому досылаем запрос кадра, когда
            // интервал [`RESIZE_FRAME`] истёк.
            for index in 0..self.states.len() {
                if self.states[index].resize.is_some() {
                    self.request_resize_frame(index);
                }
            }
        }
        // Отпускание мыши могло не дойти до окна (потеря фокуса посреди
        // ресайза): доделываем пересборку надписей, как только перетаскивание
        // перестало быть активным.
        for state in &mut self.states {
            if state.resize.is_none() && state.renderer.needs_text_rebake() {
                state.renderer.finalize_resize();
                state.window.request_redraw();
            }
        }

        // Анимация питания: пока прибор разгорается или гаснет, продвигаем
        // переход и просим следующий кадр, пока он не завершится.
        let power_dt = now
            .saturating_duration_since(self.last_power_tick)
            .as_secs_f32();
        self.last_power_tick = now;
        let mut power_busy = false;
        let mut power_settled = None;
        for state in &mut self.states {
            if state.kind == WindowKind::Main && state.renderer.power_animating() {
                state.renderer.advance_power(power_dt);
                power_busy = true;
                if !state.renderer.power_animating() {
                    power_settled = Some(state.renderer.power_state());
                }
            }
        }
        if power_busy {
            redraw = true;
        }
        if let Some(power) = power_settled {
            // Анимация питания закончилась: магнитофон узнаёт об этом первым,
            // чтобы подхватить ленту ровно в момент, когда прибор включился.
            self.sync_nota_power(power == PowerState::On);
            if power == PowerState::On {
                self.nota_on_power_up();
            }
        }

        // Автоповтор удержания кнопки: ступенчатые регуляторы продолжают
        // шагать (VOL/BALANCE/BASS/TREBLE), а NEXT/PREV перематывают трек.
        let mut repeat = None;
        if let Some(hold) = self.hold.as_mut()
            && now >= hold.next
        {
            let interval = if HoldRepeat::is_seek(hold.action) {
                SEEK_HOLD_REPEAT
            } else {
                HOLD_REPEAT
            };
            hold.next = now + interval;
            hold.repeated = true;
            repeat = Some((hold.window, hold.action));
        }
        if let Some((window, action)) = repeat {
            if HoldRepeat::is_seek(action) {
                self.seek_hold(window, action);
            } else {
                self.step_control(window, action);
            }
            redraw = true;
        }

        if now >= self.next_ticker {
            // Строку прокручивает только главное окно; короткий заголовок
            // помещается в поле целиком, и тогда перерисовки не нужны.
            let mut scrolled = false;
            for state in &mut self.states {
                if state.renderer.advance_ticker() {
                    scrolled = true;
                }
            }
            if scrolled {
                redraw = true;
            }
            self.next_ticker = now + TICKER_INTERVAL;
        }
        if now >= self.next_spectrum {
            let samples = self.audio.spectrum_samples(2048);
            let (vu_left, vu_right) = self.audio.vu_channels();
            if let Some(main) = self.main_mut()
                && main
                    .renderer
                    .update_audio_spectrum(&samples, vu_left, vu_right)
            {
                redraw = true;
            }
            // Катушки кассеты и «Ноты» крутятся только во время
            // воспроизведения; стрелки VU «Ноты» следуют за сигналом.
            let playing = self.audio.state() == AudioPlaybackState::Playing;
            // `dt` берём по фактическому времени, а не по номинальному
            // интервалу: если цикл проснулся позже срока (перетаскивание,
            // тяжёлый кадр), анимация не замедлится. Верхняя граница не даёт
            // катушкам прыгнуть после долгой спячки.
            let dt = now
                .saturating_duration_since(self.last_spectrum_tick)
                .as_secs_f32()
                .min(SPECTRUM_INTERVAL.as_secs_f32() * 2.0);
            self.last_spectrum_tick = now;
            if self.nota_rewind.is_some() && self.tick_nota_rewind(dt) {
                redraw = true;
            }
            for state in &mut self.states {
                if state.window.is_visible() != Some(true) {
                    continue;
                }
                let changed = match state.kind {
                    WindowKind::Kassette => state.renderer.advance_kassette(dt, playing),
                    WindowKind::Nota => state.renderer.tick_nota(dt, vu_left, vu_right),
                    _ => false,
                };
                if changed {
                    redraw = true;
                }
            }
            self.next_spectrum = now + SPECTRUM_INTERVAL;
        }
        if now >= self.next_clock {
            let position = self.audio.position_secs();
            let duration = self.audio.duration_secs();
            let volume = self.audio.volume();
            let balance = self.audio.balance();
            // Часы идут 4 раза в секунду: пока трек играет, обновляется
            // позиция и стрелка seek, а на паузе показания не меняются.
            // Кадр просим только при реальном изменении табло.
            let mut clock_changed = false;
            if let Some(main) = self.main_mut() {
                clock_changed |= main.renderer.set_seek_from_audio(position, duration);
                clock_changed |= main.renderer.set_mix_from_audio(volume, balance);
                // Двоеточия времени мигают по тем же часам: 250-мс тик даёт
                // ровную смену фазы раз в полсекунды без отдельного таймера.
                clock_changed |= main
                    .renderer
                    .advance_lcd_blink(CLOCK_INTERVAL.as_secs_f32());
            }
            // Часы на панели времени плейлиста идут синхронно с аудио.
            for state in &mut self.states {
                if state.kind == WindowKind::Playlist
                    && state.renderer.set_playlist_position(position)
                {
                    clock_changed = true;
                }
            }
            // Обратная синхронизация тембра: значения могут меняться из
            // аудиопотока/клавиатуры — UI должен видеть актуальные ручки.
            clock_changed |= self.sync_audio_to_ui();
            // Обновляем playback state (Playing/Paused/Stopped) — без этого
            // UI-индикаторы (Play/Pause, VU‑метр) не реагируют на асинхронные
            // смены состояния аудиопотока.
            clock_changed |= self.set_playback_ui();
            if clock_changed {
                redraw = true;
            }
            self.next_clock = now + CLOCK_INTERVAL;
        }
        if now >= self.next_video {
            if self.refresh_video() {
                redraw = true;
            }
            self.next_video = now + VIDEO_INTERVAL;
        }
        // Регулировка громкости/баланса прячет кадр на секунду: когда пауза
        // истекла, возвращаем последний кадр (текстура всё это время
        // обновлялась декодером).
        if let Some(until) = self.video_peek_until
            && now >= until
        {
            self.video_peek_until = None;
            if let Some(main) = self.main_mut() {
                main.renderer.set_video_suppressed(false);
                main.window.request_redraw();
            }
            redraw = true;
        }
        if redraw {
            for state in &self.states {
                state.window.request_redraw();
            }
        }
        let mut wake = self.next_ticker.min(self.next_clock);
        if self.spectrum_active() {
            // Спектр и стрелки двигаются только при воспроизведении и пока
            // затухают: в тишине тик 30 мс приложению не нужен.
            wake = wake.min(self.next_spectrum);
        }
        if let Some(deadline) = self.drop_deadline {
            wake = wake.min(deadline);
        }
        if let Some(hold) = self.hold.as_ref() {
            wake = wake.min(hold.next);
        }
        if power_busy {
            wake = wake.min(Instant::now() + POWER_FRAME);
        }
        if let Some(until) = self.video_peek_until {
            // Пока кадр скрыт, будим цикл ровно к моменту возврата.
            wake = wake.min(until);
        }
        if self.video_live() {
            // Пока открыт файл с видео, кадры забираются 60 раз в секунду:
            // без этого `WaitUntil` спал бы до ближайшего тика часов (250 мс).
            wake = wake.min(self.next_video);
        }
        if resizing {
            // Пока окно тянется за угол, просыпаемся на каждый шаг троттлинга:
            // последнее положение курсора должно примениться без задержки.
            wake = wake.min(Instant::now() + RESIZE_STEP);
        }
        event_loop.set_control_flow(ControlFlow::WaitUntil(wake));
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: WindowEvent,
    ) {
        // Полноэкранное видео — отдельное окно без WindowState: у него свои
        // события (Esc/правый клик закрывают, resize меняет конфиг поверхности).
        if self
            .video_fullscreen
            .as_ref()
            .is_some_and(|fullscreen| fullscreen.window.id() == window_id)
        {
            self.fullscreen_event(event_loop, event);
            return;
        }
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::KeyboardInput { event, .. } => {
                if event.state != ElementState::Pressed {
                    return;
                }
                let control = self.modifiers.control_key();
                let shift = self.modifiers.shift_key();

                // Escape больше не закрывает приложение: выход только по Close.
                if matches!(event.logical_key, Key::Named(NamedKey::Escape)) {
                    return;
                }
                if control
                    && matches!(&event.logical_key, Key::Character(character) if character.eq_ignore_ascii_case("d"))
                {
                    self.toggle_double_size();
                    return;
                }

                let kind = self
                    .states
                    .iter()
                    .find(|state| state.window.id() == window_id)
                    .map(|state| state.kind);

                // Глобальные горячие клавиши референсного плеера.
                if !control && let Key::Character(text) = &event.logical_key {
                    let key = text.to_lowercase();
                    let mut handled = true;
                    match key.as_str() {
                        "v" => {
                            self.play_current();
                        }
                        "c" => {
                            self.toggle_pause();
                        }
                        "x" => {
                            self.stop_playback();
                        }
                        "z" => {
                            self.previous_track();
                        }
                        "b" => {
                            self.next_track();
                        }
                        "l" => {
                            self.eject_file();
                        }
                        "s" => {
                            self.toggle_shuffle();
                        }
                        "r" => {
                            self.cycle_repeat();
                        }
                        _ => {
                            handled = false;
                        }
                    }
                    if handled {
                        return;
                    }
                }

                if matches!(event.logical_key, Key::Named(NamedKey::Space)) {
                    self.toggle_pause();
                    return;
                }

                // Действия списков, требующие &mut self.
                if kind == Some(WindowKind::Playlist) {
                    match event.logical_key {
                        Key::Named(NamedKey::Enter) => {
                            let selected = self
                                .states
                                .iter()
                                .find(|state| state.window.id() == window_id)
                                .and_then(|state| {
                                    state.renderer.playlist_selection().first().copied()
                                });
                            if let Some(index) = selected {
                                // Enter — то же, что клик по строке: если трек
                                // играл, выбранный сразу начинает играть.
                                let was_playing = self.audio.state() == AudioPlaybackState::Playing;
                                self.open_entry(index, was_playing);
                            }
                            return;
                        }
                        Key::Named(NamedKey::Delete) => {
                            self.remove_selected();
                            return;
                        }
                        _ => {}
                    }
                }
                // Enter в библиотеке добавляет отмеченные папки в плейлист.
                if kind == Some(WindowKind::Library)
                    && matches!(event.logical_key, Key::Named(NamedKey::Enter))
                {
                    self.add_library_selection();
                    return;
                }

                let step = 0.02f32;
                let key = event.logical_key.clone();
                let mut changed = false;
                let mut seek_changed = false;
                {
                    let Some(state) = self.state_mut(window_id) else {
                        return;
                    };
                    match state.kind {
                        WindowKind::Main => match key {
                            Key::Named(NamedKey::ArrowLeft) if shift => {
                                state.renderer.nudge_balance(-step);
                                changed = true;
                            }
                            Key::Named(NamedKey::ArrowRight) if shift => {
                                state.renderer.nudge_balance(step);
                                changed = true;
                            }
                            Key::Named(NamedKey::ArrowLeft) => {
                                state.renderer.nudge_seek(-step);
                                seek_changed = true;
                            }
                            Key::Named(NamedKey::ArrowRight) => {
                                state.renderer.nudge_seek(step);
                                seek_changed = true;
                            }
                            Key::Named(NamedKey::ArrowUp) => {
                                state.renderer.nudge_volume(step);
                                changed = true;
                            }
                            Key::Named(NamedKey::ArrowDown) => {
                                state.renderer.nudge_volume(-step);
                                changed = true;
                            }
                            Key::Named(NamedKey::PageUp) => {
                                state.renderer.nudge_seek(0.1);
                                seek_changed = true;
                            }
                            Key::Named(NamedKey::PageDown) => {
                                state.renderer.nudge_seek(-0.1);
                                seek_changed = true;
                            }
                            Key::Named(NamedKey::Home) => {
                                state.renderer.nudge_seek(-1.0);
                                seek_changed = true;
                            }
                            Key::Named(NamedKey::End) => {
                                state.renderer.nudge_seek(1.0);
                                seek_changed = true;
                            }
                            _ => {}
                        },
                        WindowKind::Playlist | WindowKind::Library => {
                            let rows = state.renderer.playlist_row_count();
                            // Шаг PageUp/PageDown — реально видимое число строк:
                            // у растянутого окна их больше, чем константа макета.
                            let page = state.renderer.page_rows().max(1) as i32;
                            let selected = state.renderer.playlist_selection().first().copied();
                            match key {
                                Key::Named(NamedKey::ArrowUp) => {
                                    let next =
                                        selected.map(|index| index.saturating_sub(1)).unwrap_or(0);
                                    state.renderer.select_row(next);
                                    changed = true;
                                }
                                Key::Named(NamedKey::ArrowDown) => {
                                    let next = selected
                                        .map(|index| (index + 1).min(rows.saturating_sub(1)))
                                        .unwrap_or(0);
                                    state.renderer.select_row(next);
                                    changed = true;
                                }
                                Key::Named(NamedKey::PageUp) => {
                                    state.renderer.scroll_rows(-page);
                                    changed = true;
                                }
                                Key::Named(NamedKey::PageDown) => {
                                    state.renderer.scroll_rows(page);
                                    changed = true;
                                }
                                Key::Named(NamedKey::Home) => {
                                    state.renderer.scroll_rows(-i32::MAX / 2);
                                    changed = true;
                                }
                                Key::Named(NamedKey::End) => {
                                    state.renderer.scroll_rows(i32::MAX / 2);
                                    changed = true;
                                }
                                _ => {}
                            }
                        }
                        // В мини-режиме нет ползунков: только перетаскивание
                        // окна и изменение размера правым нижним углом.
                        WindowKind::Kassette | WindowKind::Nota => {}
                    }
                    state.window.request_redraw();
                }
                if changed || seek_changed {
                    self.sync_ui_to_audio(window_id, seek_changed);
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                let (window_dragging, window_resizing) = self
                    .state_mut(window_id)
                    .map(|state| {
                        state.cursor = position;
                        (state.drag.is_some(), state.resize.is_some())
                    })
                    .unwrap_or((false, false));
                if window_dragging {
                    self.drag_window_move(window_id);
                } else if window_resizing {
                    self.resize_window_move(window_id);
                } else {
                    let mut redraw = false;
                    let mut knob_drag = false;
                    if let Some(state) = self.state_mut(window_id) {
                        let size = state.window.inner_size();
                        let dpi = state.window.scale_factor();
                        let in_zone = resize_zone(state.kind, size, state.scale, dpi, position);
                        if in_zone != state.resize_hover {
                            state.resize_hover = in_zone;
                            state.window.set_cursor(match in_zone {
                                Some(ResizeEdge::Corner) => CursorIcon::NwseResize,
                                Some(ResizeEdge::Bottom) => CursorIcon::NsResize,
                                None => CursorIcon::Default,
                            });
                        }
                        redraw = state.renderer.pointer_move(position);
                        knob_drag = state.renderer.nota_knob_dragging();
                    }
                    if redraw && let Some(state) = self.state_mut(window_id) {
                        state.window.request_redraw();
                    }
                    if knob_drag {
                        // Регулятор «Ноты» в руке: уровень уходит в звук на
                        // каждом движении мыши, иначе громкость канала менялась
                        // бы только после отпускания кнопки.
                        self.sync_ui_to_audio(window_id, false);
                    }
                }
            }
            WindowEvent::CursorLeft { .. } => {
                self.hold = None;
                if let Some(state) = self.state_mut(window_id)
                    && state.drag.is_none()
                    && state.resize.is_none()
                {
                    if state.resize_hover.is_some() {
                        state.resize_hover = None;
                        state.window.set_cursor(CursorIcon::Default);
                    }
                    state.renderer.pointer_cancel();
                    state.window.request_redraw();
                }
            }
            WindowEvent::MouseInput {
                state: button_state,
                button,
                ..
            } => {
                if button == MouseButton::Right {
                    if button_state == ElementState::Pressed {
                        let kind = self
                            .states
                            .iter()
                            .find(|state| state.window.id() == window_id)
                            .map(|state| state.kind);
                        match kind {
                            // Правый клик по кассете открывает катушечный
                            // магнитофон «Нота-202».
                            Some(WindowKind::Kassette) => {
                                self.open_nota_view(event_loop);
                                return;
                            }
                            // Возврат к основному интерфейсу — правый клик по
                            // табличке «НОТА» на корпусе магнитофона.
                            Some(WindowKind::Nota) => {
                                let on_logo = self
                                    .state_mut(window_id)
                                    .is_some_and(|state| state.renderer.nota_logo_at(state.cursor));
                                if on_logo {
                                    self.exit_kassette_mode();
                                }
                                return;
                            }
                            // Правый клик в любом месте главного окна открывает
                            // или скрывает плейлист.
                            Some(WindowKind::Main) => {
                                self.toggle_window(event_loop, WindowKind::Playlist);
                                return;
                            }
                            _ => {}
                        }
                        // Удаление правым кликом работает только в плейлисте:
                        // в библиотеке индексы строк — это папки, а не треки.
                        if kind != Some(WindowKind::Playlist) {
                            return;
                        }
                        // Правый клик по строке — удалить её (или всё выделение,
                        // если кликнули по одной из выделенных строк).
                        let Some(state) = self.state_mut(window_id) else {
                            return;
                        };
                        let cursor = state.cursor;
                        let Some(index) = state.renderer.row_at_position(cursor) else {
                            return;
                        };
                        let already_selected = state.renderer.playlist_selection().contains(&index);
                        if !already_selected {
                            state.renderer.set_playlist_selection(vec![index]);
                        }
                        self.remove_selected();
                        if let Some(state) = self.state_mut(window_id) {
                            state.window.request_redraw();
                        }
                    }
                    return;
                }
                if button != MouseButton::Left {
                    return;
                }
                if button_state == ElementState::Pressed {
                    // Двойной клик по видеополю разворачивает видео на весь
                    // экран (и не передаёт клик дальше как обычное нажатие).
                    if self.video_double_click(window_id) {
                        self.open_video_fullscreen(event_loop);
                        return;
                    }
                    // Нажатие на кнопку-регулятор включает автоповтор: значения
                    // продолжают шагать, пока кнопка удерживается.
                    let outcome = {
                        let Some(state) = self.state_mut(window_id) else {
                            return;
                        };
                        let cursor = state.cursor;
                        let size = state.window.inner_size();
                        let dpi = state.window.scale_factor();
                        let in_zone = resize_zone(state.kind, size, state.scale, dpi, cursor);
                        let is_down = state.renderer.pointer_down(cursor);
                        let titlebar =
                            !is_down && in_zone.is_none() && state.renderer.is_titlebar(cursor);
                        let hold_action = if is_down {
                            state.window.request_redraw();
                            state
                                .renderer
                                .pressed_action()
                                .filter(|action| HoldRepeat::is_holdable(*action))
                        } else {
                            None
                        };
                        (is_down, in_zone, titlebar, hold_action)
                    };
                    let (is_down, in_zone, titlebar, hold_action) = outcome;
                    self.hold = hold_action.map(|action| HoldRepeat {
                        action,
                        window: window_id,
                        next: Instant::now() + HOLD_DELAY,
                        repeated: false,
                    });
                    if is_down {
                        // Состояние нажатия уже отрисовано в pointer_down.
                    } else if let Some(edge) = in_zone {
                        self.begin_window_resize(window_id, edge);
                    } else if titlebar {
                        self.begin_window_drag(window_id);
                    }
                } else {
                    // Если автоповтор уже срабатывал, шаг от самого клика не
                    // нужен — иначе значение прыгало бы на лишнюю ступень.
                    let repeated = self.hold.take().is_some_and(|hold| hold.repeated);
                    let dragging = self
                        .state_mut(window_id)
                        .is_some_and(|state| state.drag.is_some());
                    let resizing = self
                        .state_mut(window_id)
                        .is_some_and(|state| state.resize.is_some());
                    if dragging {
                        // Для кассеты вся поверхность — titlebar, поэтому
                        // каждый клик начинает drag. Клик без перемещения
                        // мыши обрабатываем как переключение на следующий трек.
                        let is_kassette_click = self
                            .states
                            .iter()
                            .find(|state| state.window.id() == window_id)
                            .is_some_and(|state| {
                                state.kind == WindowKind::Kassette
                                    && state.drag.as_ref().is_some_and(|d| !d.moved)
                            });
                        self.end_window_drag(window_id);
                        if is_kassette_click {
                            self.next_track();
                        }
                        if let Some(state) = self.state_mut(window_id) {
                            state.window.request_redraw();
                        }
                    } else if resizing {
                        self.end_window_resize(window_id);
                        if let Some(state) = self.state_mut(window_id) {
                            state.window.request_redraw();
                        }
                    } else {
                        let action = self
                            .state_mut(window_id)
                            .and_then(|state| state.renderer.pointer_up());
                        if let Some(action) = action {
                            if repeated {
                                // Значение уже догнал автоповтор — только
                                // перерисовываем отпущенную кнопку.
                                if let Some(state) = self.state_mut(window_id) {
                                    state.window.request_redraw();
                                }
                            } else {
                                self.handle_button_action(event_loop, window_id, action);
                            }
                        }
                        // Фиксируем положение ползунков в аудиодвижке.
                        self.sync_ui_to_audio(window_id, true);

                        let (activation, row_move) = self
                            .state_mut(window_id)
                            .map(|state| {
                                (
                                    state.renderer.take_row_activation(),
                                    state.renderer.take_row_move(),
                                )
                            })
                            .unwrap_or((None, None));

                        if let Some((from, to)) = row_move {
                            // Перетаскивание строки: меняем порядок и сохраняем выделение.
                            if self.playlist.move_entry(from, to) {
                                self.sync_playlist_ui();
                                if let Some(state) = self.state_mut(window_id) {
                                    state.renderer.select_row(to);
                                    state.window.request_redraw();
                                }
                                log::info!("Playlist: moved track {from} -> {to}");
                            }
                        } else if let Some(index) = activation {
                            // Одиночный клик по строке выбирает и загружает трек.
                            // Если музыка уже играла, новый трек сразу продолжает
                            // играть; на паузе/остановке — только загружается.
                            let was_playing = self.audio.state() == AudioPlaybackState::Playing;
                            log::info!(
                                "Playlist: click on track index {index}, loading (autoplay: {was_playing})"
                            );
                            self.open_entry(index, was_playing);
                            if let Some(state) = self.state_mut(window_id) {
                                state.window.request_redraw();
                            }
                        }
                    }
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let amount = match delta {
                    MouseScrollDelta::LineDelta(_, vertical) => vertical,
                    MouseScrollDelta::PixelDelta(position) => (position.y / 40.0) as f32,
                };
                if amount.abs() < 0.01 {
                    return;
                }
                let kind = self
                    .states
                    .iter()
                    .find(|state| state.window.id() == window_id)
                    .map(|state| state.kind);
                if kind.is_some_and(|kind| kind.is_list())
                    && let Some(state) = self.state_mut(window_id)
                {
                    let rows = if amount > 0.0 { -1 } else { 1 };
                    state.renderer.scroll_rows(rows);
                    state.window.request_redraw();
                }
            }
            WindowEvent::DroppedFile(path) => {
                // Референсный плеер принимает файлы и папки; папки разворачиваются рекурсивно.
                if is_audio_path(&path) || path.is_dir() {
                    // Бросок только пополняет плейлист: текущий трек в «деке» не
                    // меняется, звук сам не включается — и на магнитофоне тоже
                    // (см. `process_dropped_files`).
                    self.pending_drops.push(path);
                    self.drop_deadline = Some(Instant::now() + DROP_DELAY);
                    if let Some(state) = self.state_mut(window_id) {
                        state.window.request_redraw();
                    }
                } else {
                    log::warn!("Ignoring dropped file: {}", path.display());
                }
            }
            WindowEvent::HoveredFileCancelled => {
                self.pending_drops.clear();
                self.drop_deadline = None;
            }
            WindowEvent::ModifiersChanged(modifiers) => {
                self.modifiers = modifiers.state();
            }
            WindowEvent::Resized(event_size) => {
                if let Some(state) = self.state_mut(window_id) {
                    // Размер берём у самого окна, а не из события: winit
                    // присылает `Resized` и для «стартового» размера окна по
                    // умолчанию (`CW_USEDEFAULT`, на 1920×1080 это 1440×759),
                    // к моменту обработки окно уже настоящего размера. По
                    // `event_size` поверхность и оконный регион настраивались
                    // бы под чужой размер, а регион больше окна — это
                    // вернувшиеся чёрные уголки.
                    let actual = state.window.inner_size();
                    let size = if actual.width == 0 || actual.height == 0 {
                        event_size
                    } else {
                        actual
                    };
                    let dpi = state.window.scale_factor();
                    let [base_width, _base_height] = state.base_size;
                    // Масштаб определяем по ширине: высоту плейлиста можно
                    // менять отдельно нижней гранью, не затрагивая ширину.
                    let scale_x = size.width as f64 / (base_width as f64 * dpi);
                    state.scale = scale_x.clamp(SCALE_MIN, SCALE_MAX);
                    let live = state.resize.is_some();
                    if live {
                        // Идёт перетаскивание: пересобираем только раскладку.
                        // Текстовая текстура пересоздаётся один раз в
                        // end_window_resize — иначе на каждый шаг мыши
                        // приходилась бы полная растеризация всех надписей.
                        state.renderer.resize_live(size);
                    } else {
                        state.renderer.resize(size);
                    }
                    // Контур окна пересчитывается вместе с размером: у
                    // плейлиста скошенные углы едут за нижней гранью. Пока
                    // окно тянут, регион задаётся без перерисовки: видимый
                    // результат всё равно даёт ближайший кадр, а
                    // инвалидация всего окна на каждый шаг мыши заставляла бы
                    // DWM перерисовывать его чаще, чем приложение успевает
                    // собрать кадр.
                    if let Some(spans) = state.renderer.window_shape() {
                        apply_window_shape(&state.window, &spans, !live);
                    }
                }
                if let Some(index) = self.state_index(window_id) {
                    self.request_resize_frame(index);
                }
            }
            WindowEvent::RedrawRequested => {
                let Some(index) = self.state_index(window_id) else {
                    return;
                };
                // Пока окно тянут за угол, `WM_PAINT` приходит на каждый
                // `SetWindowPos`, но рисовать полный кадр на каждый шаг нельзя:
                // пересоздание swapchain'а под новый размер, отрисовка и
                // `present` занимают очередь событий, и приложение перестаёт
                // успевать за курсором. Пропущенные кадры система показывает
                // растянутыми — контур окна при этом уже на месте.
                if !self.frame_due(index) {
                    return;
                }
                let state = &mut self.states[index];
                match state.render_frame() {
                    Ok(()) => {}
                    Err(RenderError::Lost | RenderError::Outdated) => {
                        state.renderer.resize(state.window.inner_size());
                        state.window.request_redraw();
                    }
                    Err(error) => log::warn!("render error: {error:?}"),
                }
            }
            _ => {}
        }
    }
}

const PLAYLIST_SCALE: f64 = 0.7635; // высота плейлиста подогнана под вертикальный дизайн

fn window_layout(kind: WindowKind) -> (LogicalPosition<f64>, LogicalSize<f64>) {
    let [width, height] = kind.base_size();
    match kind {
        WindowKind::Main => (
            LogicalPosition::new(10.0, 10.0),
            LogicalSize::new(width as f64, height as f64),
        ),
        // Плейлист плотно справа от главного окна (10 + 751.75 ≈ 762).
        WindowKind::Playlist => (
            LogicalPosition::new(762.0, 10.0),
            LogicalSize::new(
                width as f64 * PLAYLIST_SCALE,
                height as f64 * PLAYLIST_SCALE,
            ),
        ),
        // Библиотека встаёт справа от плейлиста (762 + 647.5*0.7635 ≈ 1256).
        WindowKind::Library => (
            LogicalPosition::new(1266.0, 10.0),
            LogicalSize::new(
                width as f64 * PLAYLIST_SCALE,
                height as f64 * PLAYLIST_SCALE,
            ),
        ),
        // Появляется поверх главного окна; точная позиция — в enter_kassette_mode.
        WindowKind::Kassette => (
            LogicalPosition::new(10.0, 10.0),
            LogicalSize::new(width as f64, height as f64),
        ),
        // «Нота-202» открывается из мини-режима; точную позицию ставит
        // open_nota_view.
        WindowKind::Nota => (
            LogicalPosition::new(10.0, 10.0),
            LogicalSize::new(width as f64, height as f64),
        ),
    }
}

fn sprite_dir(kind: WindowKind) -> &'static str {
    match kind {
        WindowKind::Main => "assets/sprites/main_window",
        // Библиотека использует кружки, полосу прокрутки и панель плейлиста;
        // свой у неё только фон.
        WindowKind::Playlist | WindowKind::Library => "assets/sprites/playlist",
        WindowKind::Kassette => "assets/sprites/kassettes",
        WindowKind::Nota => "assets/sprites/nota_202",
    }
}

const SNAP_DISTANCE: i32 = 12;

fn snap_candidates(
    rect: [i32; 4],
    target: [i32; 4],
    best_x: &mut i32,
    best_y: &mut i32,
    distance_x: &mut i32,
    distance_y: &mut i32,
) {
    let x_candidates = [
        target[0] - rect[0],
        target[2] - rect[2],
        target[0] - rect[2],
        target[2] - rect[0],
        (target[0] + target[2]) / 2 - (rect[0] + rect[2]) / 2,
    ];
    let y_candidates = [
        target[1] - rect[1],
        target[3] - rect[3],
        target[1] - rect[3],
        target[3] - rect[1],
        (target[1] + target[3]) / 2 - (rect[1] + rect[3]) / 2,
    ];
    for candidate in x_candidates {
        let distance = candidate.abs();
        if distance <= SNAP_DISTANCE && distance < *distance_x {
            *best_x = candidate;
            *distance_x = distance;
        }
    }
    for candidate in y_candidates {
        let distance = candidate.abs();
        if distance <= SNAP_DISTANCE && distance < *distance_y {
            *best_y = candidate;
            *distance_y = distance;
        }
    }
}

/// Возвращает левый верхний угол окна на исходное место.
///
/// При изменении размера растягивается только правый нижний угол: без этой
/// поправки Windows может сдвинуть окно (например, при смене размера на
/// мониторе с масштабированием), и угол «уезжает» из-под курсора.
fn pin_window_origin(state: &WindowState, origin: PhysicalPosition<i32>) {
    let current = state.window.outer_position();
    if current.map(|current| current != origin).unwrap_or(true) {
        state.window.set_outer_position(origin);
    }
}

/// Попадание курсора в зону изменения размера.
/// Угол: max(16 * s * dpi_scale, 14) physical px (§5.1).
/// Нижняя грань доступна обоим окнам со списком (плейлист и библиотека):
/// высота меняется без ширины.
fn resize_zone(
    kind: WindowKind,
    size: PhysicalSize<u32>,
    scale: f64,
    dpi: f64,
    position: PhysicalPosition<f64>,
) -> Option<ResizeEdge> {
    let zone = (16.0 * scale * dpi).max(14.0);
    // Угол считается по кромке корпуса, а не по полотну PNG: у «Ноты» справа
    // прозрачное поле, которое оконный регион вырезает вместе с зоной захвата.
    let design = kind.design_size();
    let corner = resize_corner(kind);
    let corner_x = size.width as f64 * (corner[0] / design[0]) as f64;
    let corner_y = size.height as f64 * (corner[1] / design[1]) as f64;
    let in_corner = position.x >= corner_x - zone && position.y >= corner_y - zone;
    if in_corner {
        return Some(ResizeEdge::Corner);
    }
    if kind.is_list() && position.y >= size.height as f64 - zone {
        return Some(ResizeEdge::Bottom);
    }
    None
}

/// Правый нижний угол «живой» области окна в design-единицах.
///
/// Полотно «Ноты» (2561×2705) шире корпуса: замер по альфа-каналу
/// `nota_background.png` даёт непрозрачную кромку до x ≈ 2445, дальше —
/// прозрачное поле. Регион окна (`SetWindowRgn` по силуэту фона) вырезает это
/// поле, поэтому угол, посчитанный по полотну PSD, оказывался за пределами
/// окна: курсор туда не попадал, и окно нельзя было растянуть.
fn resize_corner(kind: WindowKind) -> [f32; 2] {
    match kind {
        WindowKind::Nota => [2445.0, 2705.0],
        _ => kind.design_size(),
    }
}

/// Корень ресурсов — каталог, внутри которого лежит папка `assets`.
///
/// Путь вычисляется **при запуске**, а не при сборке: плеер должен работать
/// с флешки на чужом компьютере, где каталога с исходниками нет.
///
/// Порядок поиска:
/// 1. рядом с `winplayer.exe` — переносная раскладка (`winplayer.exe` + `assets`);
/// 2. двумя уровнями выше exe — раскладка `cargo build`
///    (`target\release\winplayer.exe` → корень проекта);
/// 3. корень исходников из `CARGO_MANIFEST_DIR` — запуск `cargo run` из
///    произвольного каталога;
/// 4. текущий рабочий каталог — запуск через ярлык из корня проекта.
///
/// Признак «здесь лежат ресурсы» — наличие фонового PNG главного окна: он
/// нужен всегда, и его отсутствие всё равно оборвало бы запуск.
fn asset_root() -> PathBuf {
    const PROBE: &str = "assets/sprites/main_window/main_background.png";
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(exe_dir) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
    {
        candidates.push(exe_dir.clone());
        if let Some(project) = exe_dir.parent().and_then(Path::parent) {
            candidates.push(project.to_path_buf());
        }
    }
    candidates.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."));
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd);
    }
    for candidate in &candidates {
        if candidate.join(PROBE).is_file() {
            log::info!("assets root: {}", candidate.display());
            return candidate.clone();
        }
    }
    log::error!(
        "assets not found (waited for {}), tried: {:?}",
        PROBE,
        candidates
            .iter()
            .map(|candidate| candidate.display().to_string())
            .collect::<Vec<_>>()
    );
    candidates
        .into_iter()
        .next()
        .unwrap_or_else(|| PathBuf::from("."))
}

fn create_state(
    event_loop: &ActiveEventLoop,
    gpu: &GpuContext,
    kind: WindowKind,
) -> Result<WindowState> {
    let (position, size) = window_layout(kind);
    let attributes = Window::default_attributes()
        .with_title(kind.title())
        .with_inner_size(size)
        .with_position(position)
        .with_resizable(false)
        .with_decorations(false)
        .with_transparent(true) // фон с альфа-каналом: уголки окон прозрачные
        // Без этого флага winit не регистрирует OLE-приёмник, и брошенные на
        // окно файлы молча игнорируются (даже `DroppedFile` не приходит).
        .with_drag_and_drop(true)
        .with_visible(false);
    let window = Arc::new(
        event_loop
            .create_window(attributes)
            .with_context(|| format!("create {} window", kind.title()))?,
    );
    // Отключаем DWM-скругление и рамку: форму окна задаёт альфа-канал
    // фонового спрайта, иначе DWM рисует серую кайму по периметру.
    disable_dwm_frame(&window);
    let assets = asset_root();
    let background = assets.join(kind.background_asset());
    let sprites = assets.join(sprite_dir(kind));
    let renderer = Renderer::new(
        gpu,
        window.clone(),
        kind,
        &background,
        &sprites,
        window.inner_size(),
    )?;
    log::info!("{} ready: {}", kind.title(), background.display());
    // Вычисляем масштаб на основе фактического inner_size
    let dpi = window.scale_factor();
    let mut base = kind.base_size();
    let mut actual_scale = window.inner_size().width as f64 / (base[0] as f64 * dpi);
    if kind == WindowKind::Kassette {
        // Размер кассеты зависит от случайно выбранного скина.
        if let Some(cassette_base) = renderer.kassette_base_size() {
            base = cassette_base;
            let size = PhysicalSize::new(
                (base[0] as f64 * dpi).round().max(1.0) as u32,
                (base[1] as f64 * dpi).round().max(1.0) as u32,
            );
            let _ = window.request_inner_size(size);
        }
        actual_scale = 1.0;
    }
    let mut state = WindowState {
        kind,
        window,
        renderer,
        cursor: PhysicalPosition::new(0.0, 0.0),
        scale: 1.0,
        base_size: base,
        drag: None,
        resize: None,
        resize_hover: None,
        layered: None,
        last_frame: Instant::now(),
    };
    state.scale = actual_scale;
    state.renderer.set_scale(actual_scale);
    // «Нота» на системах без premultiplied alpha выводится слоистым окном:
    // оконный регион тут не поможет — прозрачные окна катушек лежат внутри
    // силуэта. Окно помечается слоистым до первого кадра.
    if state.renderer.is_layered() {
        make_layered_window(&state.window);
    }
    // Форма окна: на системах без premultiplied alpha её нужно задать
    // регионом, иначе прозрачные уголки фона выводятся чёрными. У слоистого
    // окна силуэт задаёт альфа-канал кадра, регион ему не нужен.
    if let Some(spans) = state.renderer.window_shape() {
        apply_window_shape(&state.window, &spans, true);
    }
    Ok(state)
}

/// Точка входа: любая фатальная ошибка показывается окном сообщения.
///
/// Сборка идёт как GUI-приложение (`#![windows_subsystem = "windows"]`), консоли
/// нет: `Error: ...` из `main` уходил бы в никуда, и, например, запуск с флешки
/// без папки `assets` выглядел бы как «двойной клик — ничего не происходит».
fn main() {
    if let Err(error) = run() {
        report_fatal(&error);
    }
}

/// Показывает фатальную ошибку пользователю: лог, stderr и окно сообщения.
fn report_fatal(error: &anyhow::Error) {
    let chain = format!("{error:#}");
    log::error!("fatal: {chain}");
    eprintln!("WINPLAYER: {chain}");
    rfd::MessageDialog::new()
        .set_level(rfd::MessageLevel::Error)
        .set_title("WINPLAYER")
        .set_description(chain)
        .set_buttons(rfd::MessageButtons::Ok)
        .show();
}

fn run() -> Result<()> {
    // Логирование в файл winplayer.log и в консоль.
    use std::io::Write;
    // Пытаемся создать лог рядом с exe, иначе — в temp.
    let log_file = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("winplayer.log")))
        .unwrap_or_else(|| std::env::temp_dir().join("winplayer.log"));

    // Пробуем создать логгер, пишущий и в файл, и в stdout.
    let log_target = match std::fs::File::create(&log_file) {
        Ok(mut file) => {
            let _ = writeln!(file, "=== winplayer started ===");
            let _ = writeln!(file, "Log file: {}", log_file.display());
            env_logger::Target::Pipe(Box::new(file))
        }
        Err(e) => {
            eprintln!("Cannot create log file {log_file:?}: {e}, logging to stdout only");
            env_logger::Target::Stdout
        }
    };

    env_logger::Builder::from_env(
        // `winplayer` — имя бинаря (модуль `crates/wp-app/src/main.rs`):
        // без него сообщения самого приложения (корень ассетов, фатальные
        // ошибки) отсекались бы фильтром `wp*` и лог оставался пустым.
        env_logger::Env::default()
            .default_filter_or("wp=info,wp_ui=debug,wp_app=info,winplayer=info"),
    )
    .target(log_target)
    .init();

    log::info!("=== winplayer started ===");
    log::info!("Log file: {}", log_file.display());

    // Event loop с пользовательскими событиями: диалоги выбора файлов работают
    // в фоновом потоке и возвращают результат через AppEvent, не блокируя
    // отрисовку и закрытие окон.
    let event_loop = EventLoop::<AppEvent>::with_user_event()
        .build()
        .context("create event loop")?;
    event_loop.set_control_flow(ControlFlow::Wait);
    let proxy = event_loop.create_proxy();

    // Единый GPU-контекст для всех окон: Instance, Adapter, Device, Queue
    // создаются один раз, чтобы не дублировать дорогую инициализацию WGPU.
    let gpu = {
        // `WP_BACKEND=vulkan|dx12|gl` — отладочный выбор бэкенда: на разных
        // драйверах поверхность окна рекламирует разные режимы композитинга
        // (см. `Renderer::new`), и без принудительного выбора это не проверить.
        let mut instance_descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        if let Ok(value) = std::env::var("WP_BACKEND") {
            instance_descriptor.backends = match value.trim().to_ascii_lowercase().as_str() {
                "vulkan" | "vk" => wgpu::Backends::VULKAN,
                "dx12" | "d3d12" => wgpu::Backends::DX12,
                "gl" | "gles" | "opengl" => wgpu::Backends::GL,
                _ => wgpu::Backends::all(),
            };
            log::info!(
                "instance backends forced to {:?}",
                instance_descriptor.backends
            );
        }
        let instance = wgpu::Instance::new(instance_descriptor);
        // compatible_surface: None — адаптер общий для всех окон,
        // поверхность для каждого окна создаётся отдельно в Renderer::new.
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: None,
            force_fallback_adapter: false,
            apply_limit_buckets: false,
        }))
        .or_else(|error| {
            // На чужой машине аппаратного DX12/Vulkan может не оказаться
            // (старый ноутбук, отсутствующий драйвер). Тогда работаем на
            // программном адаптере WARP: плеер рисует всего три небольших окна,
            // и софтверный растеризатор вполне успевает.
            log::warn!("hardware adapter unavailable ({error}), trying software adapter");
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::LowPower,
                compatible_surface: None,
                force_fallback_adapter: true,
                apply_limit_buckets: false,
            }))
        })
        .context("request wgpu adapter")?;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("WINPLAYER device"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::default(),
            memory_hints: wgpu::MemoryHints::Performance,
            trace: wgpu::Trace::Off,
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
        }))
        .context("request wgpu device")?;
        let info = adapter.get_info();
        log::info!(
            "GPU context ready: adapter={:?} backend={:?} device_type={:?}",
            info.name,
            info.backend,
            info.device_type
        );
        GpuContext {
            instance,
            adapter,
            device,
            queue,
        }
    };

    let startup_paths: Vec<PathBuf> = std::env::args_os()
        .skip(1)
        .map(PathBuf::from)
        .filter(|path| path.exists())
        .collect();
    let mut app = App::new(startup_paths, gpu, proxy);
    event_loop.run_app(&mut app).context("run event loop")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Зона захвата правого нижнего угла в физических пикселях окна.
    fn zone(kind: WindowKind, size: PhysicalSize<u32>) -> Option<ResizeEdge> {
        resize_zone(kind, size, 1.0, 1.0, PhysicalPosition::new(0.0, 0.0))
    }

    /// Точка внутри окна по долям ширины и высоты.
    fn at(kind: WindowKind, size: PhysicalSize<u32>, fx: f64, fy: f64) -> Option<ResizeEdge> {
        resize_zone(
            kind,
            size,
            1.0,
            1.0,
            PhysicalPosition::new(size.width as f64 * fx, size.height as f64 * fy),
        )
    }

    #[test]
    fn nota_resize_corner_sits_on_the_body_edge() {
        // Окно «Ноты» при масштабе 1 — это полотно 2561×2705, сжатое в 512×541.
        let size = PhysicalSize::new(512, 541);
        // 2445/2561 ≈ 0.955 — кромка корпуса: последние непрозрачные пиксели
        // полотна. Раньше угол считался по 1.0 и попадал в прозрачное поле,
        // которое вырезает оконный регион.
        assert_eq!(
            at(WindowKind::Nota, size, 0.955, 1.0),
            Some(ResizeEdge::Corner)
        );
        assert_eq!(
            at(WindowKind::Nota, size, 0.95, 0.99),
            Some(ResizeEdge::Corner)
        );
        // Середина нижней кромки — не угол: у «Ноты» тянется только угол.
        assert_eq!(at(WindowKind::Nota, size, 0.5, 1.0), None);
    }

    #[test]
    fn list_windows_keep_the_bottom_edge_and_corner() {
        // Плейлист: 647.5×745.25 design-единиц при масштабе 1.
        let size = PhysicalSize::new(648, 745);
        assert_eq!(
            at(WindowKind::Playlist, size, 1.0, 1.0),
            Some(ResizeEdge::Corner)
        );
        assert_eq!(
            at(WindowKind::Playlist, size, 0.5, 1.0),
            Some(ResizeEdge::Bottom)
        );
        assert_eq!(
            at(WindowKind::Library, size, 0.99, 0.99),
            Some(ResizeEdge::Corner)
        );
        // Главное окно нижнюю грань не тянет — только угол.
        assert_eq!(at(WindowKind::Main, size, 0.5, 1.0), None);
        // Верхний левый угол не тянется ни у кого.
        assert_eq!(zone(WindowKind::Playlist, size), None);
    }
}
