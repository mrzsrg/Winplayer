import { describe, expect, it } from "vitest";

import { singleFlight } from "../src/single-flight";

/** Задача, которая разрешится через пару тиков: параллельные вызовы успеют пересечься. */
function delayed<T>(value: T): Promise<T> {
  return new Promise((resolve) => setTimeout(() => resolve(value), 5));
}

describe("singleFlight", () => {
  it("параллельные вызовы делят одну задачу, «запустившим» считается первый", async () => {
    const map = new Map<string, Promise<boolean>>();
    let runs = 0;
    const task = () => {
      runs += 1;
      return delayed(true);
    };

    const [a, b, c] = await Promise.all([
      singleFlight(map, "x", task),
      singleFlight(map, "x", task),
      singleFlight(map, "x", task),
    ]);

    expect(runs).toBe(1);
    expect(a).toEqual({ result: true, initiated: true });
    expect(b).toEqual({ result: true, initiated: false });
    expect(c).toEqual({ result: true, initiated: false });
  });

  it("после завершения ключ освобождается: следующий вызов стартует заново", async () => {
    const map = new Map<string, Promise<number>>();
    let runs = 0;
    const first = await singleFlight(map, "x", () => {
      runs += 1;
      return delayed(1);
    });
    const second = await singleFlight(map, "x", () => {
      runs += 1;
      return delayed(2);
    });

    expect(runs).toBe(2);
    expect(first).toEqual({ result: 1, initiated: true });
    expect(second).toEqual({ result: 2, initiated: true });
  });

  it("разные ключи не мешают друг другу", async () => {
    const map = new Map<string, Promise<string>>();
    const results = await Promise.all([
      singleFlight(map, "a", () => delayed("A")),
      singleFlight(map, "b", () => delayed("B")),
      singleFlight(map, "a", () => delayed("другая")),
    ]);

    expect(results).toEqual([
      { result: "A", initiated: true },
      { result: "B", initiated: true },
      { result: "A", initiated: false },
    ]);
  });

  it("упавшая задача не блокирует ключ: вызовы получают ошибку, следующий стартует заново", async () => {
    const map = new Map<string, Promise<boolean>>();
    let runs = 0;
    const failing = () => {
      runs += 1;
      return Promise.reject(new Error("бум"));
    };

    await expect(singleFlight(map, "x", failing)).rejects.toThrow("бум");
    await expect(singleFlight(map, "x", failing)).rejects.toThrow("бум");
    expect(runs).toBe(2);

    const ok = await singleFlight(map, "x", () => delayed(true));
    expect(ok).toEqual({ result: true, initiated: true });
  });
});