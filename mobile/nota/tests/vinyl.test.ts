//! Проверки механики «винила» для «Ноты-203».
//!
//! Прямой перенос сценариев `crates/wp-ui/src/vinyl.rs` и
//! `advance_vinyl` из `crates/wp-ui/src/renderer/vinyl.rs`: те же числа, те
//! же границы. Если Rust-версия и веб-«винил» разойдутся, эти тесты поймают
//! расхождение до установки на телефон.
//!
//! Исключение — flutter мотора: он намеренно есть только в веб-«виниле»
//! (в Windows метки «бегут в разнобой» за счёт дрожащего `dt` таймера),
//! поэтому его проверки здесь, а не в Rust-тестах.

import { describe, expect, it } from "vitest";
import layout from "../src/generated/vinyl-layout.json";
import djLayout from "../src/generated/vinyl-dj-layout.json";
import { TAU } from "../src/nota";
import {
  VINYL_DISK_SPEED,
  VINYL_DJ_SCRATCH_R_INNER,
  VINYL_DJ_SCRATCH_R_OUTER,
  VINYL_FIXATOR_OPEN_DELAY,
  VINYL_HOLD_DELAY_MS,
  VINYL_PREV_RESTART_SECS,
  VINYL_SCRATCH_R_INNER,
  VINYL_SCRATCH_R_OUTER,
  VINYL_SCRATCH_RATE_MAX,
  VINYL_SEEK_HOLD_REPEAT_MS,
  VINYL_SEEK_HOLD_STEP_SECS,
  VINYL_SEEK_SPEED_FACTOR,
  VINYL_SEEK_TIMELINE_SPEED,
  VINYL_SPIN_DOWN_RATE,
  VINYL_SPIN_EPS,
  VINYL_SPIN_UP_RATE,
  VINYL_TONEARM_ON_ANGLE,
  VINYL_VOLUME_THUMB,
  VinylDjMechanics,
  VinylMechanics,
  vinylButtonLit,
  vinylDjRateStep,
  vinylPitchAngle,
  vinylPitchDragLevel,
  vinylPitchFactor,
  vinylPrevTarget,
  vinylScratchAngle,
  vinylScratchHit,
  vinylScratchRateStep,
  vinylSpinStep,
  vinylTargetSpeed,
  vinylVolumeLevel,
  vinylVolumeThumbRect,
} from "../src/vinyl";

describe("строуб (регулировка темпа)", () => {
  it("нейтраль — норма, края — ±8 %", () => {
    expect(vinylPitchFactor(0.5)).toBeCloseTo(1.0, 10);
    expect(vinylPitchFactor(0)).toBeCloseTo(0.92, 10);
    expect(vinylPitchFactor(1)).toBeCloseTo(1.08, 10);
  });

  it("уровень зажат в 0..1", () => {
    expect(vinylPitchFactor(-3)).toBeCloseTo(0.92, 10);
    expect(vinylPitchFactor(7)).toBeCloseTo(1.08, 10);
  });

  it("угол ручки: нейтраль — 0, крайние — ±половина хода", () => {
    expect(vinylPitchAngle(0.5)).toBeCloseTo(0, 10);
    expect(vinylPitchAngle(0)).toBeCloseTo(-(240 * Math.PI) / 360, 10);
    expect(vinylPitchAngle(1)).toBeCloseTo((240 * Math.PI) / 360, 10);
  });

  it("перетаскивание: полный ход — 400 design-единиц", () => {
    expect(vinylPitchDragLevel(0.5, 200)).toBeCloseTo(1.0, 10);
    expect(vinylPitchDragLevel(0.5, -200)).toBeCloseTo(0.0, 10);
    expect(vinylPitchDragLevel(0.6, 1000)).toBeCloseTo(1.0, 10);
    expect(vinylPitchDragLevel(0.4, -1000)).toBeCloseTo(0.0, 10);
  });
});

describe("громкость", () => {
  it("уровень: верх шкалы — 1, низ — 0", () => {
    expect(vinylVolumeLevel(1200)).toBeCloseTo(1.0, 10);
    expect(vinylVolumeLevel(1635)).toBeCloseTo(0.0, 10);
    expect(vinylVolumeLevel(900)).toBeCloseTo(1.0, 10);
    expect(vinylVolumeLevel(2000)).toBeCloseTo(0.0, 10);
  });

  it("бегунок едет по шкале и держит свой размер", () => {
    const top = vinylVolumeThumbRect(1);
    const bottom = vinylVolumeThumbRect(0);
    const mid = vinylVolumeThumbRect(0.5);
    // Верхний край бегунка на максимуме — верх утопленной панели шкалы.
    expect(top[1]).toBeCloseTo(1200 - VINYL_VOLUME_THUMB[3] * 0.5, 10);
    expect(top[1]).toBeCloseTo(1145, 10);
    expect(bottom[1]).toBeCloseTo(1635 - VINYL_VOLUME_THUMB[3] * 0.5, 10);
    expect(mid[1]).toBeCloseTo((top[1] + bottom[1]) * 0.5, 10);
    expect(mid[2]).toBe(VINYL_VOLUME_THUMB[2]);
    expect(mid[3]).toBe(VINYL_VOLUME_THUMB[3]);
  });
});

describe("скорость пластинки", () => {
  it("мотор крутит до 33⅓, перемотка — до 10×, питание — закон", () => {
    expect(vinylTargetSpeed(true, 0, true)).toBeCloseTo(VINYL_DISK_SPEED, 10);
    expect(vinylTargetSpeed(true, 1, true)).toBeCloseTo(
      VINYL_DISK_SPEED * VINYL_SEEK_SPEED_FACTOR,
      10,
    );
    expect(vinylTargetSpeed(true, -1, true)).toBeCloseTo(
      -VINYL_DISK_SPEED * VINYL_SEEK_SPEED_FACTOR,
      10,
    );
    expect(vinylTargetSpeed(false, 0, true)).toBe(0);
    expect(vinylTargetSpeed(true, 1, false)).toBe(0);
  });

  it("выбег: мотор выключен — скорость гаснет и обнуляется", () => {
    let spin = VINYL_DISK_SPEED;
    for (let i = 0; i < 600; i += 1) {
      spin = vinylSpinStep(spin, 0, VINYL_SPIN_DOWN_RATE, false, 1 / 60);
    }
    expect(spin).toBe(0);
  });

  it("разгон: мотор включён — скорость выходит на цель", () => {
    let spin = 0;
    for (let i = 0; i < 120; i += 1) {
      spin = vinylSpinStep(spin, VINYL_DISK_SPEED, VINYL_SPIN_UP_RATE, true, 1 / 60);
    }
    expect(spin).toBeGreaterThan(VINYL_DISK_SPEED * 0.99);
  });
});

describe("механика VinylMechanics", () => {
  it("тонарм: играет — на пластинке, пауза и стОп — на штатном месте", () => {
    const mech = new VinylMechanics();
    mech.powerOn = true;
    expect(mech.armTarget("playing")).toBeCloseTo(VINYL_TONEARM_ON_ANGLE, 10);
    expect(mech.armTarget("paused")).toBe(0);
    expect(mech.armTarget("stopped")).toBe(0);
    mech.powerOn = false;
    expect(mech.armTarget("playing")).toBe(0);
  });

  it("мотор: играет и пауза крутят диск, запрошенный запуск — заранее", () => {
    const mech = new VinylMechanics();
    expect(mech.motorRunning("playing")).toBe(false);
    mech.powerOn = true;
    expect(mech.motorRunning("playing")).toBe(true);
    expect(mech.motorRunning("paused")).toBe(true);
    expect(mech.motorRunning("stopped")).toBe(false);
    mech.cue();
    expect(mech.motorRunning("stopped")).toBe(true);
    expect(mech.armTarget("stopped")).toBeCloseTo(VINYL_TONEARM_ON_ANGLE, 10);
  });

  it("advance: пластинка крутится, тонарм едет к цели", () => {
    const mech = new VinylMechanics();
    mech.powerOn = true;
    mech.cue();
    let moved = false;
    for (let i = 0; i < 240; i += 1) {
      moved = mech.advance(1 / 60, "stopped") || moved;
    }
    expect(moved).toBe(true);
    expect(mech.angle).toBeGreaterThan(0);
    expect(mech.spin).toBeGreaterThan(VINYL_DISK_SPEED * 0.9);
    expect(mech.tonearmOnRecord()).toBe(true);
  });

  it("защёлка открывается до хода тонарма и закрывается после возврата", () => {
    const mech = new VinylMechanics();
    mech.powerOn = true;
    mech.cue();
    // Инициация движения: сначала открывается защёлка, рука ещё на месте.
    mech.advance(0.05, "stopped");
    expect(mech.fixatorOpen).toBe(true);
    expect(mech.armAngle).toBe(0);
    // Пауза после открытия: тонарм всё ещё не движется.
    mech.advance(VINYL_FIXATOR_OPEN_DELAY - 0.05, "stopped");
    expect(mech.armAngle).toBe(0);
    // После паузы тонарм трогается, защёлка остаётся открытой.
    mech.advance(0.1, "stopped");
    expect(mech.armAngle).toBeGreaterThan(0);
    expect(mech.fixatorOpen).toBe(true);
    for (let i = 0; i < 240 && !mech.tonearmOnRecord(); i += 1) {
      mech.advance(1 / 60, "stopped");
    }
    expect(mech.tonearmOnRecord()).toBe(true);
    expect(mech.fixatorOpen).toBe(true);

    // Обратный путь: сначала рука идёт домой, защёлка ещё открыта.
    mech.cancelCue();
    mech.advance(1 / 60, "stopped");
    expect(mech.armAngle).toBeGreaterThan(0);
    expect(mech.fixatorOpen).toBe(true);
    // Защёлка закрывается только после возврата на штатное место.
    for (let i = 0; i < 600 && mech.armAngle > 0; i += 1) {
      mech.advance(1 / 60, "stopped");
      if (mech.armAngle > 0) {
        expect(mech.fixatorOpen).toBe(true);
      }
    }
    expect(mech.armAngle).toBe(0);
    expect(mech.fixatorOpen).toBe(false);
  });

  it("запрошенный запуск снимается отменой", () => {
    const mech = new VinylMechanics();
    expect(mech.cue()).toBe(true);
    expect(mech.cue()).toBe(false);
    expect(mech.cancelCue()).toBe(true);
    expect(mech.cancelCue()).toBe(false);
  });

  it("перемотка назад: угол остаётся в [0, TAU)", () => {
    const mech = new VinylMechanics();
    mech.powerOn = true;
    mech.setSeek(-1);
    for (let i = 0; i < 600; i += 1) {
      mech.advance(1 / 60, "stopped");
      expect(mech.angle).toBeGreaterThanOrEqual(0);
      expect(mech.angle).toBeLessThan(TAU);
    }
  });

  it("flutter мотора: шаги угла плавают, но пластинка всё равно крутится вперёд", () => {
    // Модуляция живёт только в шаге угла: сам `spin` не меняется, и под
    // мотором скорость шага «плавает» на доли процента — метки как под
    // стробоскопом медленно плывут вперёд-назад.
    const mech = new VinylMechanics();
    mech.powerOn = true;
    mech.snap("playing");
    const dt = 1 / 60;
    let previous = mech.angle;
    let minDelta = Infinity;
    let maxDelta = -Infinity;
    for (let i = 0; i < 600; i += 1) {
      mech.advance(dt, "playing");
      const delta = (mech.angle - previous + TAU) % TAU;
      previous = mech.angle;
      // Глубина модуляции мала: шаг угла всегда положителен, назад диск
      // не идёт и не встаёт.
      expect(delta).toBeGreaterThan(0);
      minDelta = Math.min(minDelta, delta);
      maxDelta = Math.max(maxDelta, delta);
    }
    // Суммарная глубина < 1 %: разброс шагов заметен, но небольшой.
    expect(maxDelta / minDelta).toBeGreaterThan(1.005);
    expect(maxDelta / minDelta).toBeLessThan(1.02);
    // Механическая скорость не тронута: мотор всё ещё крутит ровно 33⅓.
    expect(mech.spin).toBeCloseTo(VINYL_DISK_SPEED, 6);
  });

  it("flutter воспроизводим с тем же сидом и расходится с другим", () => {
    const a = new VinylMechanics();
    const b = new VinylMechanics();
    const c = new VinylMechanics(0xc0ffee);
    a.powerOn = true;
    b.powerOn = true;
    c.powerOn = true;
    a.snap("playing");
    b.snap("playing");
    c.snap("playing");
    const dt = 1 / 60;
    for (let i = 0; i < 900; i += 1) {
      a.advance(dt, "playing");
      b.advance(dt, "playing");
      c.advance(dt, "playing");
    }
    // Один сид — одна траектория покадрово: тесты и два экземпляра
    // механики воспроизводимы.
    expect(a.angle).toBe(b.angle);
    // Другой сид — метки бегут иначе: движение живёт от генератора, а не
    // от периодического маятника.
    expect(a.angle).not.toBe(c.angle);
    expect(Math.abs(a.angle - c.angle)).toBeGreaterThan(1e-4);
  });

  it("шаг flutter не выходит за глубину суммарной модуляции", () => {
    // Суммарная глубина (стохастическая 0,5 % + мерцание сети 0,08 %) не
    // превышает 0,6 %: шаг всегда в коридоре [0,994, 1,006] от чистого
    // spin и всегда положителен — монотонность вращения сохраняется.
    const mech = new VinylMechanics();
    mech.powerOn = true;
    mech.snap("playing");
    const dt = 1 / 60;
    const nominal = dt * VINYL_DISK_SPEED;
    let previous = mech.angle;
    for (let i = 0; i < 7200; i += 1) {
      mech.advance(dt, "playing");
      const delta = (mech.angle - previous + TAU) % TAU;
      previous = mech.angle;
      expect(delta).toBeGreaterThan(0);
      expect(delta / nominal).toBeGreaterThanOrEqual(1 - 0.006);
      expect(delta / nominal).toBeLessThanOrEqual(1 + 0.006);
    }
  });

  it("на выбеге flutter нет: диск замедляется ровным затуханием", () => {
    // Мотор не работает — модуляции быть не должно: шаги угла строго
    // убывают (экспоненциальное затухание), без «плавания».
    const mech = new VinylMechanics();
    mech.powerOn = true;
    mech.snap("playing");
    mech.powerOn = false;
    const dt = 1 / 60;
    let previous = mech.angle;
    let firstDelta = 0;
    for (let i = 0; i < 120; i += 1) {
      mech.advance(dt, "stopped");
      const delta = (mech.angle - previous + TAU) % TAU;
      previous = mech.angle;
      if (i === 0) {
        firstDelta = delta;
      }
      expect(delta).toBeLessThanOrEqual(firstDelta + 1e-12);
    }
  });

  it("snap: вход в окно ставит тонарм и диск на место", () => {
    const mech = new VinylMechanics();
    mech.powerOn = true;
    mech.snap("playing");
    expect(mech.armAngle).toBeCloseTo(VINYL_TONEARM_ON_ANGLE, 10);
    expect(mech.fixatorOpen).toBe(true);
    expect(mech.spin).toBeCloseTo(VINYL_DISK_SPEED, 10);
    mech.snap("stopped");
    expect(mech.armAngle).toBe(0);
    expect(mech.fixatorOpen).toBe(false);
  });

  it("пауза: диск продолжает крутиться (опорный маховик)", () => {
    const mech = new VinylMechanics();
    mech.powerOn = true;
    mech.snap("playing");
    mech.advance(0.5, "paused");
    expect(mech.spin).toBeGreaterThan(0);
  });
});

describe("удержание NEXT/PREV и Prev на «виниле»", () => {
  it("короткое нажатие отличается от удержания паузой 320 мс", () => {
    // Как HOLD_DELAY в wp-app: короче — соседний трек, дольше — перемотка.
    expect(VINYL_HOLD_DELAY_MS).toBe(320);
  });

  it("перемотка удержанием идёт 10 секунд ленты за секунду", () => {
    // SEEK_HOLD_STEP_SECS / SEEK_HOLD_REPEAT в wp-app: 1 с каждые 100 мс.
    expect(VINYL_SEEK_HOLD_REPEAT_MS).toBe(100);
    expect(VINYL_SEEK_HOLD_STEP_SECS).toBe(1.0);
    expect(VINYL_SEEK_TIMELINE_SPEED).toBeCloseTo(10.0, 10);
  });

  it("диск на перемотке крутится в 10× быстрее — вместе с лентой", () => {
    expect(VINYL_SEEK_SPEED_FACTOR).toBeCloseTo(VINYL_SEEK_TIMELINE_SPEED, 10);
  });

  it("Prev: дольше трёх секунд — заново, короче — предыдущий", () => {
    // `previous_track` в playback.rs: `position_secs() > 3.0`.
    expect(VINYL_PREV_RESTART_SECS).toBe(3.0);
    expect(vinylPrevTarget(0)).toBe("previous");
    expect(vinylPrevTarget(3.0)).toBe("previous");
    expect(vinylPrevTarget(3.01)).toBe("restart");
    expect(vinylPrevTarget(180)).toBe("restart");
  });
});

describe("раскладка vinyl-layout.json", () => {
  it("полотно 2338×1940 и пять кнопок", () => {
    expect(layout.design).toEqual([2338, 1940]);
    expect(layout.buttons).toHaveLength(5);
    const actions = layout.buttons.map((button) => button.action);
    expect(actions).toEqual(["power", "prev", "play", "next", "stop"]);
  });

  it("оси вращения: шпиндель, тонарм и строуб", () => {
    expect(layout.pivots.disk).toEqual([953, 937.5]);
    expect(layout.pivots.tonarm[0]).toBeGreaterThan(1800);
    expect(layout.pivots.strobe).toEqual([174, 1472]);
  });

  it("все спрайты раскладки есть в public/sprites", async () => {
    const { existsSync } = await import("node:fs");
    const { join } = await import("node:path");
    for (const [name, geometry] of Object.entries(layout.sprites)) {
      const file = join(
        __dirname,
        "..",
        "public",
        geometry.src.replace("./", ""),
      );
      expect(existsSync(file), `нет спрайта ${name}`).toBe(true);
    }
  });

  it("шкала громкости в раскладке совпадает с константами", () => {
    expect(layout.volumeTrack).toEqual({ top: 1200.0, bottom: 1635.0 });
  });
});

describe("лампочки подсветки кнопок (button_lit в pointer.rs)", () => {
  const on = { powerOn: true, playing: true };
  const off = { powerOn: false, playing: false };

  it("на выключенном приборе индикация не горит", () => {
    // Раньше лампа питания горела всегда, и выключенный «винил» выглядел
    // включённым.
    expect(vinylButtonLit("power", off)).toBe(false);
    expect(vinylButtonLit("play", off)).toBe(false);
    expect(vinylButtonLit("prev", off)).toBe(false);
    expect(vinylButtonLit("next", off)).toBe(false);
    expect(vinylButtonLit("stop", off)).toBe(false);
  });

  it("под пальцем кнопка питания светится и на выключенном приборе", () => {
    expect(vinylButtonLit("power", off, true)).toBe(true);
    // Остальные кнопки обесточены даже при нажатии.
    expect(vinylButtonLit("play", off, true)).toBe(false);
  });

  it("на включённом приборе горит питание и идущее воспроизведение", () => {
    expect(vinylButtonLit("power", on)).toBe(true);
    expect(vinylButtonLit("play", on)).toBe(true);
    // Prev/Next/Stop — только отклик на нажатие, своих состояний у них нет.
    expect(vinylButtonLit("prev", on)).toBe(false);
    expect(vinylButtonLit("stop", on)).toBe(false);
  });

  it("пауза гасит лампу PLAY, но питание остаётся", () => {
    const paused = { powerOn: true, playing: false };
    expect(vinylButtonLit("play", paused)).toBe(false);
    expect(vinylButtonLit("power", paused)).toBe(true);
    // Любая нажатая кнопка на включённом приборе загорается.
    expect(vinylButtonLit("stop", paused, true)).toBe(true);
  });
});

describe("скретч «винила» («диджейский» режим)", () => {
  const pivot = layout.pivots.disk as [number, number];

  it("кольцо бороздок накрывает чёрную область, но не этикетку", () => {
    // Паритет: vinyl_scratch_zone_covers_the_grooves_but_not_the_label в
    // crates/wp-ui/src/tests/vinyl.rs.
    const mid = (VINYL_SCRATCH_R_INNER + VINYL_SCRATCH_R_OUTER) * 0.5;
    for (const offset of [
      [mid, 0],
      [-mid, 0],
      [0, mid],
      [0, -mid],
    ]) {
      expect(
        vinylScratchHit([pivot[0] + offset[0], pivot[1] + offset[1]], pivot),
        `точка ${offset} в бороздках, но зона её не видит`,
      ).toBe(true);
    }
    // Границы включительно: точка на кромке этикетки и на краю диска — ещё
    // бороздки.
    expect(
      vinylScratchHit([pivot[0] + VINYL_SCRATCH_R_INNER, pivot[1]], pivot),
    ).toBe(true);
    expect(
      vinylScratchHit([pivot[0] + VINYL_SCRATCH_R_OUTER, pivot[1]], pivot),
    ).toBe(true);
    // Этикетка — не бороздки: палец по ней пластинку не хватает.
    expect(vinylScratchHit(pivot, pivot)).toBe(false);
    expect(vinylScratchHit([pivot[0] + 100, pivot[1]], pivot)).toBe(false);
    // За пределами диска зоны нет.
    expect(
      vinylScratchHit([pivot[0] + VINYL_SCRATCH_R_OUTER + 1, pivot[1]], pivot),
    ).toBe(false);
    // Кольцо внутри полотна пластинки, а внутренний радиус заведомо больше
    // кромки этикетки (≈250 px по PSD). Паритет: те же проверки в
    // Rust-тестах.
    const disk = layout.sprites.vinyl_disk;
    expect(VINYL_SCRATCH_R_OUTER).toBeLessThanOrEqual(
      Math.min(disk.w, disk.h) * 0.5,
    );
    expect(VINYL_SCRATCH_R_INNER).toBeGreaterThan(250);
  });

  it("угол руки считается от оси пластинки", () => {
    // Паритет: vinyl_scratch_angle_tracks_the_hand_around_the_axis в
    // crates/wp-ui/src/tests/vinyl.rs. Экранные координаты: y вниз — вправо
    // 0, вниз π/2, влево ±π, вверх −π/2.
    const angle = (dx: number, dy: number): number =>
      vinylScratchAngle([pivot[0] + dx, pivot[1] + dy], pivot);
    expect(angle(400, 0)).toBeCloseTo(0, 10);
    expect(angle(0, 400)).toBeCloseTo(Math.PI / 2, 10);
    expect(Math.abs(angle(-400, 0))).toBeCloseTo(Math.PI, 10);
    expect(angle(0, -400)).toBeCloseTo(-Math.PI / 2, 10);
    // Четверть оборота вокруг оси — ровно π/2: поворот руки читается без
    // разрывов.
    expect(angle(0, 400) - angle(400, 0)).toBeCloseTo(Math.PI / 2, 10);
  });

  it("рука держит угол, мотор копит скорость, после отпускания диск едет сам", () => {
    // Паритет: vinyl_scratch_begin/set/end и guard `advance_vinyl` в
    // crates/wp-ui/src/renderer/vinyl.rs.
    const mech = new VinylMechanics(1);
    mech.powerOn = true;
    mech.hasTracks = true;
    mech.snap("playing");
    expect(mech.scratchBegin()).toBe(true);
    // Повторный захват: пластинка уже в руке.
    expect(mech.scratchBegin()).toBe(false);
    expect(mech.scratchHeld).toBe(true);
    // Рука ставит угол; значение нормализуется в [0, TAU).
    expect(mech.scratchSet(0.5)).toBe(true);
    expect(mech.angle).toBeCloseTo(0.5, 10);
    mech.scratchSet(-0.25);
    expect(mech.angle).toBeCloseTo(TAU - 0.25, 10);
    // Во время скретча мотор не крутит диск: угол остаётся ручным, а маховик
    // между тем набирает скорость.
    const held = mech.angle;
    mech.advance(0.1, "playing");
    expect(mech.angle).toBe(held);
    expect(mech.spin).toBeGreaterThan(0);
    // Отпущена: мотор снова правит вращением с накопленной скорости.
    expect(mech.scratchEnd()).toBe(true);
    expect(mech.scratchEnd()).toBe(false);
    mech.advance(0.1, "playing");
    expect(mech.angle).not.toBe(held);
  });

  it("set/end без захвата — no-op", () => {
    // Паритет: vinyl_scratch_set/end в renderer/vinyl.rs возвращают false
    // без scratch_held.
    const mech = new VinylMechanics(1);
    expect(mech.scratchSet(1)).toBe(false);
    expect(mech.scratchEnd()).toBe(false);
    expect(mech.angle).toBe(0);
  });

  it("кольцо скретча не пересекается с регуляторами и кнопками", () => {
    // Кольцо вокруг шпинделя (r 254…712) не должно накрывать ручку строуба,
    // шкалу громкости и кнопки панели: управление остаётся доступным, пока
    // пластинка в руке.
    const zones = [
      layout.rects.strobeKnob,
      layout.rects.volumeZone,
      ...layout.buttons.map((button) => button.rect),
    ];
    for (const rect of zones) {
      // Ближайшая точка прямоугольника к оси: если её удаление больше
      // внешнего радиуса — зона целиком вне кольца.
      const dx = Math.max(
        rect[0] - pivot[0],
        pivot[0] - (rect[0] + rect[2]),
        0,
      );
      const dy = Math.max(
        rect[1] - pivot[1],
        pivot[1] - (rect[1] + rect[3]),
        0,
      );
      expect(
        Math.hypot(dx, dy),
        `зона ${rect} задела кольцо скретча`,
      ).toBeGreaterThan(VINYL_SCRATCH_R_OUTER);
    }
    // BBox кольца помещается в полотно пластинки: зона не выходит за спрайт.
    const disk = layout.sprites.vinyl_disk;
    expect(pivot[0] - VINYL_SCRATCH_R_OUTER).toBeGreaterThanOrEqual(disk.x);
    expect(pivot[1] - VINYL_SCRATCH_R_OUTER).toBeGreaterThanOrEqual(disk.y);
    expect(pivot[0] + VINYL_SCRATCH_R_OUTER).toBeLessThanOrEqual(
      disk.x + disk.w,
    );
    expect(pivot[1] + VINYL_SCRATCH_R_OUTER).toBeLessThanOrEqual(
      disk.y + disk.h,
    );
  });

  it("скорость руки: производная позиции, сглаживание, разворот и предел", () => {
    // Мобильное развитие (в Rust его нет): рука ведёт пластинку ровно 2× —
    // сглаженная скорость выходит на темп руки.
    let rate = 1;
    const dt = 0.016;
    for (let step = 1; step <= 30; step += 1) {
      const previous = (step - 1) * 2 * dt;
      rate = vinylScratchRateStep(rate, previous + 2 * dt, previous, dt);
    }
    expect(rate).toBeCloseTo(2, 1);
    expect(rate).toBeLessThanOrEqual(VINYL_SCRATCH_RATE_MAX);

    // Замершая рука: звук плавно останавливается и точно обнуляется.
    for (let step = 0; step < 30; step += 1) {
      rate = vinylScratchRateStep(rate, 1, 1, dt);
    }
    expect(rate).toBe(0);

    // Разворот назад меняет знак скорости.
    rate = vinylScratchRateStep(0, -0.5, 0, dt);
    expect(rate).toBeLessThan(0);

    // Мгновенный рывок упирается в предел, а не улетает за него.
    const jerk = vinylScratchRateStep(0, 100, 0, dt);
    expect(jerk).toBeGreaterThan(0);
    expect(jerk).toBeLessThanOrEqual(VINYL_SCRATCH_RATE_MAX);

    // Нулевой dt (два кадра с одной меткой) скорость не портит.
    expect(vinylScratchRateStep(1.5, 10, 0, 0)).toBe(1.5);
  });
});

describe("DJ-вертушка", () => {
  const djPivot = djLayout.pivots.disk as [number, number];

  it("раскладка DJ содержит все слои и свои радиусы скретча", () => {
    expect(djLayout.design).toEqual(layout.design);
    expect(djLayout.scratch).toEqual({
      inner: VINYL_DJ_SCRATCH_R_INNER,
      outer: VINYL_DJ_SCRATCH_R_OUTER,
    });
    expect(djLayout.buttons.map((button) => button.action)).toEqual(
      layout.buttons.map((button) => button.action),
    );
    // Кнопки и регуляторы те же, поэтому их координаты не должны разъехаться
    // с основным винилом (общий PSD-слой панели).
    expect(djLayout.rects.strobeKnob).toEqual(layout.rects.strobeKnob);
    expect(djLayout.rects.volumeZone).toEqual(layout.rects.volumeZone);
    for (const name of Object.keys(layout.sprites)) {
      if (name === "vinyl_track_title") {
        // У DJ-вертушки этикетка без площадки названия и без текста.
        expect(
          djLayout.sprites[name as keyof typeof djLayout.sprites],
        ).toBeUndefined();
        continue;
      }
      const sprite = djLayout.sprites[name as keyof typeof djLayout.sprites];
      expect(sprite, `в DJ-раскладке нет спрайта ${name}`).toBeDefined();
      expect(sprite.x).toBeGreaterThanOrEqual(0);
      expect(sprite.y).toBeGreaterThanOrEqual(0);
      expect(sprite.w).toBeGreaterThan(0);
      expect(sprite.h).toBeGreaterThan(0);
    }
    expect(djLayout.sprites.vinyl_tonarm_on).toBeDefined();
    const djRects = djLayout.rects as Record<string, unknown>;
    expect(djRects.titleText).toBeUndefined();
    expect(djRects.trackTitle).toBeUndefined();
  });

  it("кольцо скретча DJ считается по радиусам DJ-пластинки", () => {
    const hit = (dx: number): boolean =>
      vinylScratchHit(
        [djPivot[0] + dx, djPivot[1]],
        djPivot,
        VINYL_DJ_SCRATCH_R_INNER,
        VINYL_DJ_SCRATCH_R_OUTER,
      );
    expect(hit(VINYL_DJ_SCRATCH_R_INNER - 1)).toBe(false);
    expect(hit(VINYL_DJ_SCRATCH_R_INNER)).toBe(true);
    expect(hit(VINYL_DJ_SCRATCH_R_OUTER)).toBe(true);
    expect(hit(VINYL_DJ_SCRATCH_R_OUTER + 1)).toBe(false);
    // Без явных радиусов функция берёт радиусы основного винила, поэтому
    // общий радиус 251…700 для DJ должен задаваться раскладкой.
    expect(
      vinylScratchHit(
        [djPivot[0] + 701, djPivot[1]],
        djPivot,
        VINYL_DJ_SCRATCH_R_INNER,
        VINYL_DJ_SCRATCH_R_OUTER,
      ),
    ).toBe(false);
  });

  it("скорость DJ-«вжуха»: обороты диска, сглаживание, знак и предел", () => {
    const dt = 0.016;
    const oneTurn = VINYL_DISK_SPEED * dt;
    // Один оборот в секунду (штатные 33⅓ об/мин) — скорость 1×.
    let rate = 0;
    for (let step = 0; step < 60; step += 1) {
      rate = vinylDjRateStep(rate, oneTurn, dt);
    }
    expect(rate).toBeCloseTo(1, 2);
    expect(rate).toBeLessThanOrEqual(VINYL_SCRATCH_RATE_MAX);

    // Два оборота в секунду — 2×.
    let fast = 0;
    for (let step = 0; step < 60; step += 1) {
      fast = vinylDjRateStep(fast, oneTurn * 2, dt);
    }
    expect(fast).toBeCloseTo(2, 1);

    // Назад — отрицательная скорость.
    let reverse = 0;
    for (let step = 0; step < 60; step += 1) {
      reverse = vinylDjRateStep(reverse, -oneTurn, dt);
    }
    expect(reverse).toBeCloseTo(-1, 1);

    // Замершая рука: скорость плавно гаснет до нуля.
    for (let step = 0; step < 40; step += 1) {
      fast = vinylDjRateStep(fast, 0, dt);
    }
    expect(fast).toBe(0);

    // Рывок упирается в общий предел ±8×.
    const jerk = vinylDjRateStep(0, VINYL_DISK_SPEED * 100 * dt, dt);
    expect(jerk).toBeGreaterThan(0);
    expect(jerk).toBeLessThanOrEqual(VINYL_SCRATCH_RATE_MAX);
    // Нулевой/нечисловой dt не портит скорость и не даёт NaN.
    expect(vinylDjRateStep(1.5, 10, 0)).toBe(1.5);
    expect(vinylDjRateStep(1.5, 10, Number.NaN)).toBe(1.5);
  });

  it("DJ-механика: тонарм и защёлка следуют питанию мгновенно, диск ведёт рука", () => {
    const mech = new VinylDjMechanics();
    expect(mech.powerOn).toBe(false);
    expect(mech.armAngle).toBe(0);
    expect(mech.fixatorOpen).toBe(false);
    expect(mech.tonearmOnRecord()).toBe(false);

    // Питание включает тонарм и открывает защёлку без плавного хода.
    expect(mech.setPower(true)).toBe(true);
    expect(mech.powerOn).toBe(true);
    expect(mech.armAngle).toBeCloseTo(VINYL_TONEARM_ON_ANGLE, 10);
    expect(mech.fixatorOpen).toBe(true);
    expect(mech.tonearmOnRecord()).toBe(true);
    expect(mech.setPower(true)).toBe(false);
    expect(mech.advance()).toBe(false);

    // Захват и ручной угол: нормализация в [0, TAU), мотор угол не трогает.
    expect(mech.scratchBegin()).toBe(true);
    expect(mech.scratchBegin()).toBe(false);
    expect(mech.scratchSet(0.5)).toBe(true);
    expect(mech.angle).toBeCloseTo(0.5, 10);
    mech.scratchSet(-0.25);
    expect(mech.angle).toBeCloseTo(TAU - 0.25, 10);
    const held = mech.angle;
    expect(mech.advance()).toBe(false);
    expect(mech.angle).toBe(held);
    expect(mech.scratchEnd()).toBe(true);
    expect(mech.scratchEnd()).toBe(false);
    expect(mech.scratchSet(1)).toBe(false);

    // Выключение питания возвращает тонарм и закрывает защёлку сразу.
    expect(mech.setPower(false)).toBe(true);
    expect(mech.armAngle).toBe(0);
    expect(mech.fixatorOpen).toBe(false);
    expect(mech.tonearmOnRecord()).toBe(false);

    // snap() ставит позы по текущему питанию (вход в окно).
    mech.powerOn = true;
    mech.snap();
    expect(mech.armAngle).toBeCloseTo(VINYL_TONEARM_ON_ANGLE, 10);
    expect(mech.fixatorOpen).toBe(true);
    expect(mech.fixatorDelay).toBe(0);
  });
});
