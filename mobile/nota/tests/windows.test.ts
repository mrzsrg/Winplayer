//! Проверки карусели окон «нота» ↔ «винил».
//!
//! DOM в тестах не поднимается: карусель трогает у сцены и ленты только
//! слушатели событий, `classList`, `style` и `clientWidth`, поэтому здесь
//! хватает маленькой заглушки. Главное, что здесь проверяется, — что щипок
//! (второй палец) и увеличенное окно не переключают окна, а после смены
//! размера сцены лента переставляется под открытое окно.

import { describe, expect, it } from "vitest";

import { swipeTarget, WindowCarousel, type WindowIndex } from "../src/windows";

class FakeElement {
  readonly listeners = new Map<string, Array<(event: unknown) => void>>();
  readonly classes = new Set<string>();
  readonly attrs = new Map<string, string>();
  readonly style: { transform?: string } = {};
  clientWidth = 393;

  addEventListener(type: string, handler: (event: unknown) => void): void {
    const list = this.listeners.get(type) ?? [];
    list.push(handler);
    this.listeners.set(type, list);
  }

  removeEventListener(type: string, handler: (event: unknown) => void): void {
    const list = this.listeners.get(type);
    if (!list) {
      return;
    }
    this.listeners.set(
      type,
      list.filter((item) => item !== handler),
    );
  }

  emit(type: string, event: unknown): void {
    for (const handler of this.listeners.get(type) ?? []) {
      handler(event);
    }
  }

  classList = {
    add: (name: string) => this.classes.add(name),
    remove: (name: string) => this.classes.delete(name),
    contains: (name: string) => this.classes.has(name),
    toggle: (name: string, force?: boolean) => {
      const on = force ?? !this.classes.has(name);
      if (on) {
        this.classes.add(name);
      } else {
        this.classes.delete(name);
      }
      return on;
    },
  };

  setAttribute(name: string, value: string): void {
    this.attrs.set(name, value);
  }

  removeAttribute(name: string): void {
    this.attrs.delete(name);
  }

  hasAttribute(name: string): boolean {
    return this.attrs.has(name);
  }
}

interface Rig {
  carousel: WindowCarousel;
  stage: FakeElement;
  track: FakeElement;
  pages: FakeElement[];
  changes: Array<[WindowIndex, string]>;
}

function rig(options: { locked?: () => boolean } = {}): Rig {
  const stage = new FakeElement();
  const track = new FakeElement();
  const pages = [new FakeElement(), new FakeElement()];
  const changes: Array<[WindowIndex, string]> = [];
  const carousel = new WindowCarousel(
    stage as unknown as HTMLElement,
    track as unknown as HTMLElement,
    pages as unknown as HTMLElement[],
    {
      onChange: (index, source) => changes.push([index, source]),
      locked: options.locked,
    },
  );
  return { carousel, stage, track, pages, changes };
}

function pointer(
  stage: FakeElement,
  type: string,
  pointerId: number,
  clientX: number,
  options: { primary?: boolean; clientY?: number; target?: unknown } = {},
): void {
  stage.emit(type, {
    pointerId,
    isPrimary: options.primary ?? pointerId === 1,
    clientX,
    clientY: options.clientY ?? 400,
    target: options.target ?? { closest: () => null },
    preventDefault() {},
    stopPropagation() {},
  });
}

/** Сдвиг ленты из `translateX(...)`. */
function offset(track: FakeElement): number {
  const match = /translateX\((-?[\d.]+)px\)/.exec(track.style.transform ?? "");
  return match ? Number(match[1]) : Number.NaN;
}

describe("swipeTarget", () => {
  it("флик решает раньше половины пути", () => {
    expect(swipeTarget(0.1, -0.5)).toBe(1);
    expect(swipeTarget(0.9, 0.5)).toBe(0);
  });

  it("без флика окно переключает пройденная половина", () => {
    expect(swipeTarget(0.6, 0)).toBe(1);
    expect(swipeTarget(0.4, 0)).toBe(0);
    expect(swipeTarget(0.5, 0)).toBeNull();
  });
});

describe("WindowCarousel", () => {
  it("свайп влево открывает «винил», вправо — возвращает «ноту»", () => {
    const { carousel, stage, track, changes } = rig();
    expect(offset(track)).toBe(0);

    pointer(stage, "pointerdown", 1, 300);
    pointer(stage, "pointermove", 1, 100);
    pointer(stage, "pointerup", 1, 100);
    expect(changes).toEqual([[1, "swipe"]]);
    expect(offset(track)).toBe(-393);

    pointer(stage, "pointerdown", 1, 100);
    pointer(stage, "pointermove", 1, 300);
    pointer(stage, "pointerup", 1, 300);
    expect(changes).toEqual([
      [1, "swipe"],
      [0, "swipe"],
    ]);
    expect(carousel.index).toBe(0);
  });

  it("второй палец (щипок) отменяет свайп и не переключает окно", () => {
    const { stage, track, pages, changes } = rig();
    pointer(stage, "pointerdown", 1, 300);
    pointer(stage, "pointermove", 1, 120);
    // Лента ушла за первым пальцем.
    expect(offset(track)).toBeLessThan(0);

    // Пришёл второй палец — это зум: лента возвращается на место сразу,
    // без анимации, чтобы не продолжать ехать под пальцами во время щипка.
    pointer(stage, "pointerdown", 2, 200);
    expect(offset(track)).toBe(0);
    expect(track.classes.has("animated")).toBe(false);

    // Первый палец продолжает ездить — окна стоят.
    pointer(stage, "pointermove", 1, 20);
    pointer(stage, "pointermove", 3, 20);
    expect(offset(track)).toBe(0);

    pointer(stage, "pointerup", 2, 200);
    pointer(stage, "pointerup", 1, 20);
    expect(changes).toEqual([]);
    expect(pages[0].hasAttribute("inert")).toBe(false);
    expect(pages[1].hasAttribute("inert")).toBe(true);
  });

  it("после щипка следующий одиночный свайп снова работает", () => {
    const { stage, changes } = rig();
    pointer(stage, "pointerdown", 1, 300);
    pointer(stage, "pointerdown", 2, 200);
    pointer(stage, "pointerup", 2, 200);
    pointer(stage, "pointerup", 1, 300);
    pointer(stage, "pointerdown", 1, 300);
    pointer(stage, "pointermove", 1, 60);
    pointer(stage, "pointerup", 1, 60);
    expect(changes).toEqual([[1, "swipe"]]);
  });

  it("увеличенное окно не свайпают", () => {
    let zoomed = true;
    const { stage, track, changes } = rig({ locked: () => zoomed });
    pointer(stage, "pointerdown", 1, 300);
    pointer(stage, "pointermove", 1, 40);
    pointer(stage, "pointerup", 1, 40);
    expect(offset(track)).toBe(0);
    expect(changes).toEqual([]);

    zoomed = false;
    pointer(stage, "pointerdown", 1, 300);
    pointer(stage, "pointermove", 1, 40);
    pointer(stage, "pointerup", 1, 40);
    expect(changes).toEqual([[1, "swipe"]]);
  });

  it("свайп по регуляторам «винила» окно не листает", () => {
    const { stage, track, changes } = rig();
    pointer(stage, "pointerdown", 1, 300, { target: { closest: () => ({}) } });
    pointer(stage, "pointermove", 1, 20);
    pointer(stage, "pointerup", 1, 20);
    expect(offset(track)).toBe(0);
    expect(changes).toEqual([]);
  });

  it("после поворота экрана лента переставляется под открытое окно", () => {
    const { carousel, stage, track } = rig();
    carousel.show(1, "dots");
    expect(offset(track)).toBe(-393);

    // Поворот: сцена стала шире, а сдвиг ленты хранится в пикселях.
    stage.clientWidth = 620;
    carousel.layout();
    expect(offset(track)).toBe(-620);

    carousel.show(0, "dots");
    stage.clientWidth = 393;
    carousel.layout();
    expect(offset(track)).toBe(0);
  });

  it("поворот посреди перетаскивания не дёргает ленту под пальцем", () => {
    const { carousel, stage, track } = rig();
    pointer(stage, "pointerdown", 1, 300);
    pointer(stage, "pointermove", 1, 200);
    const dragged = offset(track);
    stage.clientWidth = 620;
    carousel.layout();
    expect(offset(track)).toBe(dragged);
  });

  it("программное переключение идёт через onChange с источником", () => {
    const { carousel, pages, changes } = rig();
    carousel.show(1, "dots");
    expect(changes).toEqual([[1, "dots"]]);
    expect(pages[1].hasAttribute("inert")).toBe(false);
    expect(pages[0].hasAttribute("inert")).toBe(true);
    // Повторный показ того же окна не дёргает обработчик.
    carousel.show(1, "dots");
    expect(changes).toHaveLength(1);
  });
});

