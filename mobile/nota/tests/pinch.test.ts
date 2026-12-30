import { afterEach, describe, expect, it, vi } from "vitest";

import {
  attachPinchZoom,
  clampPanToViewport,
  clampZoomToViewport,
  PAN_THRESHOLD,
  panState,
  pinchState,
  ZOOM_MAX,
} from "../src/pinch";

describe("pinchState", () => {
  it("держит точку деки под серединой пальцев", () => {
    const state = pinchState(
      { scale: 1, x: 0, y: 0 },
      { x: 0, y: 0 },
      { x: 100, y: 100 },
      { x: 100, y: 100 },
      2,
    );
    expect(state).toEqual({ scale: 2, x: -100, y: -100 });
    // Та же мировая точка (100, 100) снова оказывается на экране в (100, 100).
    expect(state.x + 100 * state.scale).toBe(100);
    expect(state.y + 100 * state.scale).toBe(100);
  });

  it("сдвигает деку вместе с серединой пальцев", () => {
    const state = pinchState(
      { scale: 1, x: 0, y: 0 },
      { x: 0, y: 0 },
      { x: 100, y: 100 },
      { x: 120, y: 90 },
      1,
    );
    expect(state).toEqual({ scale: 1, x: 20, y: -10 });
  });

  it("продолжает жест от уже увеличенного состояния", () => {
    const state = pinchState(
      { scale: 2, x: -100, y: -100 },
      { x: 0, y: 0 },
      { x: 100, y: 100 },
      { x: 100, y: 100 },
      1.5,
    );
    expect(state).toEqual({ scale: 3, x: -200, y: -200 });
  });

  it("не выходит за пределы масштаба", () => {
    const base = { scale: 1, x: 0, y: 0 };
    const origin = { x: 0, y: 0 };
    const mid = { x: 100, y: 100 };
    expect(pinchState(base, origin, mid, mid, 100).scale).toBe(ZOOM_MAX);
    expect(pinchState(base, origin, mid, mid, 0).scale).toBe(1);
  });
});

describe("clampZoomToViewport", () => {
  const origin = { x: 0, y: 0 };
  const size = { width: 393, height: 415 };
  const viewport = { width: 393, height: 852 };

  it("широкую деку держит за краем окна, а не за середину", () => {
    // При 2× дека 786×830 шире окна: панорама идёт до края, а не до центра.
    const state = clampZoomToViewport(
      { scale: 2, x: -500, y: 0 },
      origin,
      size,
      viewport,
    );
    expect(state.x).toBe(-393);
    // Правый край деки упирается в правый край окна — пустоты нет.
    expect(state.x + size.width * 2).toBe(viewport.width);
  });

  it("деку ниже окна можно поставить только внутрь окна целиком", () => {
    // При 2× высота деки 830 меньше окна 852: она обязана быть видна вся.
    const up = clampZoomToViewport(
      { scale: 2, x: 0, y: -500 },
      origin,
      size,
      viewport,
    );
    expect(up.y).toBe(0);
    const down = clampZoomToViewport(
      { scale: 2, x: 0, y: 500 },
      origin,
      size,
      viewport,
    );
    expect(down.y).toBe(viewport.height - size.height * 2);
  });

  it("высокую деку можно панорамировать, пока она кроет окно без пустоты", () => {
    const state = clampZoomToViewport(
      { scale: 3, x: 0, y: -5000 },
      origin,
      size,
      viewport,
    );
    // Нижний край деки упирается в нижний край окна.
    expect(state.y).toBe(viewport.height - size.height * 3);
    expect(state.y + size.height * 3).toBe(viewport.height);
  });

  it("не сдвигает деку, которая уже помещается", () => {
    const state = clampZoomToViewport(
      { scale: 1, x: 0, y: 0 },
      { x: 100, y: 170 },
      size,
      { width: 820, height: 852 },
    );
    expect(state).toEqual({ scale: 1, x: 0, y: 0 });
  });

  it("на любом масштабе дека либо видна вся, либо кроет окно без пустоты", () => {
    for (const scale of [1, 1.5, 2, 2.05, 2.5, 3, ZOOM_MAX]) {
      for (const raw of [-5000, -300, -40, 0, 40, 300, 5000]) {
        const state = clampZoomToViewport(
          { scale, x: raw, y: raw },
          origin,
          size,
          viewport,
        );
        for (const [pos, box, view, start] of [
          [state.x, size.width * scale, viewport.width, origin.x],
          [state.y, size.height * scale, viewport.height, origin.y],
        ] as const) {
          const near = start + pos;
          const far = near + box;
          const inside = near >= -1e-9 && far <= view + 1e-9;
          const covering = near <= 1e-9 && far >= view - 1e-9;
          expect(inside || covering).toBe(true);
        }
      }
    }
  });

  it("не прыгает, когда дека становится выше окна", () => {
    // Регрессия: раньше при высоте деки == высоте окна правило clamp
    // менялось скачком, и дека прыгала на сотни пикселей посреди щипка.
    const pinchOrigin = { x: 0, y: 170 };
    const pinchSize = { width: 393, height: 415 };
    const pinchViewport = { width: 393, height: 852 };
    const startMid = { x: 196, y: 650 };

    let previous: number | null = null;
    for (let scale = 1; scale <= ZOOM_MAX + 0.0001; scale += 0.05) {
      const raw = pinchState(
        { scale: 1, x: 0, y: 0 },
        pinchOrigin,
        startMid,
        startMid,
        scale,
      );
      const state = clampZoomToViewport(
        raw,
        pinchOrigin,
        pinchSize,
        pinchViewport,
      );
      if (previous !== null) {
        // За шаг 0.05 масштаба поза меняется на десятки пикселей,
        // но не на сотни: разрыв означал бы рывок.
        expect(Math.abs(state.y - previous)).toBeLessThan(60);
      }
      previous = state.y;
    }
  });

  it("на 1:1 нулевая поза остаётся нулевой: transform не пишется", () => {
    // Дека «Ноты» стоит не у самого верха окна (y = 170): без этого свойства
    // при отпускании пальцев дека уезжала бы вверх на высоту шапки.
    const state = clampZoomToViewport(
      { scale: 1, x: 0, y: 0 },
      { x: 0, y: 170 },
      size,
      viewport,
    );
    expect(state).toEqual({ scale: 1, x: 0, y: 0 });
  });
});

describe("pinch without viewport clamp", () => {
  // Регрессия: щипок раньше клампился к окну. На пороге «высота деки равна
  // окну» кламп менял, к какому краю прижимать деку, и картинка дёргалась.
  // Теперь точка под пальцами обязана оставаться на месте на любом масштабе.
  it("держит точку под пальцами на всех масштабах, не прижимая деку к краям", () => {
    const origin = { x: 0, y: 190 };
    const startMid = { x: 195, y: 560 };
    let previous: { scale: number; x: number; y: number } | null = null;
    for (let scale = 1; scale <= ZOOM_MAX + 0.0001; scale += 0.02) {
      const state = pinchState(
        { scale: 1, x: 0, y: 0 },
        origin,
        startMid,
        startMid,
        scale,
      );
      // Мировая точка под стартовой серединой пальцев остаётся в startMid.
      expect(
        origin.x + state.x + (startMid.x - origin.x) * state.scale,
      ).toBeCloseTo(startMid.x, 9);
      expect(
        origin.y + state.y + (startMid.y - origin.y) * state.scale,
      ).toBeCloseTo(startMid.y, 9);
      // Между соседними шагами нет скачка позиции.
      if (previous) {
        const step = 0.02;
        const expected = (startMid.y - origin.y) * step;
        expect(Math.abs(state.y - previous.y)).toBeCloseTo(expected, 6);
      }
      previous = state;
    }
  });
});

describe("clampPanToViewport", () => {
  const origin = { x: 0, y: 190 };
  const size = { width: 393, height: 404 };
  const viewport = { width: 393, height: 844 };

  it("внутри допуска не даёт утащить деку за край окна", () => {
    // 1.7×: дека ниже окна (687 < 844) — целиком внутрь окна.
    const start = { scale: 1.7, x: 0, y: -100 };
    const next = clampPanToViewport(
      start,
      panState(start, { x: 0, y: -500 }),
      origin,
      size,
      viewport,
    );
    expect(next.y).toBe(-190);
  });

  it("после щипка не прыгает к старому допуску, а едет только внутрь", () => {
    // Щипок около низа оставил верх деки выше окна: y = -240 < -190.
    const start = { scale: 1.7, x: 0, y: -240 };
    // Дальше вверх (наружу) — стоит на месте, без рывка.
    const outward = clampPanToViewport(
      start,
      panState(start, { x: 0, y: -10 }),
      origin,
      size,
      viewport,
    );
    expect(outward.y).toBe(-240);
    // Вниз (внутрь) — идёт за пальцем без скачка.
    const inward = clampPanToViewport(
      start,
      panState(start, { x: 0, y: 10 }),
      origin,
      size,
      viewport,
    );
    expect(inward.y).toBe(-230);
  });

  it("увеличенную деку не даёт утащить за край, оставив пустоту", () => {
    // 2.5×: высота деки 1010 больше окна 844 — она обязана покрывать окно.
    const start = { scale: 2.5, x: 0, y: -220 };
    // Нижняя граница допуска «дека кроет окно»: y >= 844 - 190 - 1010 = -356.
    const farUp = clampPanToViewport(
      start,
      panState(start, { x: 0, y: -1000 }),
      origin,
      size,
      viewport,
    );
    expect(farUp.y).toBe(-356);
  });
});

describe("panState", () => {
  // Один палец на увеличенной деке ведёт панораму: масштаб не меняется,
  // поза смещается ровно на ход пальца — и в портрете, и в альбоме.
  it("сдвигает позу на ход пальца, не трогая масштаб", () => {
    expect(panState({ scale: 2, x: -100, y: -50 }, { x: 30, y: -20 })).toEqual({
      scale: 2,
      x: -70,
      y: -70,
    });
  });

  it("работает в альбомной ориентации: оси считаются независимо", () => {
    const land = { width: 852, height: 393 };
    const size = { width: 393, height: 415 };
    // При 2× дека 786×830: по ширине она уже окна, по высоте — выше.
    const down = clampZoomToViewport(
      panState({ scale: 2, x: 0, y: 0 }, { x: -500, y: 400 }),
      { x: 0, y: 0 },
      size,
      land,
    );
    // По ширине дека помещается целиком — её не сдвинуть за край окна…
    expect(down.x).toBe(0);
    // …а по высоте она выше окна и упирается верхним краем.
    expect(down.y).toBe(0);

    const up = clampZoomToViewport(
      panState({ scale: 2, x: 0, y: 0 }, { x: 0, y: -400 }),
      { x: 0, y: 0 },
      size,
      land,
    );
    expect(up.y).toBe(-400);
    // Верхний край ушёл за окно, нижний закрывает его без пустоты.
    expect(up.y + size.height * 2).toBeGreaterThanOrEqual(land.height);
  });

  it("порог нажатия больше нуля: короткое касание остаётся кликом", () => {
    // Иначе кнопка под пальцем не нажималась бы вовсе на увеличенной деке.
    expect(PAN_THRESHOLD).toBeGreaterThan(0);
    expect(PAN_THRESHOLD).toBeLessThan(16);
  });
});

class FakeClassList {
  private readonly names = new Set<string>();

  add(name: string): void {
    this.names.add(name);
  }

  remove(name: string): void {
    this.names.delete(name);
  }

  contains(name: string): boolean {
    return this.names.has(name);
  }

  toggle(name: string, force?: boolean): boolean {
    const on = force ?? !this.names.has(name);
    if (on) {
      this.names.add(name);
    } else {
      this.names.delete(name);
    }
    return on;
  }
}

class FakeNode {
  readonly classList = new FakeClassList();
  readonly listeners = new Map<string, Array<(event: TouchEvent) => void>>();
  readonly style: { transform?: string } = {};

  addEventListener(type: string, handler: (event: TouchEvent) => void): void {
    const list = this.listeners.get(type) ?? [];
    list.push(handler);
    this.listeners.set(type, list);
  }

  removeEventListener(
    type: string,
    handler: (event: TouchEvent) => void,
  ): void {
    const list = this.listeners.get(type);
    if (list) {
      this.listeners.set(
        type,
        list.filter((item) => item !== handler),
      );
    }
  }

  emit(type: string, event: TouchEvent): void {
    for (const handler of this.listeners.get(type) ?? []) {
      handler(event);
    }
  }

  getBoundingClientRect(): DOMRect {
    return {
      left: 10,
      top: 20,
      width: 360,
      height: 180,
      right: 370,
      bottom: 200,
      x: 10,
      y: 20,
      toJSON: () => ({}),
    } as DOMRect;
  }
}

function touch(
  id: number,
  x: number,
  y: number,
  target: FakeNode,
): Touch {
  return {
    identifier: id,
    clientX: x,
    clientY: y,
    target: target as unknown as EventTarget,
  } as Touch;
}

function touchEvent(items: Touch[], preventDefault = vi.fn()): TouchEvent {
  return {
    touches: items as unknown as TouchList,
    target: items[0]?.target ?? null,
    preventDefault,
  } as unknown as TouchEvent;
}

function pinchRig() {
  const host = new FakeNode();
  const documentElement = new FakeNode() as FakeNode & {
    clientWidth: number;
    clientHeight: number;
  };
  documentElement.clientWidth = 844;
  documentElement.clientHeight = 390;
  vi.stubGlobal("document", { documentElement });
  vi.stubGlobal("window", {
    addEventListener: () => undefined,
    removeEventListener: () => undefined,
    setTimeout: () => 0,
  });
  vi.stubGlobal("Element", class {});
  let nextFrame = 1;
  const frames = new Map<number, FrameRequestCallback>();
  vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => {
    const id = nextFrame++;
    frames.set(id, cb);
    return id;
  });
  vi.stubGlobal("cancelAnimationFrame", (id: number) => {
    frames.delete(id);
  });
  const flush = (): void => {
    const pending = [...frames.entries()];
    frames.clear();
    for (const [, cb] of pending) {
      cb(0);
    }
  };
  return {
    host,
    documentElement,
    flush,
  };
}

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("attachPinchZoom: независимые зоны на одном host", () => {
  it("щипок в своём плеере не трогает соседний, onActive ведёт is-zoomed", () => {
    const { host, documentElement, flush } = pinchRig();
    const mainWindow = new FakeNode();
    const djWindow = new FakeNode();
    const mainRoot = new FakeNode();
    const djRoot = new FakeNode();
    const mainActive: boolean[] = [];
    const djActive: boolean[] = [];
    const main = attachPinchZoom(
      host as unknown as HTMLElement,
      mainRoot as unknown as HTMLElement,
      {
        match: (target) => target === (mainWindow as unknown as EventTarget),
        onActive: (active) => {
          mainActive.push(active);
          mainRoot.classList.toggle("is-zoomed", active);
        },
      },
    );
    const dj = attachPinchZoom(
      host as unknown as HTMLElement,
      djRoot as unknown as HTMLElement,
      {
        match: (target) => target === (djWindow as unknown as EventTarget),
        onActive: (active) => {
          djActive.push(active);
          djRoot.classList.toggle("is-zoomed", active);
        },
      },
    );

    host.emit(
      "touchstart",
      touchEvent([
        touch(1, 400, 100, mainWindow),
        touch(2, 500, 100, mainWindow),
      ]),
    );
    host.emit(
      "touchmove",
      touchEvent([
        touch(1, 350, 100, mainWindow),
        touch(2, 550, 100, mainWindow),
      ]),
    );
    flush();

    expect(mainRoot.style.transform).toContain("scale(2)");
    expect(djRoot.style.transform ?? "").toBe("");
    expect(mainActive).toEqual([true]);
    expect(djActive).toEqual([]);
    expect(mainRoot.classList.contains("is-zoomed")).toBe(true);
    expect(djRoot.classList.contains("is-zoomed")).toBe(false);
    expect(host.classList.contains("deck-zoomed")).toBe(true);
    expect(documentElement.classList.contains("deck-zoomed")).toBe(true);

    host.emit("touchend", touchEvent([]));
    main.reset();
    expect(mainRoot.style.transform).toBe("");
    expect(mainRoot.classList.contains("is-zoomed")).toBe(false);
    expect(mainActive).toEqual([true, false]);
    expect(host.classList.contains("deck-zoomed")).toBe(false);
    expect(documentElement.classList.contains("deck-zoomed")).toBe(false);
    expect(main.scale).toBe(1);
    main.destroy();
    dj.destroy();
  });

  it("пальцы в разных зонах не запускают щипок ни в одной", () => {
    const { host, flush } = pinchRig();
    const mainWindow = new FakeNode();
    const djWindow = new FakeNode();
    const mainRoot = new FakeNode();
    const djRoot = new FakeNode();
    const match = (zone: FakeNode) => (target: EventTarget | null) =>
      target === (zone as unknown as EventTarget);
    const main = attachPinchZoom(
      host as unknown as HTMLElement,
      mainRoot as unknown as HTMLElement,
      { match: match(mainWindow) },
    );
    const dj = attachPinchZoom(
      host as unknown as HTMLElement,
      djRoot as unknown as HTMLElement,
      { match: match(djWindow) },
    );

    host.emit(
      "touchstart",
      touchEvent([
        touch(1, 400, 100, mainWindow),
        touch(2, 500, 100, djWindow),
      ]),
    );
    host.emit(
      "touchmove",
      touchEvent([
        touch(1, 350, 100, mainWindow),
        touch(2, 550, 100, djWindow),
      ]),
    );
    flush();

    expect(mainRoot.style.transform ?? "").toBe("");
    expect(djRoot.style.transform ?? "").toBe("");
    expect(host.classList.contains("deck-zoomed")).toBe(false);
    main.destroy();
    dj.destroy();
  });
});
