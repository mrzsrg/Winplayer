//! Проверки механики «Ноты-203».
//!
//! Это прямой перенос `crates/wp-ui/src/tests/nota.rs`: те же сценарии, те же
//! числа и те же границы. Если Rust-версия и веб-дека разойдутся, эти тесты
//! поймают расхождение до установки на телефон.

import { describe, expect, it } from "vitest";
import layout from "../src/generated/nota-layout.json";
import {
  KNOB_TARGETS,
  NOTA_COUNTER_DIGIT_Y,
  NOTA_COUNTER_LOOP,
  NOTA_KNOB_DRAG_SPAN,
  NOTA_KNOB_SWEEP,
  NOTA_REEL_SPEED_19,
  NOTA_WIND_FACTOR,
  NOTA_WOBBLE_PERIOD,
  NOTA_WOBBLE_SPEEDUP,
  TAU,
  NotaState,
  notaAdvanceReels,
  notaApply,
  notaCounterDigits,
  notaCounterOffset,
  notaHasTape,
  notaKnobAngle,
  notaKnobDragLevel,
  notaMechanismLifted,
  notaMechanismMoving,
  notaPanelSprite,
  type NotaKey,
} from "../src/nota";

function near(value: number, expected: number, epsilon = 1e-6): void {
  expect(Math.abs(value - expected)).toBeLessThan(epsilon);
}

/** Приращение угла с учётом перехода через полный оборот. */
function angleDelta(from: number, to: number): number {
  const half = TAU / 2;
  return (((to - from + half) % TAU) + TAU) % TAU - half;
}

describe("регуляторы", () => {
  it("начинаются с нуля PSD и симметричны вершине дуги", () => {
    expect(notaKnobAngle(0)).toBe(0);
    near(notaKnobAngle(1), NOTA_KNOB_SWEEP);
    near(notaKnobAngle(0.5), NOTA_KNOB_SWEEP * 0.5);
    expect(notaKnobAngle(0.25)).toBeLessThan(notaKnobAngle(0.75));
    // Уровень вне диапазона не выводит метку за шкалу.
    expect(notaKnobAngle(-1)).toBe(0);
    expect(notaKnobAngle(2)).toBe(NOTA_KNOB_SWEEP);
    near((NOTA_KNOB_SWEEP * 180) / Math.PI, 262.5, 1e-3);
  });

  it("ходят вертикально и отсчитываются от уровня захвата", () => {
    near(notaKnobDragLevel(0, NOTA_KNOB_DRAG_SPAN * 0.5), 0.5);
    expect(notaKnobDragLevel(0, NOTA_KNOB_DRAG_SPAN)).toBe(1);
    expect(notaKnobDragLevel(0, -10)).toBe(0);
    near(notaKnobDragLevel(0.6, -NOTA_KNOB_DRAG_SPAN * 0.25), 0.35);
    expect(notaKnobDragLevel(0.9, 1000)).toBe(1);
  });

  it("хранят уровни по каналам, СШП отдельно", () => {
    const state = new NotaState();
    expect(state.playLevels).toEqual([1, 1]);
    // Индексы 2 и 3 — «СПРОИЗВЕДЕНИЕ» каналов I и II.
    state.setKnobLevel(2, 0.25);
    expect(state.playLevels).toEqual([0.25, 1]);
    state.setKnobLevel(3, 0.5);
    expect(state.playLevels).toEqual([0.25, 0.5]);
    // Индексы 0 и 1 — «ЗАПИСЬ»: она двигает только свои ручки.
    state.setKnobLevel(0, 0.75);
    expect(state.recordLevels).toEqual([0.75, 1]);
    expect(state.playLevels).toEqual([0.25, 0.5]);
    expect(state.knobLevel(0)).toBe(0.75);
    expect(state.knobLevel(3)).toBe(0.5);
    // Индекс 4 — глубина СШП.
    expect(state.knobLevel(4)).toBe(1);
    state.setKnobLevel(4, 0.4);
    expect(state.noiseLevel).toBe(0.4);
    expect(state.playLevels).toEqual([0.25, 0.5]);
    expect(state.recordLevels).toEqual([0.75, 1]);
    // Уровень зажат в 0..1.
    state.setKnobLevel(2, -2);
    expect(state.playLevels[0]).toBe(0);
    state.setKnobLevel(2, 5);
    expect(state.playLevels[0]).toBe(1);
    expect(KNOB_TARGETS).toHaveLength(5);
  });
});

describe("транспорт", () => {
  it("защёлкивается и переключается со звуком stop", () => {
    const state = new NotaState();

    // Свободная клавиша нажимается со звуком pressed.mp3.
    const play = notaApply(state, "play");
    expect(play.status.transport).toBe("play");
    expect(play.pressed).toBe(true);
    expect(play.stop).toBe(false);
    expect(play.changed).toBe(true);

    // Повторное нажатие активной клавиши ничего не делает и молчит.
    const again = notaApply(state, "play");
    expect(again.status.transport).toBe("play");
    expect(again.pressed).toBe(false);
    expect(again.stop).toBe(false);
    expect(again.changed).toBe(false);

    // Переключение на другую клавишу — только stop.mp3.
    const next = notaApply(state, "next");
    expect(next.status.transport).toBe("next");
    expect(next.pressed).toBe(false);
    expect(next.stop).toBe(true);
    expect(next.changed).toBe(true);

    // Stop снимает защёлку и щёлкает stop.mp3.
    const stop = notaApply(state, "stop");
    expect(stop.status.transport).toBe("none");
    expect(stop.pressed).toBe(false);
    expect(stop.stop).toBe(true);
    expect(stop.changed).toBe(true);

    // Останавливать нечего — тихий звук «маленькой клавиши».
    const idle = notaApply(state, "stop");
    expect(idle.onPowered).toBe(true);
    expect(idle.stop).toBe(false);
    expect(idle.changed).toBe(false);
  });

  it("запись независима, Stop её отпускает", () => {
    const state = new NotaState();
    state.powerOn = true;
    const record = notaApply(state, "record");
    expect(record.status.record).toBe(true);
    expect(record.pressed).toBe(true);

    // Запись не мешает транспорту и не снимается его переключением.
    const play = notaApply(state, "play");
    expect(play.status.transport).toBe("play");
    expect(play.status.record).toBe(true);

    const stop = notaApply(state, "stop");
    expect(stop.status.record).toBe(false);
    expect(stop.status.transport).toBe("none");
    expect(stop.stop).toBe(true);

    // Stop при защёлкнутой только записи — тоже занятый механизм.
    const recordOnly = new NotaState();
    recordOnly.powerOn = true;
    notaApply(recordOnly, "record");
    const release = notaApply(recordOnly, "stop");
    expect(recordOnly.recording).toBe(false);
    expect(release.stop).toBe(true);
    expect(release.onPowered).toBe(false);
    expect(release.changed).toBe(true);

    // Обесточенный магнитофон запись не запускает и молчит.
    const off = new NotaState();
    const denied = notaApply(off, "record");
    expect(off.recording).toBe(false);
    expect(denied.changed).toBe(false);
    expect(denied.pressed).toBe(false);
  });

  it("выключение питания снимает защёлку записи", () => {
    const state = new NotaState();
    state.powerOn = true;
    const record = notaApply(state, "record");
    expect(record.status.record).toBe(true);

    const off = notaApply(state, "power");
    expect(off.offPowered).toBe(true);
    expect(off.changed).toBe(true);
    expect(off.status.record).toBe(false);
    expect(state.recording).toBe(false);
  });

  it("Play снимает паузу и запускает мотор", () => {
    const state = new NotaState();
    state.powerOn = true;
    state.hasTracks = false;
    state.transport = "play";
    state.paused = true;

    // Повторный Play снимает паузу; без ленты крутится правая ось.
    const resumed = notaApply(state, "play");
    expect(state.paused).toBe(false);
    expect(resumed.changed).toBe(true);
    expect(resumed.stop).toBe(false);
    expect(notaAdvanceReels(state, 0.1)).toBe(true);
    expect(state.spinLeft).toBe(0);
    expect(state.spinRight).toBeLessThan(0);
    near(Math.abs(state.spinRight), NOTA_REEL_SPEED_19 * 2);

    // Свободный Play тоже снимает паузу, оставшуюся от прошлого трека.
    const fresh = new NotaState();
    fresh.powerOn = true;
    fresh.paused = true;
    const press = notaApply(fresh, "play");
    expect(fresh.paused).toBe(false);
    expect(fresh.transport).toBe("play");
    expect(press.pressed).toBe(true);
    expect(press.changed).toBe(true);
  });

  it("пауза не отпускает Play", () => {
    const state = new NotaState();
    notaApply(state, "play");

    const paused = notaApply(state, "pause");
    expect(paused.status.paused).toBe(true);
    expect(paused.status.transport).toBe("play");
    expect(paused.pressed).toBe(true);

    const resumed = notaApply(state, "pause");
    expect(resumed.status.paused).toBe(false);
    expect(resumed.status.transport).toBe("play");
    expect(resumed.pressed).toBe(true);
  });

  it("маленькие клавиши только щёлкают", () => {
    const state = new NotaState();
    notaApply(state, "play");
    const before = state.status();
    const keys: NotaKey[] = ["zeroZero", "one", "two", "three", "four"];

    for (const key of keys) {
      const press = notaApply(state, `key:${key}`);
      expect(press.onPowered, `${key}: должен щёлкать`).toBe(true);
      expect(press.pressed, `${key}: лишний звук`).toBe(false);
      expect(press.stop, `${key}: лишний звук`).toBe(false);
      expect(press.offPowered, `${key}: лишний звук`).toBe(false);
      expect(press.changed, `${key}: защёлки не меняются`).toBe(false);
      expect(press.status, `${key}: состояние изменилось`).toEqual(before);
    }
  });

  it("клавиши стемов защёлкиваются взаимоисключающе", () => {
    const state = new NotaState();
    notaApply(state, "play");

    // «1-4» защёлкивает вокал.
    const vocals = notaApply(state, "key:oneFour");
    expect(vocals.status.stem).toBe("vocals");
    expect(vocals.onPowered).toBe(true);
    expect(vocals.pressed).toBe(false);
    expect(vocals.stop).toBe(false);
    expect(vocals.changed).toBe(true);

    // «3-2» сразу перещёлкивает на инструментал.
    const inst = notaApply(state, "key:threeTwo");
    expect(inst.status.stem).toBe("instrumental");
    expect(inst.onPowered).toBe(true);
    expect(inst.changed).toBe(true);

    // Повторное нажатие активной клавиши отжимает её — возврат к миксу.
    const mix = notaApply(state, "key:threeTwo");
    expect(mix.status.stem).toBe("mix");
    expect(mix.onPowered).toBe(true);
    expect(mix.changed).toBe(true);

    // Свободная клавиша снова включает вокал, а чужая маленькая клавиша
    // защёлку не трогает.
    const back = notaApply(state, "key:oneFour");
    expect(back.status.stem).toBe("vocals");
    const other = notaApply(state, "key:two");
    expect(other.status.stem).toBe("vocals");
    expect(other.onPowered).toBe(true);
    expect(other.changed).toBe(false);

    // Транспорт и питание защёлку стема не сбрасывают.
    notaApply(state, "stop");
    expect(state.status().stem).toBe("vocals");
    notaApply(state, "power");
    expect(state.status().stem).toBe("vocals");
  });

  it("без питания клавиши остаются механическими", () => {
    const state = new NotaState();
    state.powerOn = true;
    notaApply(state, "play");

    const off = notaApply(state, "power");
    expect(off.offPowered).toBe(true);
    expect(off.onPowered).toBe(false);
    expect(off.changed).toBe(true);
    expect(off.status.powerOn).toBe(false);
    // Механические защёлки остаются нажатыми.
    expect(off.status.transport).toBe("play");

    const stop = notaApply(state, "stop");
    expect(stop.stop).toBe(true);
    expect(stop.changed).toBe(true);
    expect(stop.status.transport).toBe("none");

    const next = notaApply(state, "next");
    expect(next.pressed).toBe(true);
    expect(next.changed).toBe(true);
    expect(next.status.transport).toBe("next");

    const pause = notaApply(state, "pause");
    expect(pause.pressed).toBe(true);
    expect(pause.changed).toBe(true);
    expect(pause.status.paused).toBe(true);

    const speed = notaApply(state, "speed9");
    expect(speed.stop).toBe(true);
    expect(speed.pressed).toBe(true);
    expect(speed.changed).toBe(true);
    expect(speed.status.speed19).toBe(false);

    const record = notaApply(state, "record");
    expect(record.pressed).toBe(false);
    expect(record.changed).toBe(false);
    expect(record.status.record).toBe(false);

    // Включение питания ничего не сбрасывает: защёлки остаются как есть,
    // а запись снова доступна.
    const on = notaApply(state, "power");
    expect(on.onPowered).toBe(true);
    expect(on.offPowered).toBe(false);
    expect(on.changed).toBe(true);
    expect(on.status.powerOn).toBe(true);
    expect(on.status.transport).toBe("next");
    expect(on.status.record).toBe(false);
    expect(on.status.paused).toBe(true);
    expect(on.status.speed19).toBe(false);
  });
});

describe("панель и механизм", () => {
  it("переключает три состояния подсветки", () => {
    expect(notaPanelSprite(false, true)).toBe("nota_on_mechanism");
    expect(notaPanelSprite(true, false)).toBe("nota_on_effect");
    expect(notaPanelSprite(true, true)).toBe("nota_on_effect_mechanism");
    expect(notaPanelSprite(false, false)).toBeNull();
  });

  it("следует защёлкам Play и REC, а не питанию", () => {
    const state = new NotaState();
    expect(notaMechanismLifted(state)).toBe(false);

    notaApply(state, "play");
    expect(notaMechanismLifted(state), "Play поднимает механизм").toBe(true);
    notaApply(state, "pause");
    expect(state.transport).toBe("play");
    expect(notaMechanismLifted(state), "пауза не отпускает Play").toBe(true);
    notaApply(state, "pause");

    notaApply(state, "next");
    expect(notaMechanismLifted(state), "FF опускает механизм").toBe(false);
    notaApply(state, "prev");
    expect(notaMechanismLifted(state), "Rewind опускает механизм").toBe(false);

    notaApply(state, "stop");
    expect(state.transport).toBe("none");
    expect(notaMechanismLifted(state), "Stop опускает механизм").toBe(false);

    // Питание на механизм не влияет.
    notaApply(state, "play");
    state.powerOn = true;
    notaApply(state, "power");
    expect(state.powerOn).toBe(false);
    expect(notaMechanismLifted(state), "механизм работает без питания").toBe(
      true,
    );
  });

  it("REC поднимает механизм и будит кадр без защёлки Play", () => {
    const state = new NotaState();
    state.powerOn = true;
    notaApply(state, "record");
    expect(state.transport).toBe("none");
    expect(notaMechanismLifted(state), "REC поднимает головки").toBe(true);
    expect(notaMechanismMoving(state), "катушки записи крутятся").toBe(true);

    const stop = notaApply(state, "stop");
    expect(stop.status.record).toBe(false);
    expect(notaMechanismLifted(state)).toBe(false);
    expect(notaMechanismMoving(state)).toBe(false);
  });
});

describe("катушки", () => {
  it("доигрывают инерционный кивок после Stop", () => {
    const state = new NotaState();
    state.powerOn = true;
    state.transport = "next";
    const dt = NOTA_WOBBLE_PERIOD / 20;
    expect(notaAdvanceReels(state, dt)).toBe(true);

    // Кивок заводится в том же кадре, что и остановка.
    state.transport = "none";
    const previous = state.angleLeft;
    expect(notaAdvanceReels(state, dt)).toBe(true);
    const kick = angleDelta(previous, state.angleLeft);
    expect(kick, "первый выброс против хода ленты").toBeGreaterThan(0);
    expect(state.wobbleTime).toBeGreaterThan(0);
    expect(state.wobbleTime).toBeLessThanOrEqual(NOTA_WOBBLE_PERIOD);

    let last = state.angleLeft;
    let firstKick = kick;
    let secondKick = 0;
    let firstSeen = true;
    let secondSeen = false;
    let steps = 0;
    while (state.wobbleTime < NOTA_WOBBLE_PERIOD && steps < 1000) {
      const from = state.wobbleTime;
      expect(notaAdvanceReels(state, dt)).toBe(true);
      const delta = angleDelta(last, state.angleLeft);
      if (from < NOTA_WOBBLE_PERIOD * 0.5) {
        firstKick += Math.abs(delta);
        firstSeen ||= delta > 0;
      } else {
        secondKick += Math.abs(delta);
        secondSeen ||= delta < 0;
      }
      last = state.angleLeft;
      steps += 1;
    }

    expect(firstSeen, "первый выброс идёт против ленты").toBe(true);
    expect(secondSeen, "второй выброс идёт по ленте").toBe(true);
    expect(firstKick).toBeGreaterThan(0.004);
    expect(firstKick).toBeLessThan(2 * 0.05);
    expect(secondKick).toBeGreaterThan(0.001);
    expect(secondKick).toBeLessThan(firstKick);
    near(NOTA_WOBBLE_SPEEDUP, 5);
    near(NOTA_WOBBLE_PERIOD, 0.1);

    // Конечная остановка: кивок доигран, катушки стоят.
    expect(notaAdvanceReels(state, dt)).toBe(false);
    expect(notaAdvanceReels(state, dt)).toBe(false);
  });

  it("крутятся в одну сторону, принимающая быстрее", () => {
    const state = new NotaState();
    state.powerOn = true;
    state.transport = "play";
    expect(notaAdvanceReels(state, 0.1)).toBe(true);
    expect(state.angleLeft).toBeLessThan(0);
    expect(state.angleRight).toBeLessThan(0);
    near(Math.abs(state.angleRight), Math.abs(state.angleLeft) * 4, 1e-4);

    // Rewind зеркален: обе катушки меняют направление, быстрее левая.
    state.angleLeft = 0;
    state.angleRight = 0;
    state.transport = "prev";
    expect(notaAdvanceReels(state, 0.05)).toBe(true);
    expect(state.angleLeft).toBeGreaterThan(0);
    expect(state.angleRight).toBeGreaterThan(0);
    near(Math.abs(state.angleLeft), Math.abs(state.angleRight) * 2, 1e-4);

    // Перемотка в 21 раз быстрее каждой катушки на её же Play.
    state.angleLeft = 0;
    state.angleRight = 0;
    state.transport = "play";
    notaAdvanceReels(state, 0.1);
    const playLeft = Math.abs(state.angleLeft);
    const playRight = Math.abs(state.angleRight);

    state.angleLeft = 0;
    state.angleRight = 0;
    state.transport = "next";
    expect(notaAdvanceReels(state, 0.1)).toBe(true);
    expect(state.angleLeft).toBeLessThan(0);
    expect(state.angleRight).toBeLessThan(0);
    near(Math.abs(state.angleRight), (playRight * NOTA_WIND_FACTOR) % TAU, 1e-4);
    near(Math.abs(state.angleLeft), (playLeft * NOTA_WIND_FACTOR) % TAU, 1e-4);
    near(NOTA_WIND_FACTOR, 21);

    // Пауза останавливает только Play; дальше — кивок.
    state.transport = "play";
    state.paused = true;
    expect(notaAdvanceReels(state, 0.1)).toBe(true);
    expect([state.spinLeft, state.spinRight]).toEqual([0, 0]);

    state.transport = "next";
    expect(notaAdvanceReels(state, 0.1)).toBe(true);

    // Без питания не двигается ничего.
    state.powerOn = false;
    expect(notaAdvanceReels(state, 0.1)).toBe(false);
  });

  it("без ленты крутится только ведущая ось", () => {
    const state = new NotaState();
    state.hasTracks = false;
    state.powerOn = true;
    const press = notaApply(state, "play");
    expect(press.status.transport).toBe("play");
    expect(notaMechanismLifted(state)).toBe(true);
    expect(notaMechanismMoving(state)).toBe(true);

    expect(notaAdvanceReels(state, 0.1)).toBe(true);
    expect(state.spinLeft, "подающую шайбу крутит плёнка").toBe(0);
    expect(state.spinRight).toBeLessThan(0);
    expect(state.angleLeft, "левая ось стоит вхолостую").toBe(0);
    expect(state.angleRight).not.toBe(0);
    near(Math.abs(state.spinRight), NOTA_REEL_SPEED_19 * 2);
    expect(state.counter, "счётчик считает метраж").toBe(0);

    // Rewind: ленту тянет назад левый узел, правая шайба стоит.
    state.angleLeft = 0;
    state.angleRight = 0;
    state.transport = "prev";
    expect(notaAdvanceReels(state, 0.01)).toBe(true);
    expect(state.spinLeft).toBeGreaterThan(0);
    expect(state.spinRight).toBe(0);
    expect(state.angleLeft).toBeGreaterThan(0);
    expect(state.angleRight).toBe(0);
    const rewindLeft = Math.abs(state.spinLeft);

    // FF: правая ось с той же скоростью.
    state.angleLeft = 0;
    state.angleRight = 0;
    state.transport = "next";
    expect(notaAdvanceReels(state, 0.01)).toBe(true);
    expect(state.spinLeft).toBe(0);
    expect(state.angleLeft).toBe(0);
    expect(state.angleRight).not.toBe(0);
    near(Math.abs(state.spinRight), rewindLeft, 1e-4);
    near(
      Math.abs(state.spinRight),
      NOTA_REEL_SPEED_19 * 2 * NOTA_WIND_FACTOR,
      1e-3,
    );

    // Пауза останавливает ось так же, как катушки.
    state.transport = "play";
    state.paused = true;
    expect(notaAdvanceReels(state, 0.1)).toBe(true);
    expect([state.spinLeft, state.spinRight]).toEqual([0, 0]);
    expect(notaAdvanceReels(state, NOTA_WOBBLE_PERIOD)).toBe(false);

    // Трек появился — пошли обе катушки, счётчик ожил.
    state.paused = false;
    state.hasTracks = true;
    expect(notaAdvanceReels(state, 0.1)).toBe(true);
    expect(state.spinLeft).toBeLessThan(0);
    expect(state.spinRight).toBeLessThan(0);
    expect(state.counter).not.toBe(0);
  });

  it("в записи катушки идут вперёд, даже если транспорт стоял", () => {
    const state = new NotaState();
    state.powerOn = true;
    const record = notaApply(state, "record");
    expect(record.status.record).toBe(true);
    expect(state.transport).toBe("none");

    expect(notaAdvanceReels(state, 0.1)).toBe(true);
    expect(state.angleLeft).toBeLessThan(0);
    expect(state.angleRight).toBeLessThan(0);
    near(Math.abs(state.spinRight), NOTA_REEL_SPEED_19 * 2);
    near(Math.abs(state.angleRight), Math.abs(state.angleLeft) * 4, 1e-4);
    expect(state.counter).toBeGreaterThan(0);

    // Скорость 9,53 см/с вдвое медленнее и тоже только вперёд.
    notaApply(state, "speed9");
    const leftBefore = state.angleLeft;
    const counterBefore = state.counter;
    expect(notaAdvanceReels(state, 0.1)).toBe(true);
    expect(angleDelta(leftBefore, state.angleLeft)).toBeLessThan(0);
    expect(state.spinLeft).toBeGreaterThan(-NOTA_REEL_SPEED_19);
    expect(state.counter).toBeGreaterThan(counterBefore);

    // Пауза и перемотка не останавливают и не разворачивают ленту записи.
    notaApply(state, "pause");
    notaApply(state, "prev");
    const angleBefore = state.angleLeft;
    expect(notaAdvanceReels(state, 0.1)).toBe(true);
    expect(angleDelta(angleBefore, state.angleLeft)).toBeLessThan(0);
    expect(state.spinRight).toBeLessThan(0);

    // Stop отпускает REC, и катушки доигрывают инерционный кивок.
    notaApply(state, "stop");
    expect(state.recording).toBe(false);
    expect(notaAdvanceReels(state, 0.1)).toBe(true);
    expect(notaAdvanceReels(state, NOTA_WOBBLE_PERIOD)).toBe(false);
  });

  it("REC на пустом плейлисте сразу показывает катушки", () => {
    const state = new NotaState();
    state.hasTracks = false;
    state.powerOn = true;
    expect(notaHasTape(state)).toBe(false);

    const record = notaApply(state, "record");
    expect(record.status.record).toBe(true);
    expect(notaHasTape(state), "REC сразу заправляет ленту").toBe(true);

    expect(notaAdvanceReels(state, 0.1)).toBe(true);
    expect(state.spinLeft, "подающая катушка идёт вперёд").toBeLessThan(0);
    expect(state.spinRight, "принимающая катушка идёт вперёд").toBeLessThan(0);
    near(Math.abs(state.spinRight), NOTA_REEL_SPEED_19 * 2);
    expect(state.counter, "счётчик идёт вместе с лентой записи").toBeGreaterThan(
      0,
    );

    // Stop снимает REC: на пустом плейлисте лента снова исчезает.
    notaApply(state, "stop");
    expect(notaHasTape(state)).toBe(false);
  });
});

describe("счётчик", () => {
  it("цифры зациклены как у механического одометра", () => {
    expect(notaCounterDigits(0)).toEqual([0, 0, 0]);
    // Дробная часть — недокрученная лента, цифра берётся по полу.
    expect(notaCounterDigits(7.99)).toEqual([0, 0, 7]);
    expect(notaCounterDigits(42)).toEqual([0, 4, 2]);
    expect(notaCounterDigits(999.9)).toEqual([9, 9, 9]);
    expect(notaCounterDigits(1000)).toEqual([0, 0, 0]);
    expect(notaCounterDigits(-1)).toEqual([9, 9, 9]);
  });

  it("смещение ленты идёт по отсканированным шагам цифр", () => {
    // Нулевое смещение бывает «−0»: для арифметики это тот же ноль.
    expect(notaCounterOffset(0)).toBeCloseTo(0, 10);
    const toOne = -(NOTA_COUNTER_DIGIT_Y[1] - NOTA_COUNTER_DIGIT_Y[0]);
    expect(notaCounterOffset(1)).toBe(toOne);
    const toNine = -(NOTA_COUNTER_DIGIT_Y[9] - NOTA_COUNTER_DIGIT_Y[0]);
    expect(notaCounterOffset(9)).toBe(toNine);
    // Переход 9→0 идёт через длину ленты 482, а не через 48,2.
    const midWrap = -(
      (NOTA_COUNTER_DIGIT_Y[9] +
        NOTA_COUNTER_LOOP +
        NOTA_COUNTER_DIGIT_Y[0]) *
        0.5 -
      NOTA_COUNTER_DIGIT_Y[0]
    );
    near(notaCounterOffset(9.5), midWrap, 1e-4);
    expect(notaCounterOffset(10)).toBeCloseTo(0, 10);
    expect(notaCounterOffset(-1)).toBe(notaCounterOffset(9));
    for (let step = 0; step < 100; step += 1) {
      const offset = notaCounterOffset(step * 0.1);
      expect(offset).toBeGreaterThanOrEqual(-NOTA_COUNTER_LOOP - 1e-4);
      expect(offset).toBeLessThanOrEqual(1e-4);
    }
  });

  it("крутится вместе с лентой и сбрасывается кнопкой", () => {
    const state = new NotaState();
    state.powerOn = true;
    state.transport = "play";
    expect(notaAdvanceReels(state, 0.5)).toBe(true);
    const forward = state.counter;
    // Play 19: правая катушка делает 4,4 рад/с, один оборот — одна цифра.
    near(forward, 2.2 / TAU, 1e-3);

    // Rewind крутит ленту назад.
    state.transport = "prev";
    expect(notaAdvanceReels(state, 0.02)).toBe(true);
    expect(state.counter).toBeLessThan(forward);

    // Пауза останавливает Play: счётчик стоит, хотя кивок доигрывает.
    state.transport = "play";
    state.paused = true;
    const paused = state.counter;
    expect(notaAdvanceReels(state, 0.5)).toBe(true);
    expect([state.spinLeft, state.spinRight]).toEqual([0, 0]);
    expect(state.counter).toBe(paused);
    state.paused = false;
    state.powerOn = false;
    expect(notaAdvanceReels(state, 0.5)).toBe(false);
    expect(state.counter).toBe(paused);

    // Сброс — механическая кнопка: в ноль, щелчок, защёлки не меняются.
    state.powerOn = true;
    state.counter = 123.4;
    const press = notaApply(state, "counterReset");
    expect(state.counter).toBe(0);
    expect(press.onPowered).toBe(true);
    expect(press.pressed).toBe(false);
    expect(press.changed).toBe(false);
  });
});

describe("питание и простой", () => {
  it("сеть не сбрасывает защёлки, а без неё мотор стоит", () => {
    const state = new NotaState();
    expect(state.powerOn).toBe(false);

    notaApply(state, "play");
    expect(state.powerOn).toBe(false);
    expect(notaAdvanceReels(state, 0.1)).toBe(false);

    state.powerOn = true;
    expect(notaAdvanceReels(state, 0.1)).toBe(true);
    state.paused = true;
    expect(notaAdvanceReels(state, 0.1)).toBe(true);
    expect([state.spinLeft, state.spinRight]).toEqual([0, 0]);
    // Кивок доигран — катушки окончательно встали.
    expect(notaAdvanceReels(state, NOTA_WOBBLE_PERIOD)).toBe(false);
  });

  it("механизм будит кадр, пока крутятся катушки", () => {
    const state = new NotaState();
    state.transport = "play";
    expect(notaMechanismMoving(state)).toBe(false);

    state.powerOn = true;
    expect(notaMechanismMoving(state)).toBe(true);

    state.paused = true;
    expect(notaMechanismMoving(state)).toBe(false);
    state.transport = "next";
    expect(notaMechanismMoving(state)).toBe(true);

    // После Stop кивок ещё двигает катушки.
    state.transport = "none";
    state.paused = false;
    state.wobbleTime = 0;
    expect(notaMechanismMoving(state)).toBe(true);
    state.wobbleTime = NOTA_WOBBLE_PERIOD;
    expect(notaMechanismMoving(state)).toBe(false);

    // Без катушек окно всё равно просыпается: шайбы крутятся вхолостую.
    state.hasTracks = false;
    state.transport = "next";
    expect(notaMechanismMoving(state)).toBe(true);
  });

  it("СШП — защёлка с разными звуками включения и отжатия", () => {
    const state = new NotaState();
    expect(state.status().noise).toBe(false);
    const on = notaApply(state, "noise");
    expect(on.onPowered).toBe(true);
    expect(on.pressed).toBe(false);
    expect(on.offPowered).toBe(false);
    expect(on.changed).toBe(true);
    expect(state.status().noise).toBe(true);
    expect(state.noiseOn).toBe(true);

    const off = notaApply(state, "noise");
    expect(off.offPowered).toBe(true);
    expect(off.pressed).toBe(false);
    expect(off.onPowered).toBe(false);
    expect(off.changed).toBe(true);
    expect(state.status().noise).toBe(false);

    // Защёлка работает и у обесточенного прибора.
    state.powerOn = false;
    state.transport = "none";
    const again = notaApply(state, "noise");
    expect(again.status.noise).toBe(true);

    // Положение регулятора переживает нажатия клавиши.
    state.setKnobLevel(4, 0.3);
    notaApply(state, "noise");
    expect(state.knobLevel(4)).toBe(0.3);
  });
});

describe("сгенерированная раскладка", () => {
  const fixed = [
    "nota_background",
    "nota_counter_frame",
    "nota_tape_left",
    "nota_tape_right",
    "nota_reel_left",
    "nota_reel_right",
    "nota_spool_left",
    "nota_spool_right",
    "nota_spool_axis_left",
    "nota_spool_axis_right",
    "nota_vu_dial_left",
    "nota_vu_dial_right",
    "nota_needle_left",
    "nota_needle_right",
    "nota_mechanism_left",
    "nota_mechanism_right",
    "nota_on_effect",
    "nota_on_effect_mechanism",
    "nota_on_mechanism",
    "nota_light_on",
  ];

  it("все неподвижные слои лежат внутри полотна окна", () => {
    const [width, height] = layout.design;
    for (const name of fixed) {
      const sprite = layout.sprites[name as keyof typeof layout.sprites];
      expect(sprite, name).toBeDefined();
      expect(sprite.x, name).toBeGreaterThanOrEqual(0);
      expect(sprite.y, name).toBeGreaterThanOrEqual(0);
      expect(sprite.x + sprite.w, name).toBeLessThanOrEqual(width);
      expect(sprite.y + sprite.h, name).toBeLessThanOrEqual(height);
    }
  });

  it("ленты счётчика стоят в окне счётчика", () => {
    const [width, height] = layout.design;
    for (const strip of layout.counter.strips) {
      const sprite = layout.sprites[strip.sprite as keyof typeof layout.sprites];
      // Координата спрайта уже включает полотно слоя: draw-rect + bbox.
      expect(sprite.x).toBeGreaterThanOrEqual(strip.rect[0]);
      expect(sprite.y).toBeGreaterThanOrEqual(strip.rect[1]);
      expect(sprite.x + sprite.w).toBeLessThanOrEqual(width);
      expect(sprite.y + sprite.h).toBeLessThanOrEqual(height);
    }
  });

  it("спрайты кнопок не вылезают из своих зон", () => {
    for (const button of layout.buttons) {
      for (const name of [button.normal, button.hover, button.pressed]) {
        const sprite = layout.sprites[name as keyof typeof layout.sprites];
        const x = button.rect[0] + sprite.x;
        const y = button.rect[1] + sprite.y;
        expect(x, name).toBeGreaterThanOrEqual(button.rect[0] - 0.01);
        expect(y, name).toBeGreaterThanOrEqual(button.rect[1] - 0.01);
        expect(x + sprite.w, name).toBeLessThanOrEqual(
          button.rect[0] + button.rect[2] + 0.01,
        );
        expect(y + sprite.h, name).toBeLessThanOrEqual(
          button.rect[1] + button.rect[3] + 0.01,
        );
      }
    }
  });

  it("ручки стоят на панели и не перекрывают кнопки", () => {
    const [width, height] = layout.design;
    for (const knob of layout.knobs) {
      const [x, y, w, h] = knob.rect;
      expect(x).toBeGreaterThanOrEqual(0);
      expect(y).toBeGreaterThanOrEqual(0);
      expect(x + w).toBeLessThanOrEqual(width);
      expect(y + h).toBeLessThanOrEqual(height);
      for (const button of layout.buttons) {
        const [bx, by, bw, bh] = button.rect;
        const overlap =
          x < bx + bw && bx < x + w && y < by + bh && by < y + h;
        expect(overlap, `${knob.sprite} и ${button.normal}`).toBe(false);
      }
    }
  });

  it("блик лежит на своей ручке и не выходит за её край", () => {
    const glare = layout.sprites["nota_reg_glare"];
    expect(glare).toBeDefined();
    for (const knob of layout.knobs) {
      const [x, y, w, h] = knob.rect;
      const [gx, gy, gw, gh] = knob.glare;
      expect(gx, knob.sprite).toBeGreaterThanOrEqual(x);
      expect(gy, knob.sprite).toBeGreaterThanOrEqual(y);
      expect(gx + gw, knob.sprite).toBeLessThanOrEqual(x + w);
      expect(gy + gh, knob.sprite).toBeLessThanOrEqual(y + h);
    }
  });

  it("логотип и его зона совпадают с полотном", () => {
    const [width, height] = layout.design;
    const [x, y, w, h] = layout.logo;
    expect(x).toBeGreaterThanOrEqual(0);
    expect(y).toBeGreaterThanOrEqual(0);
    expect(x + w).toBeLessThanOrEqual(width);
    expect(y + h).toBeLessThanOrEqual(height);
  });
});
