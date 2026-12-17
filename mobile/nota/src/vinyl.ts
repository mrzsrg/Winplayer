//! Механика проигрывателя виниловых дисков для «Ноты-203».
//!
//! Прямой перенос `crates/wp-ui/src/vinyl.rs` и `advance_vinyl` из
//! `crates/wp-ui/src/renderer/vinyl.rs`: те же константы, те же формулы и те
//! же границы. Пластинка раскручивается мотором с инерцией, тонарм едет к
//! пластинке с плавным затуханием, ручка строуба задаёт темп ±8 % и диск, и
//! звуку. Если Rust-версия и веб-«винил» разойдутся, тесты это поймают.
//!
//! Одно намеренное расхождение: flutter мотора ([`VINYL_FLUTTER_WOW_DEPTH`]
//! и соседние константы) есть только здесь. В Windows-версии метки на опорном
//! диске «бегут в разнобой» сами собой — угол шагает по фактическому `dt`
//! софтверного таймера, который дрожит. Айфон же рисуется из
//! `requestAnimationFrame`, привязанного к развёртке экрана, поэтому там
//! вращение идеально ровное и метки выглядят «приколотыми». Flutter
//! возвращает айфону живость: сумма трёх несоизмеримых синусоид модулирует
//! скорость шага угла на доли процента — метки медленно плывут вперёд-назад,
//! как у настоящей вертушки.
//!
//! Второе намеренное расхождение: стробические ряды
//! ([`VINYL_STROBE_RING_DOTS`]) рисуются только здесь. Как у настоящей
//! стробоскопической шайбы, ряды точек на ободе опорного диска под виртуальной
//! лампой бегут с разными скоростями, и соседние ряды — в разные стороны.

import { TAU } from "./nota";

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

/** Глубина главной «волны» мотора (доля скорости): модуляция момента, как
 * у ленточного привода с маховиком. ±0,6 % — wow живой вертушки с подношенным
 * ремнём, под стробоскопом метки заметно «плывут». */
export const VINYL_FLUTTER_WOW_DEPTH = 0.006;

/** Частота главной волны (Гц): период около 1,4 с. */
export const VINYL_FLUTTER_WOW_RATE = 0.7;

/** Глубина второй, несоизмеримой с главной волны (доля скорости). */
export const VINYL_FLUTTER_DRIFT_DEPTH = 0.002;

/** Частота второй волны (Гц): период около 5,9 с. */
export const VINYL_FLUTTER_DRIFT_RATE = 0.17;

/** Глубина третьей, самой медленной волны (доля скорости): долгий уход
 * скорости, из-за которого рисунок не повторяется и на десятках секунд. */
export const VINYL_FLUTTER_SLOW_DEPTH = 0.001;

/** Частота третьей волны (Гц): период около 20 с. Все три частоты
 * несоизмеримы — метки «бегут в разнобой», а не качаются как маятник. */
export const VINYL_FLUTTER_SLOW_RATE = 0.05;

/** Частота виртуальной «стробоскопической лампы» (Гц): частота сети. Ряды
 * точек на ободе опорного диска рисуются так, как их видно под этой лампой. */
export const VINYL_STROBE_FLASH_RATE = 50;

/** Число точек в рядах (наружу → внутрь). Ряды несоизмеримы между собой и
 * с частотой лампы, поэтому каждый ряд бежит со своей скоростью, а соседние
 * — в разные стороны: один почти замирает, другой медленнее, третий быстрее —
 * как на настоящей стробоскопической шайбе. */
export const VINYL_STROBE_RING_DOTS: readonly number[] = [60, 90, 120];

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
  2277.0, 1288.0, 95.0, 110.0,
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
  /** Кажущиеся углы стробических рядов точек (рад, накопленные): каждый ряд
   * вращается не с честной скоростью, а с видимой под виртуальной лампой
   * ([`VINYL_STROBE_FLASH_RATE`]). */
  readonly strobeAngles: number[] = [0, 0, 0];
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
  /** Часы модуляции мотора (с): фаза flutter идёт от накопленного `dt`.
   * Приватные — это внутренность механики, наружу отдаётся только угол. */
  private flutterTime = 0;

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
    if (this.spin !== 0.0) {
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
      // Стробический вид: каждый ряд точек вращается не с честной скоростью,
      // а с видимой под виртуальной лампой — фаза привязана к частоте вспышек,
      // поэтому ряды с разным числом точек бегут по-разному, и соседние ряды
      // идут в разные стороны. Скорость берётся та же, что и шаг угла
      // (с flutter), чтобы биение мотора «дышало» и в застывшем ряду.
      const lock = TAU * VINYL_STROBE_FLASH_RATE;
      const speed = this.spin * flutter;
      for (let i = 0; i < this.strobeAngles.length; i += 1) {
        const dots = VINYL_STROBE_RING_DOTS[i];
        const nearest = Math.round((speed * dots) / lock);
        const apparent = speed - (lock * nearest) / dots;
        this.strobeAngles[i] += apparent * step;
      }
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

  /** Множитель скорости от модуляции мотора: сумма трёх несоизмеримых
   * синусоид вокруг 1. Вызывается только при вращении под мотором; `step`
   * продвигает фазу. Глубина мала (суммарно < 1 %), поэтому скорость
   * шага угла всегда положительна и монотонность вращения сохраняется. */
  private flutterFactor(step: number): number {
    this.flutterTime += step;
    const t = this.flutterTime;
    return (
      1.0 +
      VINYL_FLUTTER_WOW_DEPTH * Math.sin(TAU * VINYL_FLUTTER_WOW_RATE * t) +
      VINYL_FLUTTER_DRIFT_DEPTH * Math.sin(TAU * VINYL_FLUTTER_DRIFT_RATE * t) +
      VINYL_FLUTTER_SLOW_DEPTH * Math.sin(TAU * VINYL_FLUTTER_SLOW_RATE * t)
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

function clamp01(value: number): number {
  return Math.min(1.0, Math.max(0.0, value));
}