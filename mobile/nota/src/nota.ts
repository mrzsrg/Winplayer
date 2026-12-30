//! Механическая логика «Ноты-203»: точный перенос
//! `crates/wp-ui/src/nota.rs` (защёлки, катушки, счётчик, регуляторы).
//!
//! Отличия от Rust-оригинала только в именах (`snake_case` → `camelCase`) и в
//! отсутствии GPU: всё остальное — те же числа и та же последовательность
//! состояний. Тесты `tests/nota.test.ts` повторяют проверки `wp-ui`.

export const TAU = Math.PI * 2;

/** Полный ход регулятора: 262,5° от метки «0» в PSD до края шкалы «7». */
export const NOTA_KNOB_SWEEP = (262.5 * Math.PI) / 180;

/** Скорость катушек, рад/с: 19,05 см/с и 9,53 см/с. */
export const NOTA_REEL_SPEED_19 = 2.2;
export const NOTA_REEL_SPEED_9 = 1.15;
/** Перемотка в 21 раз быстрее воспроизведения. */
export const NOTA_WIND_FACTOR = 21;
/** Ускорение инерционного кивка после остановки. */
export const NOTA_WOBBLE_SPEEDUP = 5;
export const NOTA_WOBBLE_PERIOD = 0.5 / NOTA_WOBBLE_SPEEDUP;
export const NOTA_WOBBLE_DECAY = 0.28 / NOTA_WOBBLE_SPEEDUP;
export const NOTA_WOBBLE_GAIN = 0.006;
export const NOTA_WOBBLE_MAX = 0.05;
export const NOTA_WOBBLE_MIN = 0.008;

/** Лента счётчика: один цикл цифр 0..9. */
export const NOTA_COUNTER_LOOP = 482;
export const NOTA_COUNTER_MODULUS = 1000;
export const NOTA_COUNTER_DIGIT_Y = [
  25.5, 75.0, 123.0, 172.0, 219.5, 267.5, 314.5, 361.5, 407.5, 454.5,
] as const;

/** Сколько design-единиц перекрывает полный ход регулятора мышью. */
export const NOTA_KNOB_DRAG_SPAN = 400;

/** VU: шкала, покой и сглаживание — как в главном окне плеера. */
export const VU_SWEEP = (82 * Math.PI) / 180;
export const VU_REST = 0;
export const VU_ATTACK = 0.3;
export const VU_RELEASE = 0.05;

export type Transport = "none" | "prev" | "play" | "next";
/** Защёлки дорожек «1-4» / «3-2»: только вокал, только инструментал или
 * обычный полный микс, когда обе клавиши отжаты. */
export type NotaStem = "mix" | "vocals" | "instrumental";
export type NotaKey =
  | "oneFour"
  | "threeTwo"
  | "zeroZero"
  | "one"
  | "two"
  | "three"
  | "four";

export type NotaAction =
  | "power"
  | "record"
  | "prev"
  | "play"
  | "next"
  | "stop"
  | "pause"
  | "speed9"
  | "speed19"
  | "noise"
  | "counterReset"
  | `key:${NotaKey}`;

/** Порядок и назначение регуляторов совпадает с NOTA_KNOBS в Rust. */
export const KNOB_TARGETS = [
  { kind: "record", channel: 0 },
  { kind: "record", channel: 1 },
  { kind: "play", channel: 0 },
  { kind: "play", channel: 1 },
  { kind: "noise" },
] as const;

export interface NotaStatus {
  powerOn: boolean;
  record: boolean;
  transport: Transport;
  paused: boolean;
  speed19: boolean;
  noise: boolean;
  stem: NotaStem;
}

export interface NotaPress {
  /** Щёлкнуть pressed.mp3. */
  pressed: boolean;
  /** Щёлкнуть stop.mp3. */
  stop: boolean;
  /** Щёлкнуть on_powered_btn.mp3. */
  onPowered: boolean;
  /** Щёлкнуть off_powered_btn.mp3. */
  offPowered: boolean;
  status: NotaStatus;
  changed: boolean;
}

const EMPTY_PRESS: NotaPress = {
  pressed: false,
  stop: false,
  onPowered: false,
  offPowered: false,
  status: {
    powerOn: false,
    record: false,
    transport: "none",
    paused: false,
    speed19: true,
    noise: false,
    stem: "mix",
  },
  changed: false,
};

export class NotaState {
  angleLeft = 0;
  angleRight = 0;
  spinLeft = 0;
  spinRight = 0;
  wobbleLeft = 0;
  wobbleRight = 0;
  wobbleTime = NOTA_WOBBLE_PERIOD;
  playLevels: [number, number] = [1, 1];
  recordLevels: [number, number] = [1, 1];
  noiseOn = false;
  noiseLevel = 1;
  /** Заправлена ли лента: в плейлисте есть хотя бы один трек. */
  hasTracks = true;
  powerOn = false;
  speed19 = true;
  recording = false;
  transport: Transport = "none";
  paused = false;
  stem: NotaStem = "mix";
  counter = 0;

  status(): NotaStatus {
    return {
      powerOn: this.powerOn,
      record: this.recording,
      transport: this.transport,
      paused: this.paused,
      speed19: this.speed19,
      noise: this.noiseOn,
      stem: this.stem,
    };
  }

  knobLevel(index: number): number {
    return knobTarget(index).level(this);
  }

  setKnobLevel(index: number, level: number): void {
    knobTarget(index).set(this, level);
  }
}

function knobTarget(index: number) {
  const target = KNOB_TARGETS[index];
  if (!target) {
    return {
      level: () => 0,
      set: () => undefined,
    };
  }
  if (target.kind === "record") {
    const channel = target.channel;
    return {
      level: (state: NotaState) => state.recordLevels[channel],
      set: (state: NotaState, level: number) => {
        state.recordLevels[channel] = clamp01(level);
      },
    };
  }
  if (target.kind === "play") {
    const channel = target.channel;
    return {
      level: (state: NotaState) => state.playLevels[channel],
      set: (state: NotaState, level: number) => {
        state.playLevels[channel] = clamp01(level);
      },
    };
  }
  return {
    level: (state: NotaState) => state.noiseLevel,
    set: (state: NotaState, level: number) => {
      state.noiseLevel = clamp01(level);
    },
  };
}

function clamp01(value: number): number {
  return Math.min(1, Math.max(0, value));
}

function sameStatus(a: NotaStatus, b: NotaStatus): boolean {
  return (
    a.powerOn === b.powerOn &&
    a.record === b.record &&
    a.transport === b.transport &&
    a.paused === b.paused &&
    a.speed19 === b.speed19 &&
    a.noise === b.noise &&
    a.stem === b.stem
  );
}

/** Механическая логика клавиш: щелчки и защёлки независимо от питания. */
export function notaApply(state: NotaState, action: NotaAction): NotaPress {
  const before = state.status();
  const press: NotaPress = { ...EMPTY_PRESS, status: before };

  if (action === "power") {
    state.powerOn = !state.powerOn;
    if (state.powerOn) {
      press.onPowered = true;
    } else {
      // Обесточенный магнитофон не может продолжать запись: защёлка REC
      // снимается вместе с питанием.
      state.recording = false;
      press.offPowered = true;
    }
  } else if (action === "record") {
    // Запись возможна только под питанием и только со свободной защёлки:
    // повторное нажатие или нажатие на обесточенном приборе ничего не меняет
    // и не щёлкает.
    if (state.powerOn && !state.recording) {
      state.recording = true;
      press.pressed = true;
    }
  } else if (action === "prev" || action === "play" || action === "next") {
    const next: Transport =
      action === "prev" ? "prev" : action === "play" ? "play" : "next";
    // Play снимает паузу: иначе клавиша защёлкивается, а лента стоит.
    if (action === "play") {
      state.paused = false;
    }
    if (state.transport !== next) {
      if (state.transport === "none") {
        press.pressed = true;
      } else {
        press.stop = true;
      }
      state.transport = next;
    }
  } else if (action === "stop") {
    const engaged = state.recording || state.transport !== "none";
    if (engaged) {
      press.stop = true;
    } else {
      press.onPowered = true;
    }
    state.recording = false;
    state.transport = "none";
  } else if (action === "pause") {
    state.paused = !state.paused;
    press.pressed = true;
  } else if (action === "speed9" || action === "speed19") {
    const nineteen = action === "speed19";
    if (state.speed19 !== nineteen) {
      state.speed19 = nineteen;
      press.stop = true;
      press.pressed = true;
    }
  } else if (action === "key:oneFour") {
    // «1-4» и «3-2» — взаимоисключающие защёлки выбора дорожки: нажатие
    // активной клавиши отжимает её (возврат к миксу), нажатие другой
    // перещёлкивает на неё. «00» и остальные клавиши — только щелчок.
    state.stem = state.stem === "vocals" ? "mix" : "vocals";
    press.onPowered = true;
  } else if (action === "key:threeTwo") {
    state.stem = state.stem === "instrumental" ? "mix" : "instrumental";
    press.onPowered = true;
  } else if (action.startsWith("key:")) {
    // Маленькие клавиши — чистая механика.
    press.onPowered = true;
  } else if (action === "counterReset") {
    state.counter = 0;
    press.onPowered = true;
  } else if (action === "noise") {
    state.noiseOn = !state.noiseOn;
    if (state.noiseOn) {
      press.onPowered = true;
    } else {
      press.offPowered = true;
    }
  }

  press.status = state.status();
  press.changed = !sameStatus(press.status, before);
  return press;
}

/** Заправлена ли лента: в плейлисте есть трек или идёт запись.
 * REC сам заправляет ленту, поэтому катушки появляются сразу по нажатию
 * «ЗАПИСЬ», даже на пустом плейлисте. */
export function notaHasTape(state: NotaState): boolean {
  return state.hasTracks || state.recording;
}

/**
 * Вращение катушек по защёлке транспорта.
 *
 * Положительный угол — по часовой стрелке; прямой ход идёт в минус, поэтому
 * принимающая катушка крутится быстрее подающей. В режиме записи лента
 * всегда идёт вперёд с выбранной скоростью (REC сам запускает механизм).
 * Возвращает `true`, пока механизм двигается и кадр нужно перерисовать.
 */
export function notaAdvanceReels(state: NotaState, dtSecs: number): boolean {
  if (!state.powerOn) {
    state.spinLeft = 0;
    state.spinRight = 0;
    state.wobbleTime = NOTA_WOBBLE_PERIOD;
    return false;
  }
  const base = state.speed19 ? NOTA_REEL_SPEED_19 : NOTA_REEL_SPEED_9;
  // REC — это тоже рабочий ход ленты: на магнитофоне защёлка записи сама
  // запускает механизм и тянет ленту вперёд с выбранной скоростью, даже
  // если транспорт до этого стоял. Пауза запись не останавливает, а
  // перемотка поверх записи не запускается — поэтому в REC всегда Play.
  const transport = state.recording ? "play" : state.transport;
  const paused = state.recording ? false : state.paused;
  const hasTape = notaHasTape(state);
  let spin: [number, number] | null;
  switch (transport) {
    case "play":
      if (paused) {
        spin = null;
      } else {
        spin = hasTape ? [-base * 0.5, -base * 2.0] : [0, -base * 2.0];
      }
      break;
    case "next":
      spin = hasTape ? [-base * 0.5, -base * 2.0] : [0, -base * 2.0];
      break;
    case "prev":
      spin = hasTape ? [base, base * 0.5] : [base * 2.0, 0];
      break;
    default:
      spin = null;
  }
  if (!spin) {
    return notaSettleReels(state, dtSecs);
  }
  const wind = transport === "play" ? 1 : NOTA_WIND_FACTOR;
  const left = spin[0] * wind;
  const right = spin[1] * wind;

  // Мотор снова держит ленту: недокрученный кивок обрывается.
  state.wobbleLeft = 0;
  state.wobbleRight = 0;
  state.wobbleTime = NOTA_WOBBLE_PERIOD;
  state.spinLeft = left;
  state.spinRight = right;
  state.angleLeft = (state.angleLeft + dtSecs * left) % TAU;
  state.angleRight = (state.angleRight + dtSecs * right) % TAU;
  if (hasTape) {
    const delta = -(dtSecs * right) / TAU;
    state.counter = (state.counter + delta) % NOTA_COUNTER_MODULUS;
    if (state.counter < 0) {
      state.counter += NOTA_COUNTER_MODULUS;
    }
  }
  return true;
}

/** Доигрывает инерционный кивок катушек после остановки. */
export function notaSettleReels(state: NotaState, dtSecs: number): boolean {
  if (state.wobbleTime >= NOTA_WOBBLE_PERIOD) {
    if (state.spinLeft === 0 && state.spinRight === 0) {
      return false;
    }
    state.wobbleLeft =
      -Math.sign(state.spinLeft) * notaWobbleAmplitude(state.spinLeft);
    state.wobbleRight =
      -Math.sign(state.spinRight) * notaWobbleAmplitude(state.spinRight);
    state.spinLeft = 0;
    state.spinRight = 0;
    state.wobbleTime = 0;
  }
  const from = state.wobbleTime;
  const to = from + dtSecs;
  const dLeft = notaWobbleOffset(state.wobbleLeft, from, to);
  const dRight = notaWobbleOffset(state.wobbleRight, from, to);
  state.angleLeft = (state.angleLeft + dLeft) % TAU;
  state.angleRight = (state.angleRight + dRight) % TAU;
  state.wobbleTime = to;
  return true;
}

export function notaWobbleAmplitude(velocity: number): number {
  return Math.min(
    NOTA_WOBBLE_MAX,
    Math.max(NOTA_WOBBLE_MIN, Math.abs(velocity) * NOTA_WOBBLE_GAIN),
  );
}

/** Приращение кивка за отрезок `from..to` (затухающая синусоида). */
export function notaWobbleOffset(
  amplitude: number,
  from: number,
  to: number,
): number {
  if (amplitude === 0) {
    return 0;
  }
  const at = (t: number) => {
    const clamped = Math.min(NOTA_WOBBLE_PERIOD, Math.max(0, t));
    return (
      amplitude *
      Math.sin((TAU * clamped) / NOTA_WOBBLE_PERIOD) *
      Math.exp(-clamped / NOTA_WOBBLE_DECAY)
    );
  };
  return at(to) - at(from);
}

/** Поднят ли механизм верхней панели (защёлка Play или REC, а не питание). */
export function notaMechanismLifted(state: NotaState): boolean {
  return state.recording || state.transport === "play";
}

/** Спрайт верхней панели по питанию и защёлке Play. */
export function notaPanelSprite(
  powerOn: boolean,
  mechanism: boolean,
):
  | "nota_on_effect"
  | "nota_on_effect_mechanism"
  | "nota_on_mechanism"
  | null {
  if (powerOn && mechanism) return "nota_on_effect_mechanism";
  if (powerOn) return "nota_on_effect";
  if (mechanism) return "nota_on_mechanism";
  return null;
}

/** Двигается ли механика прямо сейчас (мотор или инерционный кивок). */
export function notaMechanismMoving(state: NotaState): boolean {
  if (!state.powerOn) {
    return false;
  }
  if (state.recording) {
    return true;
  }
  const spinning =
    state.transport === "play"
      ? !state.paused
      : state.transport === "prev" || state.transport === "next";
  return spinning || state.wobbleTime < NOTA_WOBBLE_PERIOD;
}

/** Смещение ленты счётчика по Y для непрерывного положения (в цифрах). */
export function notaCounterOffset(position: number): number {
  const wrapped = ((position % 10) + 10) % 10;
  const digit = Math.floor(wrapped);
  const fraction = wrapped - digit;
  const from = NOTA_COUNTER_DIGIT_Y[digit] ?? 0;
  const to =
    digit + 1 < NOTA_COUNTER_DIGIT_Y.length
      ? NOTA_COUNTER_DIGIT_Y[digit + 1]
      : NOTA_COUNTER_DIGIT_Y[0] + NOTA_COUNTER_LOOP;
  const anchor = from + (to - from) * fraction;
  return -(anchor - NOTA_COUNTER_DIGIT_Y[0]);
}

/** Цифры счётчика: `[сотни, десятки, единицы]`. */
export function notaCounterDigits(counter: number): [number, number, number] {
  const value = Math.floor(
    ((counter % NOTA_COUNTER_MODULUS) + NOTA_COUNTER_MODULUS) %
      NOTA_COUNTER_MODULUS,
  );
  return [Math.floor(value / 100), Math.floor((value / 10) % 10), value % 10];
}

/** Угол поворота спрайта регулятора для уровня 0..1. */
export function notaKnobAngle(level: number): number {
  return clamp01(level) * NOTA_KNOB_SWEEP;
}

/** Уровень после перетаскивания: `dy` — смещение вверх в design-единицах. */
export function notaKnobDragLevel(startLevel: number, dy: number): number {
  return clamp01(startLevel + dy / NOTA_KNOB_DRAG_SPAN);
}

/** Положение стрелки VU (0..1) по пиковому уровню канала. */
export function vuLevel(peak: number): number {
  if (peak <= 1e-5) {
    return 0;
  }
  const db = 20 * Math.log10(peak);
  return clamp01((db - VU_DB_FLOOR) / (VU_DB_CEIL - VU_DB_FLOOR));
}

export const VU_DB_FLOOR = -45;
export const VU_DB_CEIL = 3;

/** Сглаживание стрелки: быстрая атака, быстрое падение (как в wp-ui). */
export function smoothVu(previous: number, raw: number): number {
  const value = clamp01(raw);
  return value >= previous
    ? previous * (1 - VU_ATTACK) + value * VU_ATTACK
    : previous * VU_RELEASE + value * (1 - VU_RELEASE);
}

/**
 * То же, но независимо от частоты кадров: константы wp-ui — на тик
 * перерисовки (~60 Гц), а ProMotion даёт 120 Гц, и без нормировки стрелка
 * падает вдвое быстрее, чем в Windows, и выглядит дёрганой.
 */
export function smoothVuDt(previous: number, raw: number, dt: number): number {
  const scale = Math.min(4, Math.max(0.25, dt * 60));
  const value = clamp01(raw);
  const attack = 1 - (1 - VU_ATTACK) ** scale;
  const release = VU_RELEASE ** scale;
  return value >= previous
    ? previous * (1 - attack) + value * attack
    : previous * release + value * (1 - release);
}
