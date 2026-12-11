import { describe, expect, it } from "vitest";

import { clampZoomToViewport, pinchState, ZOOM_MAX } from "../src/pinch";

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

  it("когда дека шире окна, её края не открывают пустоту", () => {
    const state = clampZoomToViewport(
      { scale: 2, x: -500, y: 0 },
      origin,
      size,
      viewport,
    );
    expect(state.x).toBe(-393);
  });

  it("пока дека ниже окна, в окне остаётся её половина", () => {
    const state = clampZoomToViewport(
      { scale: 2, x: 0, y: -500 },
      origin,
      size,
      viewport,
    );
    expect(state.y).toBe(-415);
  });

  it("высокую деку можно панорамировать до нижнего края", () => {
    const state = clampZoomToViewport(
      { scale: 3, x: 0, y: -5000 },
      origin,
      size,
      viewport,
    );
    expect(state.y).toBe(viewport.height - size.height * 3);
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
});
