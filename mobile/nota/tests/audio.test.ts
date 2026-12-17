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
  preservesPitchWrites = 0;
  private _preservesPitch = true;
  private readonly attributes = new Map<string, string>();

  get preservesPitch(): boolean {
    return this._preservesPitch;
  }

  set preservesPitch(value: boolean) {
    this._preservesPitch = value;
    this.preservesPitchWrites += 1;
  }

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

class FakeParam {
  value = 1;
  targets: number[] = [];

  setTargetAtTime(value: number): void {
    this.value = value;
    this.targets.push(value);
  }
}

class FakeGainNode {
  gain = new FakeParam();
  connect(): void {}
}

class FakeBiquadFilterNode {
  type = "";
  frequency = new FakeParam();
  gain = new FakeParam();
  connect(): void {}
}

class FakeNode {
  connect(): void {}
}

class FakeBufferSourceNode extends FakeNode {
  buffer: AudioBuffer | null = null;
  playbackRate = { value: 1 };
  onended: (() => void) | null = null;
  started: { when: number; offset: number } | null = null;
  stopped = false;

  start(when = 0, offset = 0): void {
    this.started = { when, offset };
  }

  stop(): void {
    this.stopped = true;
  }
}

class FakeAnalyserNode {
  fftSize = 0;
  connect(): void {}
  getFloatTimeDomainData(): void {}
}

class FakeAudioContext {
  static last: FakeAudioContext | null = null;
  currentTime = 0;
  destination = new FakeNode();
  gains: FakeGainNode[] = [];
  bufferSources: FakeBufferSourceNode[] = [];
  decodeHandler: ((data: ArrayBuffer) => Promise<AudioBuffer>) | null = null;

  constructor(_options?: unknown) {
    FakeAudioContext.last = this;
  }

  createMediaElementSource(): FakeNode {
    return new FakeNode();
  }

  createBiquadFilter(): FakeBiquadFilterNode {
    return new FakeBiquadFilterNode();
  }

  createChannelSplitter(): FakeNode {
    return new FakeNode();
  }

  createChannelMerger(): FakeNode {
    return new FakeNode();
  }

  createGain(): FakeGainNode {
    const gain = new FakeGainNode();
    this.gains.push(gain);
    return gain;
  }

  createAnalyser(): FakeAnalyserNode {
    return new FakeAnalyserNode();
  }

  createBufferSource(): FakeBufferSourceNode {
    const source = new FakeBufferSourceNode();
    this.bufferSources.push(source);
    return source;
  }

  resume(): Promise<void> {
    return Promise.resolve();
  }

  decodeAudioData(data?: ArrayBuffer): Promise<AudioBuffer> {
    if (this.decodeHandler) {
      return this.decodeHandler(data ?? new ArrayBuffer(0));
    }
    return Promise.reject(new Error("no decoder in test"));
  }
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

describe("громкость, темп и перемотка «винила»", () => {
  it("общая громкость применяется к GainNode графа (iOS игнорирует volume элемента)", () => {
    vi.stubGlobal("window", {
      setTimeout: () => 0,
      AudioContext: FakeAudioContext,
    });
    // Бесшовный луп перемотки декодируется в фоне — в тесте не даём ему
    // завершиться, чтобы не шуметь предупреждением об офлайне.
    vi.stubGlobal("fetch", () => new Promise<Response>(() => undefined));
    const engine = new AudioEngine();
    engine.unlock();
    const context = FakeAudioContext.last;
    expect(context).not.toBeNull();
    // left, right, master.
    const master = context!.gains[2];
    expect(master.gain.value).toBe(1);

    engine.setVolume(0.35);

    expect(engine.volume).toBe(0.35);
    expect(master.gain.targets.at(-1)).toBeCloseTo(0.35, 10);
    engine.setVolume(2);
    expect(engine.volume).toBe(1);
    expect(master.gain.targets.at(-1)).toBeCloseTo(1, 10);
  });

  it("ускорение перемотки умножает темп строуба и снимается", () => {
    const engine = new AudioEngine();
    engine.load("blob:track-1", true);
    engine.setVinylMode(true);
    engine.setPitch(1.08);
    engine.setSeekBoost(10);
    expect(foreground(engine).playbackRate).toBeCloseTo(10.8, 10);
    expect(background(engine).playbackRate).toBeCloseTo(10.8, 10);

    engine.setSeekBoost(1);
    expect(foreground(engine).playbackRate).toBeCloseTo(1.08, 10);
    expect(background(engine).playbackRate).toBeCloseTo(1.08, 10);
  });

  it("строуб не переписывает preservesPitch на каждом движении", () => {
    const engine = new AudioEngine();
    engine.load("blob:track-1", true);
    const fg = foreground(engine);
    expect(fg.preservesPitch).toBe(false);
    expect(fg.preservesPitchWrites).toBe(1);
    let writes = 0;
    Object.defineProperty(fg, "preservesPitch", {
      get: () => false,
      set: () => {
        writes += 1;
      },
    });
    engine.setVinylMode(true);
    for (let step = 0; step <= 100; step += 1) {
      engine.setPitch(0.92 + (0.16 * step) / 100);
    }
    expect(writes).toBe(0);
    expect(fg.playbackRate).toBeGreaterThan(1);
  });

  it("звук нажатия кнопки «винила» есть в пуле эффектов", () => {
    const engine = new AudioEngine();
    expect(() => engine.playEffect("vinyl_btn")).not.toThrow();
  });
});

async function flushMicrotasks(): Promise<void> {
  for (let index = 0; index < 10; index += 1) {
    await Promise.resolve();
  }
}

function setupIos(): void {
  vi.stubGlobal("navigator", {
    userAgent:
      "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Mobile/15E148 Safari/604.1",
    maxTouchPoints: 5,
  });
  vi.stubGlobal("window", {
    setTimeout: () => 0,
    AudioContext: FakeAudioContext,
  });
  vi.stubGlobal("fetch", (url: string) => {
    if (url === "./sfx/rewind.mp3") {
      return new Promise<Response>(() => undefined);
    }
    return Promise.resolve({
      ok: true,
      status: 200,
      arrayBuffer: async () => new ArrayBuffer(32),
    } as Response);
  });
  FakeAudioContext.last = null;
}

describe("iOS: темп через AudioBufferSourceNode без playbackRate элемента", () => {
  it("строуб и живая перемотка меняют скорость буфера, элемент остаётся на 1×", async () => {
    setupIos();
    const engine = new AudioEngine();
    engine.unlock();
    const context = FakeAudioContext.last!;
    const buffer = { duration: 120 } as AudioBuffer;
    context.decodeHandler = async () => buffer;

    engine.load("blob:track-1", true);
    await flushMicrotasks();
    expect(foreground(engine).paused).toBe(false);
    expect(foreground(engine).playbackRate).toBe(1);

    engine.setVinylMode(true);
    engine.setPitch(1.08);
    expect(foreground(engine).playbackRate).toBe(1);
    expect(foreground(engine).paused).toBe(true);
    expect(engine.playing).toBe(true);
    expect(engine.playbackRate).toBeCloseTo(1.08, 10);
    expect(context.bufferSources).toHaveLength(1);
    const first = context.bufferSources[0];
    expect(first.buffer).toBe(buffer);
    expect(first.playbackRate.value).toBeCloseTo(1.08, 10);
    expect(first.started?.offset).toBeCloseTo(0, 10);

    // Движение ручки меняет темп того же источника, не пересоздавая его.
    engine.setPitch(0.92);
    expect(context.bufferSources).toHaveLength(1);
    expect(first.playbackRate.value).toBeCloseTo(0.92, 10);
    expect(first.stopped).toBe(false);
    expect(foreground(engine).playbackRate).toBe(1);

    // Живая перемотка вперёд ускоряет тот же буфер до 10× × строуб.
    engine.setPitch(1);
    engine.setSeekBoost(10);
    expect(first.playbackRate.value).toBeCloseTo(10, 10);
    engine.setSeekBoost(1);

    context.currentTime = 4;
    expect(engine.currentTime).toBeCloseTo(4, 10);
    engine.pause();
    expect(first.stopped).toBe(true);
    expect(engine.playing).toBe(false);
    context.currentTime = 10;
    expect(engine.currentTime).toBeCloseTo(4, 10);

    engine.play();
    expect(engine.playing).toBe(true);
    expect(context.bufferSources).toHaveLength(2);
    const second = context.bufferSources[1];
    expect(second.started?.offset).toBeCloseTo(4, 10);
    expect(foreground(engine).playbackRate).toBe(1);

    engine.currentTime = 42;
    expect(second.stopped).toBe(true);
    expect(context.bufferSources).toHaveLength(3);
    const third = context.bufferSources[2];
    expect(third.started?.offset).toBeCloseTo(42, 10);
    expect(engine.currentTime).toBeCloseTo(42, 10);
    context.currentTime = 13.5;
    expect(engine.currentTime).toBeCloseTo(45.5, 10);

    engine.enterBackground();
    expect(third.stopped).toBe(true);
    expect(engine.hiddenMode).toBe(true);
    expect(background(engine).paused).toBe(false);
    expect(background(engine).currentTime).toBeCloseTo(45.5, 10);
    expect(foreground(engine).playbackRate).toBe(1);

    // В фоне обычный элемент получает темп, передний графовый — нет.
    engine.setPitch(1.08);
    expect(background(engine).playbackRate).toBeCloseTo(1.08, 10);
    expect(foreground(engine).playbackRate).toBe(1);
    background(engine).currentTime = 50;

    engine.enterForeground();
    expect(engine.hiddenMode).toBe(false);
    expect(background(engine).paused).toBe(true);
    expect(foreground(engine).playbackRate).toBe(1);
    expect(foreground(engine).paused).toBe(true);
    expect(engine.playing).toBe(true);
    const resumed = context.bufferSources.at(-1)!;
    expect(resumed.started?.offset).toBeCloseTo(50, 10);
    expect(resumed.playbackRate.value).toBeCloseTo(1.08, 10);
  });

  it("пока буфер декодируется, звук идёт элементом на 1× и не пропадает", async () => {
    setupIos();
    const engine = new AudioEngine();
    engine.unlock();
    const context = FakeAudioContext.last!;
    let releaseDecode!: (buffer: AudioBuffer) => void;
    context.decodeHandler = () =>
      new Promise<AudioBuffer>((resolve) => {
        releaseDecode = resolve;
      });

    engine.load("blob:track-1", true);
    await flushMicrotasks();
    expect(releaseDecode).toBeDefined();

    engine.setVinylMode(true);
    engine.setPitch(1.08);
    // Буфер ещё не готов: элемент продолжает играть, темп не пишется в него.
    expect(context.bufferSources).toHaveLength(0);
    expect(foreground(engine).paused).toBe(false);
    expect(foreground(engine).playbackRate).toBe(1);
    expect(engine.playing).toBe(true);

    releaseDecode({ duration: 120 } as AudioBuffer);
    await flushMicrotasks();
    expect(foreground(engine).paused).toBe(true);
    expect(foreground(engine).playbackRate).toBe(1);
    expect(context.bufferSources).toHaveLength(1);
    expect(context.bufferSources[0].playbackRate.value).toBeCloseTo(1.08, 10);
    expect(engine.playing).toBe(true);
  });

  it("при ошибке декодирования звук остаётся на элементе с темпом 1×", async () => {
    setupIos();
    const engine = new AudioEngine();
    engine.unlock();
    const context = FakeAudioContext.last!;
    let decodes = 0;
    context.decodeHandler = async () => {
      decodes += 1;
      throw new Error("decoder failed");
    };

    engine.load("blob:track-1", true);
    await flushMicrotasks();
    engine.setVinylMode(true);
    engine.setPitch(1.08);
    engine.setPitch(1.04);
    await flushMicrotasks();

    expect(decodes).toBe(1);
    expect(context.bufferSources).toHaveLength(0);
    expect(foreground(engine).paused).toBe(false);
    expect(foreground(engine).playbackRate).toBe(1);
    expect(engine.playing).toBe(true);
    expect(engine.playbackRate).toBeCloseTo(1.04, 10);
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
