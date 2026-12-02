//! Win32: DWM-оформление, форма окна, слоистый рендер, курсор и монитор.

use winit::dpi::PhysicalPosition;
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::Window;

use crate::WindowState;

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
pub(crate) fn disable_dwm_frame(window: &Window) {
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
pub(crate) fn apply_window_shape(window: &Window, spans: &[(u32, u32, u32)], redraw: bool) {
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
pub(crate) fn refresh_nota_shape(state: &mut WindowState) {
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
pub(crate) fn window_hwnd(window: &Window) -> Option<isize> {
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
pub(crate) fn make_layered_window(window: &Window) {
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
pub(crate) fn ensure_layered_window(window: &Window) {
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
pub(crate) struct LayeredWindow {
    hwnd: isize,
    /// Хендлы хранятся ровно такими, какими их вернула система: на x64 GDI
    /// отдаёт 32-битный хендл со знаковым расширением в старших битах, и
    /// усечение до `u32` превращает его в другое (невалидное) значение.
    screen_dc: isize,
    mem_dc: isize,
    bitmap: isize,
    /// Адрес пикселей DIB (а не указатель — структура остаётся `Send`).
    bits: usize,
    pub(crate) width: u32,
    pub(crate) height: u32,
}

#[cfg(target_os = "windows")]
impl LayeredWindow {
    pub(crate) fn new(hwnd: isize, width: u32, height: u32) -> Option<Self> {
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
    pub(crate) fn present(&self, pixels: &[u8]) {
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
pub(crate) struct LayeredWindow;

#[cfg(not(target_os = "windows"))]
impl LayeredWindow {
    pub(crate) fn new(_hwnd: isize, _width: u32, _height: u32) -> Option<Self> {
        None
    }

    pub(crate) fn present(&self, _pixels: &[u8]) {}
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn window_hwnd(_window: &Window) -> Option<isize> {
    None
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn make_layered_window(_window: &Window) {}

#[cfg(not(target_os = "windows"))]
pub(crate) fn ensure_layered_window(_window: &Window) {}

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

pub(crate) fn global_cursor_position() -> Option<PhysicalPosition<i32>> {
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
pub(crate) fn monitor_work_area(window: &Window) -> Option<[i32; 4]> {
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
pub(crate) fn move_window(window: &Window, x: i32, y: i32) {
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
pub(crate) fn raise_window_topmost(window: &Window) {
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
pub(crate) fn window_rect(window: &Window) -> Option<[i32; 4]> {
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
pub(crate) fn capture_cursor(window: &Window, capture: bool) {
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
