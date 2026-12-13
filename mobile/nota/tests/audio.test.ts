import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { AudioEngine } from "../src/audio";
import { diagClear, diagEntries } from "../src/diag";

/**
 * Поддельный медиаэлемент: в Node нет ни `Audio`, ни декодера, но вся логика
 * переключения трактов живёт в `AudioEngine` и проверяется без звука.
 */
class FakeAudio extends EventTarget {
  paused = true;
  ended = false;
  preload = "";
  playbackRate = 1;
  volume = 1;
  loop = false;
  duration = 120;
  currentTime = 0;
  readyState = 0;
  error: MediaError | null = null;
  currentSrc = "";
  private readonly attributes = new Map<string, string>();

  constructor(url?: string) {
    super();
    if (url !== undefined) {
      this.src = url;
    }
  }

  get src(): string {
    return this.attributes.get("src") ?? "";
  }

  set src(value: string) {
    this.attributes.set("src", value);
    this.currentSrc = value;
  }

  getAttribute(name: string): string | null {
    return this.attributes.get(name) ?? null;
  }

  setAttribute(name: string, value: string): void {
    this.attributes.set(name, value);
  }

  removeAttribute(name: string): void {
    this.attributes.delete(name);
    if (name === "src") {
      this.currentSrc = "";
    }
  }

  load(): void {
    // Как настоящий элемент: перезагрузка src останавливает воспроизведение.
    this.paused = true;
    this.ended = false;
    this.currentTime = 0;
    this.readyState = 1;
    queueMicrotask(() => this.dispatchEvent(new Event("loadedmetadata")));
  }

  play(): Promise<void> {
    this.paused = false;
    return Promise.resolve();
  }

  pause(): void {
    this.paused = true;
  }
}

function foreground(engine: AudioEngine): FakeAudio {
  return engine.element as unknown as FakeAudio;
}

function background(engine: AudioEngine): FakeAudio {
  return engine.background as unknown as FakeAudio;
}

beforeEach(() => {
  vi.stubGlobal("Audio", FakeAudio);
  // Движок ставит страховочный таймер ожидания метаданных — в тесте он не
  // нужен: события приходят вручную.
  vi.stubGlobal("window", { setTimeout: () => 0 });
});

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("фоновый тракт «Ноты»", () => {
  it("на переднем плане играет элемент с графом, фоновый спит", () => {
    const engine = new AudioEngine();
    engine.load("blob:track-1", true);

    expect(engine.hiddenMode).toBe(false);
    expect(engine.playing).toBe(true);
    expect(foreground(engine).paused).toBe(false);
    expect(background(engine).paused).toBe(true);
    // Трек прогрет в обоих элементах: иначе при сворачивании пришлось бы
    // ждать метаданных, а iOS к тому моменту уже подвесила JavaScript.
    expect(background(engine).src).toBe("blob:track-1");
  });

  it("при сворачивании звук переезжает на фоновый элемент с той же позицией", () => {
    const engine = new AudioEngine();
    engine.load("blob:track-1", true);
    foreground(engine).currentTime = 42;

    engine.enterBackground();

    expect(engine.hiddenMode).toBe(true);
    expect(foreground(engine).paused).toBe(true);
    expect(background(engine).paused).toBe(false);
    expect(background(engine).currentTime).toBe(42);
    expect(engine.currentTime).toBe(42);
  });

  it("после возврата играет передний элемент с позиции фонового", () => {
    const engine = new AudioEngine();
    engine.load("blob:track-1", true);
    engine.enterBackground();
    background(engine).currentTime = 55;

    engine.enterForeground();

    expect(engine.hiddenMode).toBe(false);
    expect(background(engine).paused).toBe(true);
    expect(foreground(engine).paused).toBe(false);
    expect(foreground(engine).currentTime).toBe(55);
  });

  it("смена трека в фоне не выводит звук на передний элемент", () => {
    const engine = new AudioEngine();
    engine.load("blob:track-1", true);
    engine.enterBackground();

    engine.load("blob:track-2", true);

    expect(foreground(engine).src).toBe("blob:track-2");
    expect(background(engine).src).toBe("blob:track-2");
    expect(background(engine).paused).toBe(false);
    expect(foreground(engine).paused).toBe(true);
  });

  it("пауза в фоне глушит оба тракта", () => {
    const engine = new AudioEngine();
    engine.load("blob:track-1", true);
    engine.enterBackground();

    engine.pause();

    expect(background(engine).paused).toBe(true);
    expect(foreground(engine).paused).toBe(true);
  });

  it("позиция ждёт метаданных: без них фоновый тракт не стартует с нуля", () => {
    const engine = new AudioEngine();
    engine.load("blob:track-1", true);
    foreground(engine).currentTime = 12;
    // Как будто фоновый элемент ещё не успел прочитать метаданные.
    background(engine).readyState = 0;

    engine.enterBackground();

    expect(background(engine).paused).toBe(true);
    expect(engine.currentTime).toBe(12);

    background(engine).readyState = 1;
    background(engine).dispatchEvent(new Event("loadedmetadata"));

    expect(background(engine).paused).toBe(false);
    expect(background(engine).currentTime).toBe(12);
  });

  it("конец трека засчитывается только активному тракту", () => {
    const engine = new AudioEngine();
    let ended = 0;
    engine.onEnded = () => {
      ended += 1;
    };
    engine.load("blob:track-1", true);
    engine.enterBackground();

    // Хвост переднего элемента во время переключения не должен листать ленту.
    foreground(engine).dispatchEvent(new Event("ended"));
    expect(ended).toBe(0);

    background(engine).dispatchEvent(new Event("ended"));
    expect(ended).toBe(1);
  });

  it("пустой URL сбрасывает оба элемента", () => {
    const engine = new AudioEngine();
    engine.load("blob:track-1", true);

    engine.load("", false);

    expect(foreground(engine).getAttribute("src")).toBeNull();
    expect(background(engine).getAttribute("src")).toBeNull();
    expect(engine.playing).toBe(false);
  });
});

describe("журнал загрузки трека", () => {
  it("запись содержит имя трека, а не только blob-ссылку", () => {
    diagClear();
    const engine = new AudioEngine();

    engine.load("blob:track-1", true, "11. High Hopes");

    const loaded = diagEntries().filter(
      (entry) => entry.msg === "звук: трек загружен",
    );
    expect(loaded).toHaveLength(1);
    expect(loaded[0].data).toEqual({
      url: "blob:track-1",
      name: "11. High Hopes",
      background: false,
    });
  });

  it("без имени трек тоже грузится: поле пустое, а не отсутствующее", () => {
    diagClear();
    const engine = new AudioEngine();

    engine.load("blob:track-1", false);

    const loaded = diagEntries().filter(
      (entry) => entry.msg === "звук: трек загружен",
    );
    expect(loaded).toHaveLength(1);
    expect(loaded[0].data?.name).toBe("");
  });
});
