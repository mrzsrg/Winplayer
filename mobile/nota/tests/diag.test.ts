import { beforeEach, describe, expect, it, vi } from "vitest";

import {
  DIAG_KEY,
  diagClear,
  diagEntries,
  diagFormat,
  diagLog,
} from "../src/diag";

class MemoryStorage {
  private map = new Map<string, string>();

  getItem(key: string): string | null {
    return this.map.get(key) ?? null;
  }

  setItem(key: string, value: string): void {
    this.map.set(key, String(value));
  }

  removeItem(key: string): void {
    this.map.delete(key);
  }

  clear(): void {
    this.map.clear();
  }

  get length(): number {
    return this.map.size;
  }

  key(index: number): string | null {
    return [...this.map.keys()][index] ?? null;
  }
}

let storage: MemoryStorage;

function installStorage(): void {
  storage = new MemoryStorage();
  (globalThis as { localStorage?: Storage }).localStorage =
    storage as unknown as Storage;
}

beforeEach(() => {
  installStorage();
  diagClear();
});

describe("журнал диагностики", () => {
  it("пишет и хранит записи по порядку", () => {
    diagLog("info", "первое");
    diagLog("warn", "второе", { code: 4 });
    diagLog("error", "третье");

    const entries = diagEntries();
    expect(entries).toHaveLength(3);
    expect(entries.map((entry) => entry.msg)).toEqual([
      "первое",
      "второе",
      "третье",
    ]);
    expect(entries[1].level).toBe("warn");
    expect(entries[1].data).toEqual({ code: 4 });
  });

  it("ограничивает журнал последними записями", () => {
    for (let index = 0; index < 100; index += 1) {
      diagLog("info", `запись ${index}`);
    }
    const entries = diagEntries();
    expect(entries).toHaveLength(80);
    expect(entries[0].msg).toBe("запись 20");
    expect(entries[79].msg).toBe("запись 99");
  });

  it("кладёт журнал в localStorage, чтобы он пережил перезапуск", () => {
    diagLog("error", "файл не открылся", { track: "Depeche Mode" });

    const raw = storage.getItem(DIAG_KEY);
    expect(raw).not.toBeNull();
    const parsed = JSON.parse(raw as string) as Array<Record<string, unknown>>;
    expect(parsed).toHaveLength(1);
    expect(parsed[0].msg).toBe("файл не открылся");
    expect(parsed[0].data).toEqual({ track: "Depeche Mode" });
  });

  it("переживает повреждённый журнал в хранилище", async () => {
    storage.setItem(DIAG_KEY, "не json");
    vi.resetModules();
    const fresh = await import("../src/diag");
    expect(fresh.diagEntries()).toEqual([]);
  });

  it("форматирует записи для отправки разработчику", () => {
    diagLog("warn", "проба не удалась", { code: 3 });
    const text = diagFormat();
    expect(text).toMatch(
      /\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2} \[warn\] проба не удалась \{"code":3\}/,
    );
  });

  it("очищается полностью", () => {
    diagLog("info", "что-то");
    diagClear();
    expect(diagEntries()).toEqual([]);
    expect(storage.getItem(DIAG_KEY)).toBe("[]");
  });
});