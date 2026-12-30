//! Механика проигрывателя виниловых дисков для «Ноты-203».
//!
//! Прямой перенос `crates/wp-ui/src/vinyl.rs` и `advance_vinyl` из
//! `crates/wp-ui/src/renderer/vinyl.rs`: те же константы, те же формулы и те
//! же границы. Пластинка раскручивается мотором с инерцией, тонарм едет к
//! пластинке с плавным затуханием, ручка строуба задаёт темп ±8 % и диск, и
//! звуку. Если Rust-версия и веб-«винил» разойдутся, тесты это поймают.
//!
//! Одно намеренное расхождение: flutter мотора (стохастическая составляющая
//! и мерцание сети, константы `VINYL_FLUTTER_*`) есть только здесь.
//! В Windows-версии метки на опорном диске «бегут в разнобой» сами собой —
//! угол шагает по фактическому `dt` софтверного таймера, который дрожит.
//! Айфон же рисуется из `requestAnimationFrame`, привязанного к развёртке
//! экрана, поэтому там вращение идеально ровное и метки выглядят
//! «приколотыми». Flutter возвращает айфону живость: гладкий шум (каскад двух
//! фильтров первого порядка) поверх мерцания сети 100 Гц модулируют скорость
//! шага угла менее чем на 0,6 % — метки бегут в разнобой без повторов, как
//! у настоящей вертушки.
//!
//! Второе — оценка скорости руки для скретча (`vinylScratchRateStep` и
//! `VINYL_SCRATCH_RATE_*`): скорость руки считается производной позиции по
//! времени и ведёт переменный голос скретча (буферный источник на iPhone,
//! `ScratchVoice` в Windows).

import { TAU } from "./nota";

/** mulberry32: компактный генератор с сидом, возвращает числа из [0, 1).
 * Сид зафиксирован — flutter воспроизводим покадрово. */
function mulberry32(seed: number): () => number {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

/** Скорость вращения пластинки: стандарт LP — 33⅓ об/мин ≈ 3,49 рад/с. */
export const VINYL_DISK_SPEED = (TAU * (100.0 / 3.0)) / 60.0;

/** Во сколько раз диск ускоряется на время перемотки (как удержания
 * NEXT/PREV в Windows-версии): 10× штатных оборотов. */
export const VINYL_SEEK_SPEED_FACTOR = 10.0;

/** Диапазон регулировки скорости ручкой строуба: ±8 % (Technics SL-1210). */
export const VINYL_PITCH_RANGE = 0.08;

/** Удержание NEXT/PREV в Windows-версии (`HOLD_DELAY`, `SEEK_HOLD_REPEAT`,
 * `SEEK_HOLD_STEP_SECS` в wp-app): сначала пауза 320 мс, потом шаг в секунду
 * каждые 100 мс. Короткое нажатие — соседний трек, удержание — перемотка. */
export const VINYL_HOLD_DELAY_MS = 320;
export const VINYL_SEEK_HOLD_REPEAT_MS = 100;
export const VINYL_SEEK_HOLD_STEP_SECS = 1.0;

/** Скорость ленты при перемотке удержанием: секунда за 100 мс, то есть
 * 10 с звука в секунду. Ровно столько же оборотов (`VINYL_SEEK_SPEED_FACTOR`)
 * набирает диск, поэтому пластинка и таймлайн едут вместе. */
export const VINYL_SEEK_TIMELINE_SPEED =
  VINYL_SEEK_HOLD_STEP_SECS * (1000.0 / VINYL_SEEK_HOLD_REPEAT_MS);

/** Prev на играющем дольше трёх секунд треке начинает его заново — как
 * `previous_track` в wp-app. */
export const VINYL_PREV_RESTART_SECS = 3.0;

/** Что делает короткое нажатие Prev: перезапуск текущего трека или переход
 * к предыдущему (`previous_track` в wp-app). */
export function vinylPrevTarget(position: number): "restart" | "previous" {
  return position > VINYL_PREV_RESTART_SECS ? "restart" : "previous";
}

/** Горит ли «лампочка» подсветки под кнопкой — `button_lit` из
 * `wp-ui/src/renderer/pointer.rs`. */
export function vinylButtonLit(
  action: string,
  state: { powerOn: boolean; playing: boolean },
  held = false,
): boolean {
  // На выключенном приборе индикация обесточена: остаётся только кнопка
  // питания — и та загорается лишь под пальцем (наведение/нажатие).
  if (!state.powerOn && action !== "power") {
    return false;
  }
  if (held) {
    return true;
  }
  if (action === "power") {
    // Кнопка питания горит, пока прибор включён.
    return state.powerOn;
  }
  return action === "play" ? state.playing : false;
}

/** Нейтральное положение ручки: середина полного хода. */
export const VINYL_PITCH_NEUTRAL = 0.5;

/** Полный угол поворота ручки от −8 % до +8 %: ход в 240°. */
export const VINYL_PITCH_SWEEP = (240.0 * Math.PI) / 180.0;

/** Сколько design-единиц пальца перекрывают весь ход ручки (−8 % … +8 %). */
export const VINYL_PITCH_DRAG_SPAN = 400.0;

/** Скорость раскрутки мотора (1/с): пластинка выходит на 33⅓ примерно за
 * полсекунды — как у настоящего проигрывателя с инерционным маховиком. */
export const VINYL_SPIN_UP_RATE = 6.0;

/** Скорость выбега после отключения мотора (1/с): около трёх секунд. */
export const VINYL_SPIN_DOWN_RATE = 1.4;

/** Угловая скорость, ниже которой пластинка считается остановленной. */
export const VINYL_SPIN_EPS = 0.05;

/** Глубина стохастической составляющей flutter мотора (доля скорости):
 * гладкий шум вместо синусоид — метки не качаются как маятник, а бегут в
 * разнобой. Шум с зажимом ±1, фактическая глубина не превышает ±0,5 %. */
export const VINYL_FLUTTER_STOCH_DEPTH = 0.005;

/** Усиление каскада шума: калибровано так, что за минуты шума шум доходит
 * примерно до ±0,9 зажима и не залипает на нём. */
export const VINYL_FLUTTER_STOCH_GAIN = 3.5;

/** Постоянная времени медленного фильтра каскада (с): спектр шума сидит в
 * полосе 0,1–1 Гц — «медленное wow» вертушки. */
export const VINYL_FLUTTER_STOCH_TAU_SLOW = 0.35;

/** Постоянная времени быстрого фильтра каскада (с). */
export const VINYL_FLUTTER_STOCH_TAU_FAST = 0.12;

/** Глубина мерцания сети (доля скорости): пульсация момента на удвоенной
 * частоте сети. На кадровом интервале алиасится в блуждающее биение —
 * мелкая текстура мотора, честные 0,08 %. */
export const VINYL_FLUTTER_MAINS_DEPTH = 0.0008;

/** Частота мерцания сети (Гц): удвоенная частота сети 50 Гц. */
export const VINYL_FLUTTER_MAINS_RATE = 100.0;

/** Сид псевдослучайного генератора (mulberry32): зафиксирован, чтобы два
 * одинаковых механики вели себя одинаково, а тесты воспроизводились. */
export const VINYL_FLUTTER_SEED = 0x5f3759df;

/** Угол тонарма «на пластинке»: поворот штатной позы PSD над пластинкой. */
export const VINYL_TONEARM_ON_ANGLE = (25.35 * Math.PI) / 180.0;

/** Запас, при котором тонарм считается севшим на пластинку (рад). */
export const VINYL_TONEARM_EPS = 0.002;

/** Скорость хода тонарма (1/с): плавное затухание без рывков. */
export const VINYL_TONEARM_RATE = 5.0;

/** Пауза после открытия защёлки перед началом хода тонарма (с): сначала
 * защёлка открывается, затем рука трогается с места. На обратном пути
 * порядок обратный — защёлка закрывается после возврата руки. */
export const VINYL_FIXATOR_OPEN_DELAY = 0.2;

/** Ход бегунка громкости (центр бегунка, design-единицы). Верх подобран
 * так, чтобы при максимуме верхний край бегунка (высота 110) доходил до
 * верхней границы утопленной панели шкалы (y = 1145). */
export const VINYL_VOL_TOP = 1200.0;
export const VINYL_VOL_BOTTOM = 1635.0;

/** Полотно бегунка громкости (x, y, w, h) — y пересчитывается по уровню. */
export const VINYL_VOLUME_THUMB: [number, number, number, number] = [
  2161.0, 1288.0, 95.0, 110.0,
];

/** Состояние транспорта для целей тонарма и мотора. */
export type VinylPlayback = "playing" | "paused" | "stopped";

/** Уровень громкости по y-координате точки захвата (0..1). */
export function vinylVolumeLevel(y: number): number {
  return clamp01(
    (VINYL_VOL_BOTTOM - y) / (VINYL_VOL_BOTTOM - VINYL_VOL_TOP),
  );
}

/** Прямоугольник бегунка при текущей громкости. */
export function vinylVolumeThumbRect(
  volume: number,
): [number, number, number, number] {
  const level = clamp01(volume);
  const center =
    VINYL_VOL_TOP + (VINYL_VOL_BOTTOM - VINYL_VOL_TOP) * (1.0 - level);
  return [
    VINYL_VOLUME_THUMB[0],
    center - VINYL_VOLUME_THUMB[3] * 0.5,
    VINYL_VOLUME_THUMB[2],
    VINYL_VOLUME_THUMB[3],
  ];
}

/** Множитель скорости пластинки для положения ручки `level` (0..1):
 * 0.5 — нейтраль (1.0×), 0 — −8 % (0.92×), 1 — +8 % (1.08×). Тот же
 * множитель уходит в аудиодвижок: звук и диск замедляются вместе. */
export function vinylPitchFactor(level: number): number {
  return (
    1.0 + (clamp01(level) - VINYL_PITCH_NEUTRAL) * 2.0 * VINYL_PITCH_RANGE
  );
}

/** Угол поворота спрайта ручки для положения `level` (0..1). Нейтраль
 * совпадает с ориентацией слоя в PSD (угол 0). */
export function vinylPitchAngle(level: number): number {
  return (clamp01(level) - VINYL_PITCH_NEUTRAL) * VINYL_PITCH_SWEEP;
}

/** Положение ручки после перетаскивания: `dy` — смещение пальца вверх в
 * design-единицах. Отсчёт идёт от уровня в момент захвата. */
export function vinylPitchDragLevel(startLevel: number, dy: number): number {
  return clamp01(startLevel + dy / VINYL_PITCH_DRAG_SPAN);
}

/** Кольцо бороздок (design-единицы) — зона «диджейского» захвата: чёрная
 * область между кромкой этикетки и краем диска. Радиусы подобраны по PSD:
 * кромка этикетки ≈ 250 px, край диска ≈ 713 px. Паритет:
 * `VINYL_SCRATCH_R_*` в `crates/wp-ui/src/vinyl.rs`. */
export const VINYL_SCRATCH_R_INNER = 254.0;
export const VINYL_SCRATCH_R_OUTER = 712.0;

/** Радиусы кольца бороздок DJ-пластинки (полотно 1402×1402): кромка
 * этикетки ≈ 251 px, край диска ≈ 700 px. Паритет: `DJ_SCRATCH_R_*` в
 * `crates/wp-ui/src/vinyl.rs`. */
export const VINYL_DJ_SCRATCH_R_INNER = 251.0;
export const VINYL_DJ_SCRATCH_R_OUTER = 700.0;

/** Попадает ли точка в кольцо бороздок. Ось и радиусы передаются
 * аргументами (в Rust они берутся из констант окна — те же значения, что
 * `pivots.disk` и `scratch` раскладки). Паритет: `vinyl_scratch_hit_for` в
 * `crates/wp-ui/src/vinyl.rs`. */
export function vinylScratchHit(
  point: [number, number],
  pivot: [number, number],
  inner: number = VINYL_SCRATCH_R_INNER,
  outer: number = VINYL_SCRATCH_R_OUTER,
): boolean {
  const dx = point[0] - pivot[0];
  const dy = point[1] - pivot[1];
  const dist2 = dx * dx + dy * dy;
  return (
    dist2 >= inner * inner &&
    dist2 <= outer * outer
  );
}

/** Угол точки относительно оси пластинки (рад): отсчёт для руки во время
 * скретча — рука «берёт» пластинку под этим углом и водит её вокруг оси.
 * Паритет: `vinyl_scratch_angle` в `crates/wp-ui/src/vinyl.rs`. */
export function vinylScratchAngle(
  point: [number, number],
  pivot: [number, number],
): number {
  return Math.atan2(point[1] - pivot[1], point[0] - pivot[0]);
}

/** Скретч «винила»: постоянная сглаживания скорости руки, с. Скорость руки
 * — производная позиции звука по времени (секунд трека за секунду, 1× —
 * обычное воспроизведение). Экспоненциальное сглаживание убирает дрожание
 * 60-Гц указателя и даёт пластинке короткую инерцию при развороте. */
export const VINYL_SCRATCH_RATE_TAU = 0.025;

/** Скретч «винила»: предел скорости звука относительно 1× в обе стороны
 * (быстрее руки диджей не крутит; заодно это бережёт буфер от перелёта). */
export const VINYL_SCRATCH_RATE_MAX = 8.0;

/** Скретч «винила»: порог нулевой скорости — ниже него рука считается
 * замершей, чтобы звук не тянулся на остатках фильтра. */
export const VINYL_SCRATCH_RATE_EPS = 0.02;

/** Шаг оценки скорости руки для скретча: `rate` — прошлая сглаженная
 * скорость, `position` и `previousPosition` — позиция звука (с) на текущем
 * и прошлом кадре, `dt` — время между кадрами (с). Возвращает новую скорость
 * (секунд трека за секунду, знак — направление). Мобильное развитие: на iOS
 * звук ведётся переменным `playbackRate` буфера; Rust-версия считает её так
 * же (`crates/wp-app/src/vinyl.rs`). */
export function vinylScratchRateStep(
  rate: number,
  position: number,
  previousPosition: number,
  dt: number,
): number {
  if (!Number.isFinite(dt) || dt <= 0.0005) {
    return rate;
  }
  const raw = Math.min(
    VINYL_SCRATCH_RATE_MAX,
    Math.max(
      -VINYL_SCRATCH_RATE_MAX,
      (position - previousPosition) / dt,
    ),
  );
  const blend = 1.0 - Math.exp(-dt / VINYL_SCRATCH_RATE_TAU);
  let next = rate + (raw - rate) * blend;
  if (
    Math.abs(raw) < VINYL_SCRATCH_RATE_EPS &&
    Math.abs(next) < VINYL_SCRATCH_RATE_EPS
  ) {
    next = 0.0;
  }
  return Math.min(
    VINYL_SCRATCH_RATE_MAX,
    Math.max(-VINYL_SCRATCH_RATE_MAX, next),
  );
}

/** Шаг оценки скорости руки для DJ-пластинки: `rate` — прошлая сглаженная
 * скорость (в долях 1×, ±[`VINYL_SCRATCH_RATE_MAX`]), `deltaAngle` — поворот
 * руки за кадр (рад), `dt` — время между кадрами (с). Угол переводится в
 * обороты пластинки через [`VINYL_DISK_SPEED`], как в Windows. Паритет:
 * `vinyl_dj_rate_step` в `crates/wp-app/src/vinyl.rs`. */
export function vinylDjRateStep(
  rate: number,
  deltaAngle: number,
  dt: number,
): number {
  if (!Number.isFinite(dt) || dt <= 0.0005) {
    return rate;
  }
  const raw = Math.min(
    VINYL_SCRATCH_RATE_MAX,
    Math.max(
      -VINYL_SCRATCH_RATE_MAX,
      deltaAngle / dt / VINYL_DISK_SPEED,
    ),
  );
  const blend = 1.0 - Math.exp(-dt / VINYL_SCRATCH_RATE_TAU);
  let next = rate + (raw - rate) * blend;
  if (
    Math.abs(raw) < VINYL_SCRATCH_RATE_EPS &&
    Math.abs(next) < VINYL_SCRATCH_RATE_EPS
  ) {
    next = 0.0;
  }
  return Math.min(
    VINYL_SCRATCH_RATE_MAX,
    Math.max(-VINYL_SCRATCH_RATE_MAX, next),
  );
}

/** Целевая угловая скорость пластинки (рад/с). Перемотка гонит диск до
 * 10× штатных скоростей в направление перемотки; мотор — до 33⅓; иначе
 * цель нулевая и диск выбегает по инерции. */
export function vinylTargetSpeed(
  motor: boolean,
  seekDir: number,
  powerOn: boolean,
): number {
  if (!powerOn) {
    return 0.0;
  }
  if (seekDir !== 0) {
    return Math.sign(seekDir) * VINYL_DISK_SPEED * VINYL_SEEK_SPEED_FACTOR;
  }
  if (motor) {
    return VINYL_DISK_SPEED;
  }
  return 0.0;
}

/** Один шаг инерции пластинки: `spin` экспоненциально стремится к `target`
 * с показателем `rate`. Когда мотор выключен и скорость упала ниже
 * [`VINYL_SPIN_EPS`], пластинка считается остановленной. */
export function vinylSpinStep(
  spin: number,
  target: number,
  rate: number,
  motor: boolean,
  dt: number,
): number {
  const next = spin + (target - spin) * (1.0 - Math.exp(-dt * rate));
  if (!motor && Math.abs(next) < VINYL_SPIN_EPS) {
    return 0.0;
  }
  return next;
}

/** Состояние «винила»: вращение пластинки, положение тонарма, запрошенный
 * запуск, направление перемотки и ручка строуба. */
export class VinylMechanics {
  /** Накопленный угол поворота пластинки (рад). */
  angle = 0.0;
  /** Текущая угловая скорость пластинки (рад/с). */
  spin = 0.0;
  /** Текущий поворот тонарма: 0 — штатное место, на пластинке —
   * [`VINYL_TONEARM_ON_ANGLE`]. */
  armAngle = 0.0;
  /** Защёлка открыта: включается до начала хода руки и остаётся открытой,
   * пока рука не вернётся на штатное место. */
  fixatorOpen = false;
  /** Остаток паузы после открытия защёлки до начала хода тонарма (с). */
  fixatorDelay = 0.0;
  /** Запрошен запуск: звук начнётся только после касания иглы диска. */
  tonearmCue = false;
  /** Направление перемотки: 0 — нет, +1 — вперёд, −1 — назад. */
  seekDir = 0;
  /** Положение ручки строуба (0..1): 0.5 — нейтраль. */
  pitchLevel = VINYL_PITCH_NEUTRAL;
  /** Диск на шпинделе есть: в ленте хотя бы один трек. */
  hasTracks = false;
  /** Питание прибора (общее с «Нотой»). */
  powerOn = false;
  /** Пластинка в руке («диджейский» скретч): палец на бороздках, угол задаёт
   * рука (`scratchSet`), а не мотор. Мотор при этом продолжает набирать
   * обороты — после отпускания диск подхватывается с накопленной скоростью,
   * как маховик. Паритет: `VinylState::scratch_held` в
   * `crates/wp-ui/src/vinyl.rs`. */
  scratchHeld = false;
  /** Часы модуляции мотора (с): фаза flutter идёт от накопленного `dt`.
   * Приватные — это внутренность механики, наружу отдаётся только угол. */
  private flutterTime = 0;
  /** Состояние двух фильтров каскада шума и генератор с сидом. */
  private flutterN1 = 0.0;
  private flutterN2 = 0.0;
  private flutterRand: () => number;

  /** Сид flutter передаётся только ради тестов: в бою — фиксированный
   * `VINYL_FLUTTER_SEED`. */
  constructor(flutterSeed: number = VINYL_FLUTTER_SEED) {
    this.flutterRand = mulberry32(flutterSeed);
  }

  /** Целевой угол тонарма: на пластинке — пока играет музыка или запрошен
   * запуск; на паузе и при остановке рука уезжает на штатное место. */
  armTarget(playback: VinylPlayback): number {
    const onRecord =
      this.powerOn && (playback === "playing" || this.tonearmCue);
    return onRecord ? VINYL_TONEARM_ON_ANGLE : 0.0;
  }

  /** Крутит ли мотор: питание подано, а транспорт играет или стоит на
   * паузе; запрошенный запуск разгоняет диск заранее. */
  motorRunning(playback: VinylPlayback): boolean {
    return (
      this.powerOn &&
      (playback === "playing" || playback === "paused" || this.tonearmCue)
    );
  }

  pitchFactor(): number {
    return vinylPitchFactor(this.pitchLevel);
  }

  pitchAngle(): number {
    return vinylPitchAngle(this.pitchLevel);
  }

  /** Достиг ли тонарм пластинки: приложение начинает звук только с этого
   * момента. */
  tonearmOnRecord(): boolean {
    return (
      this.powerOn &&
      Math.abs(this.armAngle - VINYL_TONEARM_ON_ANGLE) <= VINYL_TONEARM_EPS
    );
  }

  /** Запрошен запуск: тонарм едет на пластинку, а звук ждёт её. */
  cue(): boolean {
    if (this.tonearmCue) {
      return false;
    }
    this.tonearmCue = true;
    return true;
  }

  /** Отмена запрошенного запуска: тонарм уезжает на штатное место. */
  cancelCue(): boolean {
    if (!this.tonearmCue) {
      return false;
    }
    this.tonearmCue = false;
    return true;
  }

  /** Направление перемотки (приложение ставит его, пока идёт перемотка). */
  setSeek(dir: number): boolean {
    const value = Math.max(-1, Math.min(1, Math.round(dir)));
    if (this.seekDir === value) {
      return false;
    }
    this.seekDir = value;
    return true;
  }

  /** Хватает пластинку за бороздки (скретч). Возвращает `false`, если
   * пластинка уже в руке. Паритет: `vinyl_scratch_begin` в
   * `crates/wp-ui/src/renderer/vinyl.rs`. */
  scratchBegin(): boolean {
    if (this.scratchHeld) {
      return false;
    }
    this.scratchHeld = true;
    return true;
  }

  /** Ставит пластинку под угол, заданный рукой: значение нормализуется в
   * [0, TAU) — спрайты поворачиваются на любой угол, но накопленное значение
   * руки иначе ушло бы за пределы круга. Паритет: `vinyl_scratch_set` в
   * `crates/wp-ui/src/renderer/vinyl.rs`. */
  scratchSet(angle: number): boolean {
    if (!this.scratchHeld) {
      return false;
    }
    let next = angle % TAU;
    if (next < 0.0) {
      next += TAU;
    }
    this.angle = next;
    return true;
  }

  /** Отпускает пластинку: мотор снова правит вращением с накопленной
   * скорости. Паритет: `vinyl_scratch_end` в
   * `crates/wp-ui/src/renderer/vinyl.rs`. */
  scratchEnd(): boolean {
    if (!this.scratchHeld) {
      return false;
    }
    this.scratchHeld = false;
    return true;
  }

  /** Ставит тонарм мгновенно в целевое положение, а пластинку — на рабочую
   * скорость: нужно при входе в окно «винил», пока музыка уже играет. */
  snap(playback: VinylPlayback): void {
    this.armAngle = this.armTarget(playback);
    this.fixatorOpen = this.armAngle > 0;
    this.fixatorDelay = 0;
    if (this.motorRunning(playback)) {
      this.spin = VINYL_DISK_SPEED * this.pitchFactor();
    }
  }

  /** Продвигает механику на `dt` секунд: пластинка крутится, тонарм идёт к
   * цели. Возвращает `true`, если что-то двинулось. */
  advance(dt: number, playback: VinylPlayback): boolean {
    const step = Math.max(0.0, dt);
    let dirty = false;
    const motor = this.motorRunning(playback);
    const seeking = this.seekDir !== 0 && this.powerOn;
    const targetSpeed =
      vinylTargetSpeed(motor, this.seekDir, this.powerOn) * this.pitchFactor();
    const driving = seeking || motor;
    const rate = driving ? VINYL_SPIN_UP_RATE : VINYL_SPIN_DOWN_RATE;
    this.spin = vinylSpinStep(this.spin, targetSpeed, rate, driving, step);
    // Скретч: пластинка в руке — мотор продолжает набирать обороты, но угол
    // задаёт рука (`scratchSet`), а не инерция. Паритет: `advance_vinyl` в
    // `crates/wp-ui/src/renderer/vinyl.rs`.
    if (this.spin !== 0.0 && !this.scratchHeld) {
      // Модуляция мотора: шаг угла «плавает» на доли процента, как у
      // настоящего мотора с маховиком. На выбеге мотор не работает, и
      // диск крутится ровным экспоненциальным затуханием — без flutter.
      const flutter = driving ? this.flutterFactor(step) : 1.0;
      // При перемотке назад угол уходит в отрицательные значения: держим
      // его в [0, TAU), чтобы поворот спрайтов оставался однообразным.
      let angle = (this.angle + step * this.spin * flutter) % TAU;
      if (angle < 0.0) {
        angle += TAU;
      }
      this.angle = angle;
      dirty = true;
    }
    // Тонарм идёт к цели с плавным затуханием: без рывков в начале и в
    // конце хода, как у настоящего привода тонарма. Защёлка открывается до
    // начала движения и закрывается после возврата руки.
    const target = this.armTarget(playback);
    if (this.advanceArm(target, step)) {
      dirty = true;
    }
    return dirty;
  }

  /** Множитель скорости от модуляции мотора: гладкий шум (каскад двух
   * фильтров первого порядка над равномерным шумом) поверх мерцания сети.
   * Вызывается только при вращении под мотором; `step` продвигает фильтры и
   * фазу. Глубина мала (суммарно < 0,6 %), поэтому скорость шага угла всегда
   * положительна и монотонность вращения сохраняется. */
  private flutterFactor(step: number): number {
    this.flutterTime += step;
    const white = this.flutterRand() * 2.0 - 1.0;
    const kSlow = step / (VINYL_FLUTTER_STOCH_TAU_SLOW + step);
    const kFast = step / (VINYL_FLUTTER_STOCH_TAU_FAST + step);
    this.flutterN1 += (white - this.flutterN1) * kSlow;
    this.flutterN2 += (this.flutterN1 - this.flutterN2) * kFast;
    let noise = this.flutterN2 * VINYL_FLUTTER_STOCH_GAIN;
    if (noise > 1.0) {
      noise = 1.0;
    } else if (noise < -1.0) {
      noise = -1.0;
    }
    const mains = Math.sin(TAU * VINYL_FLUTTER_MAINS_RATE * this.flutterTime);
    return (
      1.0 +
      VINYL_FLUTTER_STOCH_DEPTH * noise +
      VINYL_FLUTTER_MAINS_DEPTH * mains
    );
  }

  /** Продвигает защёлку и тонарм к цели `target` на `dt` секунд. При
   * движении на пластинку сначала открывается защёлка, затем после
   * [`VINYL_FIXATOR_OPEN_DELAY`] начинает двигаться тонарм. На обратном пути
   * тонарм доходит до штатного места, и только потом защёлка закрывается. */
  private advanceArm(target: number, dt: number): boolean {
    const step = Math.max(0, dt);
    let moved = false;
    if (target > 0 && !this.fixatorOpen) {
      this.fixatorOpen = true;
      this.fixatorDelay = VINYL_FIXATOR_OPEN_DELAY;
      moved = true;
    }
    let armStep = step;
    if (target > 0 && this.fixatorDelay > 0) {
      const wait = Math.min(this.fixatorDelay, armStep);
      this.fixatorDelay -= wait;
      armStep -= wait;
    }
    if (armStep > 0) {
      const diff = target - this.armAngle;
      if (Math.abs(diff) > VINYL_TONEARM_EPS) {
        this.armAngle += diff * (1.0 - Math.exp(-armStep * VINYL_TONEARM_RATE));
        moved = true;
      } else if (this.armAngle !== target) {
        this.armAngle = target;
        moved = true;
      }
    }
    if (target === 0 && this.armAngle === 0 && this.fixatorOpen) {
      this.fixatorOpen = false;
      this.fixatorDelay = 0;
      moved = true;
    }
    return moved;
  }
}

/** Механика DJ-вертушки: у неё нет своего мотора и позиции трека — угол
 * диска задаёт только рука (скретч), а тонарм и защёлка следуют питанию
 * мгновенно (готовый слой `tonarm_on`). Паритет: ветка `WindowKind::VinylDj`
 * в `advance_vinyl`, `vinyl_snap_mechanics` и `set_vinyl_power` из
 * `crates/wp-ui/src/renderer/vinyl.rs`. */
export class VinylDjMechanics {
  /** Угол поворота диска (рад), нормализованный в [0, TAU). */
  angle = 0.0;
  /** Поворот тонарма: 0 — штатное место, на пластинке —
   * [`VINYL_TONEARM_ON_ANGLE`]. */
  armAngle = 0.0;
  /** Защёлка открыта ровно тогда, когда подано питание. */
  fixatorOpen = false;
  fixatorDelay = 0.0;
  /** Положение ручки строуба (0..1): 0.5 — нейтраль. */
  pitchLevel = VINYL_PITCH_NEUTRAL;
  /** Диск на шпинделе есть: в ленте хотя бы один трек. */
  hasTracks = false;
  /** Питание прибора (общее с «Нотой»). */
  powerOn = false;
  /** Диск в руке (палец на бороздках). */
  scratchHeld = false;

  pitchFactor(): number {
    return vinylPitchFactor(this.pitchLevel);
  }

  pitchAngle(): number {
    return vinylPitchAngle(this.pitchLevel);
  }

  tonearmOnRecord(): boolean {
    return (
      this.powerOn &&
      Math.abs(this.armAngle - VINYL_TONEARM_ON_ANGLE) <= VINYL_TONEARM_EPS
    );
  }

  /** Питание изменилось: тонарм и защёлка встают на место мгновенно
   * (`set_vinyl_power` для `WindowKind::VinylDj`). Возвращает `true`, если
   * что-то изменилось. */
  setPower(on: boolean): boolean {
    if (this.powerOn === on) {
      return false;
    }
    this.powerOn = on;
    this.armAngle = on ? VINYL_TONEARM_ON_ANGLE : 0.0;
    this.fixatorOpen = on;
    this.fixatorDelay = 0.0;
    return true;
  }

  /** Ставит тонарм и защёлку по питанию мгновенно (вход в окно). */
  snap(): void {
    this.armAngle = this.powerOn ? VINYL_TONEARM_ON_ANGLE : 0.0;
    this.fixatorOpen = this.powerOn;
    this.fixatorDelay = 0.0;
  }

  /** Продвигает DJ-механику на кадр: угол диска мотор не трогает, а
   * тонарм и защёлка приводятся к питанию (как `advance_vinyl` для DJ).
   * Возвращает `true`, если что-то изменилось. */
  advance(): boolean {
    let dirty = false;
    const target = this.powerOn ? VINYL_TONEARM_ON_ANGLE : 0.0;
    if (Math.abs(this.armAngle - target) > Number.EPSILON) {
      this.armAngle = target;
      dirty = true;
    }
    if (this.fixatorOpen !== this.powerOn) {
      this.fixatorOpen = this.powerOn;
      dirty = true;
    }
    if (this.fixatorDelay !== 0.0) {
      this.fixatorDelay = 0.0;
      dirty = true;
    }
    return dirty;
  }

  scratchBegin(): boolean {
    if (this.scratchHeld) {
      return false;
    }
    this.scratchHeld = true;
    return true;
  }

  scratchSet(angle: number): boolean {
    if (!this.scratchHeld) {
      return false;
    }
    let next = angle % TAU;
    if (next < 0.0) {
      next += TAU;
    }
    this.angle = next;
    return true;
  }

  scratchEnd(): boolean {
    if (!this.scratchHeld) {
      return false;
    }
    this.scratchHeld = false;
    return true;
  }
}

function clamp01(value: number): number {
  return Math.min(1.0, Math.max(0.0, value));
}