# WINPLAYER

Аудиоплеер в стиле кассетной деки: три отдельных окна без системных рамок
(главное, плейлист, кассета), отрисовка через `wgpu`, собственный скин-пайплайн
из PSD-исходников.

## Сборка и запуск

```powershell
cargo run -p wp-app               # debug-сборка и запуск
cargo build --release -p wp-app   # релиз: target/release/winplayer.exe
```

Требования: Windows, стабильный Rust (edition 2024, `rust-toolchain.toml`
фиксирует `stable` + `clippy`/`rustfmt`) и GPU-драйвер с DX12/Vulkan.

Пути к ассетам вычисляются на этапе компиляции от `CARGO_MANIFEST_DIR`
(`crates/wp-app`), поэтому собранный `winplayer.exe` можно переносить куда
угодно — важно лишь, чтобы на месте оставался репозиторий с папкой `assets`.

Логи пишутся в `winplayer.log` рядом с exe (если создать файл не удалось —
в `%TEMP%`). Уровень задаётся через `RUST_LOG`, по умолчанию
`wp=info,wp_ui=debug,wp_app=info`.

## Структура

| Крейт            | Назначение |
| ---------------- | ---------- |
| `crates/wp-core` | Общие константы: `WindowKind`, дизайн-размеры окон (`DESIGN_SCALE = 4`), число видимых строк плейлиста |
| `crates/wp-ui`   | Рендерер `wgpu`: фоны окон, спрайты, текстовый слой (`fontdue`), раскладка в дизайн-единицах PSD, кнопки `ButtonSpec` |
| `crates/wp-audio`| Вывод звука (`cpal`/`rodio`), декодирование AAC/ALAC/MP4 (`symphonia`), тембр-контроль Bass/Treble (`tone.rs`) и лимитер |
| `crates/wp-app`  | Точка входа: event loop (`winit`), создание окон, перетаскивание/ресайз, обработка действий UI |

```
assets/sprites/           спрайты окон (PNG) + исходники PSD
tools/                    python-скрипты пайплайна скинов
crates/                   Rust-крейты воркспейса
CHANGELOG.md              история изменений
```

## Ассеты

Имя файла = имя спрайта в коде; рендерер читает
`assets/sprites/<окно>/<имя>.png`.

* `main_window/` — `main_background.png`, кнопки (`main_btn_*`,
  `kassette_button`, `playlist_button`, `random_button`), цифры
  (`main_digit_N`, `kbps_digit_N`, `kHz_digit_N`, `vol_digit_N`), VU
  (`vu_dial_*`, `vu_needle_*`, `vu_mechanism_*`), индикаторы
  (`main_ind_play`, `main_ind_pause`, `main_mono`, `main_stereo`,
  `main_spec_cell_lit`, `backlighting_on`, `balance_lvl`).
* `playlist/` — `playlist_background.png`, кнопки `pl_btn_*`, `pl_scroll_thumb`,
  `pl_scroll_handle`, `backlighting_on`.
* `kassettes/kassette_N/` — `kassette_N.png`, `wheel_1.png`, `wheel_2.png`,
  опционально `title_N.png` и `layout.txt`. Подробности формата —
  `assets/sprites/kassettes/README.md`, папки находятся автоматически.

Рядом с PNG лежат `*.psd` — это исходники для дизайнера и инструментов;
сам плеер их не читает. Шрифт берётся из системы: первый найденный из
`bahnschrift.ttf`, `segoeui.ttf`, `arial.ttf`, `tahoma.ttf`, `verdana.ttf`.

## Инструменты (`tools/`)

Нужен Python 3.11+ и пакеты `pillow numpy psd-tools opencv-python`.

* `export_main_window.py` — режет `main_window.psd` на спрайты кнопок, цифр,
  VU-механизмов и индикаторов в `assets/sprites/main_window`.
* `build_kassette_layouts.py` — генерирует `layout.txt` (и `title_N.png`) для
  каждой кассеты из её PSD.
* `psd_report.py` — отчёт по слоям PSD и размерам спрайтов.
* `capture_window.py` — скриншот окна плеера для визуальной сверки с макетом.
* `compare.py` — SSIM/пиксельный диф двух изображений.

## Проверки

```powershell
cargo test --workspace
cargo clippy --workspace --all-targets
```
