import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import {
  AudioEngine,
  RECORD_MONO_FOLD_GAIN,
  RECORD_PREAMP_GAIN,
  RecordCancelledError,
} from "../src/audio";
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
    // Как настоящий элемент: перезагрузка src останавливает воспроизведение
    // и снимает прежнюю ошибку.
    this.paused = true;
    this.ended = false;
    this.error = null;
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

class FakeNode {
  connections: { destination: FakeNode; output: number; input: number }[] = [];
  channelCount = 2;
  channelCountMode: ChannelCountMode = "max";
  channelInterpretation: ChannelInterpretation = "speakers";

  connect(destination: FakeNode, output = 0, input = 0): void {
    this.connections.push({ destination, output, input });
  }

  disconnect(): void {
    this.connections = [];
  }
}

class FakeParam {
  value = 1;
  targets: number[] = [];
  minValue = -3.4028235e38;

  setTargetAtTime(value: number): void {
    this.value = value;
    this.targets.push(value);
  }

  cancelScheduledValues(): void {
    // В подделке автоматизация мгновенная: снимать нечего.
  }
}

class FakeGainNode extends FakeNode {
  gain = new FakeParam();
}

class FakeBiquadFilterNode extends FakeNode {
  type = "";
  frequency = new FakeParam();
  gain = new FakeParam();
}

class FakeDynamicsCompressorNode extends FakeNode {
  threshold = new FakeParam();
  knee = new FakeParam();
  ratio = new FakeParam();
  attack = new FakeParam();
  release = new FakeParam();
}

class FakeBufferSourceNode extends FakeNode {
  buffer: AudioBuffer | null = null;
  loop = false;
  playbackRate = new FakeParam();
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

class FakeAnalyserNode extends FakeNode {
  fftSize = 0;
  dataValue = 0;

  getFloatTimeDomainData(buffer: Float32Array): void {
    buffer.fill(this.dataValue);
  }
}

class FakeStreamDestinationNode extends FakeNode {
  stream = { id: "record-destination" } as unknown as MediaStream;
}

class FakeAudioWorkletNode extends FakeNode {
  static last: FakeAudioWorkletNode | null = null;
  port: {
    onmessage: ((event: MessageEvent) => void) | null;
  } = { onmessage: null };

  constructor(_context: unknown, readonly name: string) {
    super();
    FakeAudioWorkletNode.last = this;
  }
}

class FakeMediaRecorder {
  static supported: string[] = ["audio/mp4"];
  static last: FakeMediaRecorder | null = null;

  static isTypeSupported(mime: string): boolean {
    return FakeMediaRecorder.supported.includes(mime);
  }

  state: RecordingState = "inactive";
  mimeType: string;
  audioBitsPerSecond: number;
  ondataavailable: ((event: BlobEvent) => void) | null = null;
  onerror: ((event: Event) => void) | null = null;
  onstop: (() => void) | null = null;

  constructor(
    readonly stream: unknown,
    options: MediaRecorderOptions = {},
  ) {
    this.mimeType = options.mimeType ?? "";
    this.audioBitsPerSecond = options.audioBitsPerSecond ?? 0;
    FakeMediaRecorder.last = this;
  }

  start(): void {
    this.state = "recording";
  }

  stop(): void {
    if (this.state === "inactive") {
      return;
    }
    this.state = "inactive";
    const chunk = new Blob(
      [new Uint8Array([0x66, 0x74, 0x79, 0x70, 1, 2, 3, 4])],
      { type: "audio/mp4" },
    );
    this.ondataavailable?.({ data: chunk } as BlobEvent);
    this.onstop?.();
  }
}

class FakeAudioContext {
  static last: FakeAudioContext | null = null;
  currentTime = 0;
  sampleRate = 44100;
  destination = new FakeNode();
  state = "running";
  resumeCalls = 0;
  audioWorklet = {
    addModule: async (_url: string): Promise<void> => undefined,
  };
  gains: FakeGainNode[] = [];
  compressors: FakeDynamicsCompressorNode[] = [];
  analysers: FakeAnalyserNode[] = [];
  bufferSources: FakeBufferSourceNode[] = [];
  /** Нижняя граница `playbackRate.minValue` у создаваемых источников:
   * старые сборки WebKit не умели отрицательную скорость (0). */
  playbackRateMin = -3.4028235e38;
  decodeHandler: ((data: ArrayBuffer) => Promise<AudioBuffer>) | null = null;

  constructor(_options?: unknown) {
    FakeAudioContext.last = this;
  }

  createMediaElementSource(): FakeNode {
    return new FakeNode();
  }

  createMediaStreamSource(_stream: MediaStream): FakeNode {
    return new FakeNode();
  }

  createMediaStreamDestination(): FakeStreamDestinationNode {
    return new FakeStreamDestinationNode();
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

  createDynamicsCompressor(): FakeDynamicsCompressorNode {
    const compressor = new FakeDynamicsCompressorNode();
    this.compressors.push(compressor);
    return compressor;
  }

  createAnalyser(): FakeAnalyserNode {
    const analyser = new FakeAnalyserNode();
    this.analysers.push(analyser);
    return analyser;
  }

  createBufferSource(): FakeBufferSourceNode {
    const source = new FakeBufferSourceNode();
    source.playbackRate.minValue = this.playbackRateMin;
    this.bufferSources.push(source);
    return source;
  }

  resume(): Promise<void> {
    this.resumeCalls += 1;
    this.state = "running";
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

  it("после возврата звук идёт, даже если iOS сама остановила фоновый элемент", () => {
    const engine = new AudioEngine();
    engine.load("blob:track-1", true);
    engine.enterBackground();
    // Система могла поставить фоновый элемент на паузу (например, при
    // блокировке экрана), но пользователь музыку не останавливал.
    background(engine).paused = true;
    background(engine).currentTime = 47;

    engine.enterForeground();

    expect(engine.hiddenMode).toBe(false);
    expect(background(engine).paused).toBe(true);
    expect(foreground(engine).paused).toBe(false);
    expect(foreground(engine).currentTime).toBe(47);
  });

  it("отклонённый фоновый play() не выводит звук из фона и повторяется", async () => {
    const timers: Array<() => void> = [];
    vi.stubGlobal("window", {
      setTimeout: (fn: () => void) => {
        timers.push(fn);
        return timers.length;
      },
    });
    const engine = new AudioEngine();
    const errors: unknown[] = [];
    engine.onError = (error) => {
      errors.push(error);
    };
    engine.load("blob:track-1", true);
    foreground(engine).currentTime = 42;
    const bg = background(engine);
    const play = vi.spyOn(bg, "play").mockRejectedValueOnce(new Error("gesture"));

    engine.enterBackground();
    await Promise.resolve();
    await Promise.resolve();

    expect(engine.hiddenMode).toBe(true);
    expect(errors).toHaveLength(0);
    expect(bg.paused).toBe(true);
    expect(play).toHaveBeenCalledTimes(1);

    // Таймер повтора поднимает тот же фоновый тракт.
    timers.splice(0).forEach((run) => run());
    expect(play).toHaveBeenCalledTimes(2);
    expect(bg.paused).toBe(false);
    expect(engine.hiddenMode).toBe(true);
  });

  it("без метаданных фоновый тракт всё равно запускается по страховочному таймеру", () => {
    const timers: Array<() => void> = [];
    vi.stubGlobal("window", {
      setTimeout: (fn: () => void) => {
        timers.push(fn);
        return timers.length;
      },
    });
    const engine = new AudioEngine();
    engine.load("blob:track-1", true);
    foreground(engine).currentTime = 12;
    background(engine).readyState = 0;

    engine.enterBackground();
    expect(background(engine).paused).toBe(true);
    expect(timers).toHaveLength(1);

    background(engine).readyState = 1;
    timers.splice(0).forEach((run) => run());

    expect(background(engine).paused).toBe(false);
    expect(background(engine).currentTime).toBe(12);
  });

  it("закрытие страницы глушит оба тракта и не даёт им ожить", () => {
    const engine = new AudioEngine();
    engine.load("blob:track-1", true);
    foreground(engine).currentTime = 42;
    engine.enterBackground();

    engine.shutdown();

    expect(engine.hiddenMode).toBe(false);
    expect(background(engine).paused).toBe(true);
    expect(foreground(engine).paused).toBe(true);
    expect(foreground(engine).getAttribute("src")).toBeNull();
    expect(background(engine).getAttribute("src")).toBeNull();
    expect(engine.playing).toBe(false);

    // pageshow после закрытия (bfcache) и случайный play() не воскрешают звук.
    engine.enterForeground();
    engine.play();
    expect(foreground(engine).paused).toBe(true);
    expect(background(engine).paused).toBe(true);
    expect(engine.playing).toBe(false);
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

describe("залипший медиаэлемент: сбой чтения при целых байтах", () => {
  /** Ошибка кодека так, как её отдаёт WebKit: свойство `error` и событие. */
  function fail(audio: FakeAudio, code = 4): void {
    audio.error = { code } as MediaError;
    audio.dispatchEvent(new Event("error"));
  }

  it("повторный load() того же трека не перезагружает играющий элемент", () => {
    const engine = new AudioEngine();
    engine.load("blob:track-1", true);
    const fg = foreground(engine);
    fg.currentTime = 25;
    const loads = vi.spyOn(fg, "load");

    engine.load("blob:track-1", false);

    expect(loads).not.toHaveBeenCalled();
    expect(fg.paused).toBe(false);
    expect(fg.currentTime).toBe(25);
  });

  it("ошибка активного элемента перезагружает его со сбросом src и с позиции", async () => {
    const engine = new AudioEngine();
    const errors: unknown[] = [];
    engine.onError = (error) => errors.push(error);
    engine.load("blob:track-1", true);
    const fg = foreground(engine);
    fg.currentTime = 7;
    const loads = vi.spyOn(fg, "load");

    fail(fg);

    // Сброс без нового blob-адреса: src снят, затем поставлен заново.
    expect(loads).toHaveBeenCalledTimes(2);
    expect(fg.getAttribute("src")).toBe("blob:track-1");
    expect(errors).toHaveLength(0);
    expect(
      diagEntries().some((entry) => entry.msg.includes("элемент залип")),
    ).toBe(true);
    await flushMicrotasks();
    expect(engine.playing).toBe(true);
    expect(fg.currentTime).toBe(7);
  });

  it("вторая ошибка того же элемента уходит в onError: повтор ограничен", () => {
    const engine = new AudioEngine();
    const errors: unknown[] = [];
    engine.onError = (error) => errors.push(error);
    engine.load("blob:track-1", true);
    const fg = foreground(engine);

    fail(fg);
    fail(fg);

    expect(errors).toHaveLength(1);
    expect((errors[0] as MediaError).code).toBe(4);
  });

  it("явный play() снова даёт одну попытку сброса", () => {
    const engine = new AudioEngine();
    const errors: unknown[] = [];
    engine.onError = (error) => errors.push(error);
    engine.load("blob:track-1", true);
    const fg = foreground(engine);
    fail(fg);
    fail(fg);
    expect(errors).toHaveLength(1);

    engine.play();
    fail(fg);

    // Кнопка Play — новый запрос пользователя: движок снова лечит элемент.
    expect(errors).toHaveLength(1);
    expect(fg.getAttribute("src")).toBe("blob:track-1");
  });

  it("ошибка неактивного элемента не сбрасывает звук переднего плана", () => {
    const engine = new AudioEngine();
    const errors: unknown[] = [];
    engine.onError = (error) => errors.push(error);
    engine.load("blob:track-1", true);
    const fg = foreground(engine);
    fg.currentTime = 30;

    fail(background(engine));

    // Фоновый элемент в тени перезагрузит `startBackground`, а играющий звук
    // не трогаем; ошибка остаётся видимой приложению.
    expect(fg.paused).toBe(false);
    expect(fg.currentTime).toBe(30);
    expect(errors).toHaveLength(1);
  });

  it("после сброса залипшего элемента декодер пробуется заново", async () => {
    setupIos();
    const engine = new AudioEngine();
    engine.unlock();
    const context = FakeAudioContext.last!;
    let decodes = 0;
    context.decodeHandler = async () => {
      decodes += 1;
      if (decodes === 1) {
        throw new Error("Load failed");
      }
      return { duration: 120 } as AudioBuffer;
    };

    engine.load("blob:track-1", true);
    await flushMicrotasks();
    expect(decodes).toBe(1);

    fail(foreground(engine));
    await flushMicrotasks();

    // Отказ декодера не «залипает» на треке: новая загрузка пробует снова.
    expect(decodes).toBe(2);
    expect(engine.playing).toBe(true);
  });

  it("лечение просит у приложения свежую blob-ссылку вместо прежней", () => {
    const engine = new AudioEngine();
    const errors: unknown[] = [];
    engine.onError = (error) => errors.push(error);
    engine.load("blob:track-1", true);
    engine.onFreshUrl = () => "blob:track-1-fresh";
    const fg = foreground(engine);

    fail(fg);

    // WebKit на iOS не открывает прежний blob-адрес второй раз — элемент
    // получает новый адрес, и оба тракта грузят уже его.
    expect(fg.getAttribute("src")).toBe("blob:track-1-fresh");
    expect(background(engine).getAttribute("src")).toBe("blob:track-1-fresh");
    expect(engine.playing).toBe(true);
    expect(errors).toHaveLength(0);

    // Свежий адрес не выдаёт бесконечный запас попыток: вторая ошибка
    // уходит в onError.
    fail(fg);
    expect(errors).toHaveLength(1);
  });

  it("отказ play() от прежней загрузки (AbortError) не считается ошибкой трека", async () => {
    const engine = new AudioEngine();
    const errors: unknown[] = [];
    engine.onError = (error) => errors.push(error);
    const fg = foreground(engine);
    let rejectPlay: (error: unknown) => void = () => undefined;
    vi.spyOn(fg, "play").mockImplementationOnce(
      () =>
        new Promise<void>((_resolve, reject) => {
          rejectPlay = reject;
        }),
    );

    engine.load("blob:track-1", true);
    // Пока прежний play() не завершился, трек успели сменить.
    engine.load("blob:track-2", true);
    rejectPlay(
      Object.assign(new Error("The operation was aborted."), {
        name: "AbortError",
      }),
    );
    await flushMicrotasks();

    expect(errors).toHaveLength(0);
    expect(
      diagEntries().some((entry) => entry.msg.includes("прерванный запуск")),
    ).toBe(true);
  });
});

describe("iOS: декодер темпа берёт байты трека из памяти", () => {
  it("decodeAudioData получает копию байтов, а не скачивает blob-ссылку", async () => {
    setupIos();
    const engine = new AudioEngine();
    engine.unlock();
    const context = FakeAudioContext.last!;
    const seen: { data: ArrayBuffer | null } = { data: null };
    context.decodeHandler = async (data) => {
      seen.data = data;
      return { duration: 120 } as AudioBuffer;
    };

    const bytes = new Uint8Array(64).fill(7).buffer;
    engine.load("blob:track-1", true, undefined, false, bytes);
    await flushMicrotasks();

    expect(seen.data?.byteLength).toBe(64);
    expect(seen.data).not.toBe(bytes);
  });

  it("байты, догруженные после сбоя fetch, дают декодеру второй шанс", async () => {
    setupIos();
    vi.stubGlobal("fetch", (url: string) => {
      if (url === "./sfx/rewind.mp3") {
        return new Promise<Response>(() => undefined);
      }
      return Promise.reject(new TypeError("Load failed"));
    });
    const engine = new AudioEngine();
    engine.unlock();
    const context = FakeAudioContext.last!;
    let decodedSize = 0;
    context.decodeHandler = async (data) => {
      decodedSize = data.byteLength;
      return { duration: 120 } as AudioBuffer;
    };

    engine.load("blob:track-1", true);
    await flushMicrotasks();
    expect(decodedSize).toBe(0);
    expect(engine.playing).toBe(true);

    const bytes = new Uint8Array(96).fill(1).buffer;
    engine.setTrackBytes(bytes);
    await flushMicrotasks();

    expect(decodedSize).toBe(96);
  });
});

describe("iOS: переключение источника и стемы", () => {
  it("loadAt переключает источник с сохранением позиции и паузы", async () => {
    setupIos();
    const engine = new AudioEngine();
    engine.unlock();
    const context = FakeAudioContext.last!;
    let decodes = 0;
    context.decodeHandler = async () => {
      decodes += 1;
      return { duration: 120 } as AudioBuffer;
    };

    engine.load("blob:mix", true);
    await flushMicrotasks();
    expect(decodes).toBe(1);
    foreground(engine).currentTime = 42;

    // Вокал: позиция ждёт метаданных, звук продолжается с 42-й секунды.
    engine.loadAt("blob:vocals", true, 42, "track", null, false);
    expect(foreground(engine).src).toBe("blob:vocals");
    expect(background(engine).src).toBe("blob:vocals");
    await flushMicrotasks();
    expect(foreground(engine).currentTime).toBe(42);
    expect(foreground(engine).paused).toBe(false);
    expect(engine.playing).toBe(true);
    // Большой WAV-стем заранее целиком не декодируется.
    expect(decodes).toBe(1);

    // Инструментал на паузе: позиция применяется, но звук не запускается.
    engine.loadAt("blob:instrumental", false, 10, "track", null, false);
    await flushMicrotasks();
    expect(foreground(engine).currentTime).toBe(10);
    expect(foreground(engine).paused).toBe(true);
    expect(engine.playing).toBe(false);
    expect(decodes).toBe(1);

    // Тот же источник: просто seek и намерение играть/пауза.
    engine.loadAt("blob:instrumental", true, 5);
    expect(foreground(engine).currentTime).toBe(5);
    expect(foreground(engine).paused).toBe(false);
    expect(engine.playing).toBe(true);
    engine.loadAt("blob:instrumental", false, 7);
    expect(foreground(engine).currentTime).toBe(7);
    expect(foreground(engine).paused).toBe(true);
  });

  it("стем декодируется по требованию при скорости не 1×", async () => {
    setupIos();
    const engine = new AudioEngine();
    engine.unlock();
    const context = FakeAudioContext.last!;
    let decodes = 0;
    context.decodeHandler = async () => {
      decodes += 1;
      return { duration: 120 } as AudioBuffer;
    };

    engine.loadAt("blob:vocals", true, 10, "track", null, false);
    await flushMicrotasks();
    expect(decodes).toBe(0);
    expect(foreground(engine).paused).toBe(false);

    engine.setRate(0.5);
    await flushMicrotasks();
    expect(decodes).toBe(1);
  });

  it("decodeForStems отдаёт декодеру копию байтов, не трогая текущий трек", async () => {
    setupIos();
    const engine = new AudioEngine();
    engine.unlock();
    const context = FakeAudioContext.last!;
    const decoder = { duration: 60 } as AudioBuffer;
    const seen: ArrayBuffer[] = [];
    context.decodeHandler = async (data) => {
      seen.push(data);
      return seen.length === 1 ? ({ duration: 120 } as AudioBuffer) : decoder;
    };

    engine.load("blob:track-1", true);
    await flushMicrotasks();
    const bytes = new Uint8Array(64).fill(3).buffer;
    const buffer = await engine.decodeForStems(bytes);

    expect(buffer).toBe(decoder);
    expect(seen).toHaveLength(2);
    expect(seen[1].byteLength).toBe(64);
    expect(seen[1]).not.toBe(bytes);
    // Текущий источник и намерение играть не изменились.
    expect(foreground(engine).src).toBe("blob:track-1");
    expect(engine.playing).toBe(true);
  });

  it("decodeForStems без Web Audio сообщает об ошибке", async () => {
    const engine = new AudioEngine();
    engine.unlock();
    expect(engine.ready).toBe(false);
    await expect(engine.decodeForStems(new ArrayBuffer(8))).rejects.toThrow(
      "Web Audio недоступен",
    );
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

function makeStream(): {
  stream: MediaStream;
  stop: ReturnType<typeof vi.fn>;
} {
  const stop = vi.fn();
  const track = {
    stop,
    getSettings: () => ({ channelCount: 1 }),
  };
  const stream = {
    getTracks: () => [track],
    getAudioTracks: () => [track],
  } as unknown as MediaStream;
  return { stream, stop };
}

function setupRecording(
  getUserMedia?: (constraints?: MediaStreamConstraints) => Promise<MediaStream>,
  mimes: string[] = ["audio/mp4"],
): {
  engine: AudioEngine;
  context: FakeAudioContext;
  audioSession: { type: string };
} {
  FakeMediaRecorder.supported = mimes;
  FakeMediaRecorder.last = null;
  FakeAudioWorkletNode.last = null;
  FakeAudioContext.last = null;
  const audioSession = { type: "playback" };
  vi.stubGlobal("navigator", {
    userAgent: "Mozilla/5.0",
    maxTouchPoints: 0,
    mediaDevices: {
      getUserMedia: vi.fn(getUserMedia ?? (async () => makeStream().stream)),
    },
    audioSession,
  });
  vi.stubGlobal("window", {
    setTimeout: () => 0,
    AudioContext: FakeAudioContext,
  });
  // Бесшовный луп перемотки декодируется в фоне — не даём ему завершиться,
  // чтобы тест записи не шумел предупреждением об офлайне.
  vi.stubGlobal("fetch", () => new Promise<Response>(() => undefined));
  vi.stubGlobal("MediaRecorder", FakeMediaRecorder);
  vi.stubGlobal("AudioWorkletNode", FakeAudioWorkletNode);
  const engine = new AudioEngine();
  engine.unlock();
  return { engine, context: FakeAudioContext.last!, audioSession };
}

describe("запись с микрофона", () => {
  it("пишет M4A, применяет регуляторы «ЗАПИСЬ» и отдаёт файл в ленту", async () => {
    const { stream, stop } = makeStream();
    const { engine, context, audioSession } = setupRecording(async () => stream);
    engine.setRecordLevels([0.25, 0.75]);
    const baseGains = context.gains.length;

    await engine.startRecording();

    expect(engine.recording).toBe(true);
    expect(audioSession.type).toBe("play-and-record");
    const recorder = FakeMediaRecorder.last!;
    expect(recorder.mimeType).toBe("audio/mp4");
    expect(recorder.audioBitsPerSecond).toBe(128_000);
    expect(recorder.state).toBe("recording");

    // Первые GainNode записи — моно-свёртка входа, подъём моно до стерео с
    // предусилением микрофона, дальше ручки каналов.
    const fold = context.gains[baseGains];
    const input = context.gains[baseGains + 1];
    const left = context.gains[baseGains + 2];
    const right = context.gains[baseGains + 3];
    expect(fold.channelCount).toBe(1);
    expect(fold.channelCountMode).toBe("explicit");
    expect(fold.channelInterpretation).toBe("speakers");
    expect(fold.gain.value).toBeCloseTo(RECORD_MONO_FOLD_GAIN, 10);
    expect(fold.connections[0]?.destination).toBe(input);
    expect(input.channelCount).toBe(2);
    expect(input.channelCountMode).toBe("explicit");
    expect(input.channelInterpretation).toBe("speakers");
    expect(input.gain.value).toBeCloseTo(RECORD_PREAMP_GAIN, 10);
    expect(left.gain.value).toBeCloseTo(0.25, 10);
    expect(right.gain.value).toBeCloseTo(0.75, 10);
    // Вход сводится в моно, поднимается в стерео, затем лимитер и splitter.
    const limiter = context.compressors[0];
    expect(limiter).toBeDefined();
    expect(input.connections[0]?.destination).toBe(limiter);
    expect(limiter.threshold.value).toBeLessThan(0);
    expect(limiter.ratio.value).toBeGreaterThan(1);
    const splitter = limiter.connections[0]?.destination;
    expect(splitter).toBeDefined();
    expect(splitter!.connections.map((entry) => entry.output)).toEqual([0, 1]);
    expect(splitter!.connections[0].destination).toBe(left);
    expect(splitter!.connections[1].destination).toBe(right);

    engine.setRecordLevels([0.5, 0.4]);
    expect(left.gain.value).toBeCloseTo(0.5, 10);
    expect(right.gain.value).toBeCloseTo(0.4, 10);

    // Граф записи обязан иметь тихий выход в destination: иначе WebKit не
    // тянет его и MediaRecorder/анализаторы получают тишину.
    const monitor = context.gains[baseGains + 4];
    expect(monitor.gain.value).toBe(0);
    expect(monitor.connections.map((entry) => entry.destination)).toContain(
      context.destination,
    );
    const recorderMerger = context.analysers[2].connections[0]?.destination;
    expect(recorderMerger).toBeDefined();
    expect(
      recorderMerger!.connections.map((entry) => entry.destination),
    ).toContain(monitor);
    expect(
      recorderMerger!.connections.some(
        (entry) => entry.destination instanceof FakeStreamDestinationNode,
      ),
    ).toBe(true);

    // Анализаторы записи идут после двух анализаторов воспроизведения.
    context.analysers[2].dataValue = 0.5;
    context.analysers[3].dataValue = 0.25;
    const [vuLeft, vuRight] = engine.recordVu();
    expect(vuLeft).toBeGreaterThan(0.1);
    expect(vuRight).toBeGreaterThan(0);
    expect(vuLeft).toBeGreaterThan(vuRight);

    const result = await engine.stopRecording();
    expect(result).not.toBeNull();
    expect(result!.mime).toBe("audio/mp4");
    expect(result!.blob.size).toBeGreaterThan(0);
    expect(engine.recording).toBe(false);
    expect(stop).toHaveBeenCalled();
    expect(audioSession.type).toBe("playback");
  });

  it("возобновляет AudioContext после разрешения микрофона и при прерывании", async () => {
    const { stream } = makeStream();
    let resumesAtMic = -1;
    const { engine, context } = setupRecording(async () => {
      const ctx = FakeAudioContext.last!;
      resumesAtMic = ctx.resumeCalls;
      // iOS прерывает контекст, когда активируется захват микрофона.
      ctx.state = "suspended";
      return stream;
    });

    await engine.startRecording();
    expect(resumesAtMic).toBeGreaterThan(0);
    expect(context.resumeCalls).toBeGreaterThan(resumesAtMic);
    expect(context.state).toBe("running");

    context.state = "suspended";
    engine.recordVu();
    await flushMicrotasks();
    expect(context.state).toBe("running");

    await engine.stopRecording();
  });

  it("Stop во время ожидания микрофона отменяет запуск и отпускает дорожку", async () => {
    let resolveStream!: (value: MediaStream) => void;
    const getUserMedia = vi.fn(
      () =>
        new Promise<MediaStream>((resolve) => {
          resolveStream = resolve;
        }),
    );
    const { engine, audioSession } = setupRecording(getUserMedia);

    const starting = engine.startRecording();
    await flushMicrotasks();
    expect(getUserMedia).toHaveBeenCalledTimes(1);
    expect(engine.recording).toBe(true);

    const stopped = await engine.stopRecording();
    expect(stopped).toBeNull();
    expect(engine.recording).toBe(false);

    const { stream, stop } = makeStream();
    resolveStream(stream);
    await expect(starting).rejects.toBeInstanceOf(RecordCancelledError);
    expect(stop).toHaveBeenCalled();
    expect(audioSession.type).toBe("playback");
  });

  it("без M4A пишет WAV через AudioWorklet", async () => {
    const { stream } = makeStream();
    const { engine } = setupRecording(async () => stream, []);
    const originalCreate = URL.createObjectURL;
    const originalRevoke = URL.revokeObjectURL;
    let created = 0;
    URL.createObjectURL = () => {
      created += 1;
      return "blob:nota-worklet";
    };
    URL.revokeObjectURL = () => undefined;
    try {
      await engine.startRecording();
      expect(engine.recording).toBe(true);
      expect(FakeMediaRecorder.last).toBeNull();
      expect(created).toBe(1);
      const worklet = FakeAudioWorkletNode.last!;
      expect(worklet.name).toBe("nota-capture");
      worklet.port.onmessage?.({
        data: new Float32Array([0.5, -0.5, 0.25, -0.25]),
      } as MessageEvent);
      const result = await engine.stopRecording();
      expect(result).not.toBeNull();
      expect(result!.mime).toBe("audio/wav");
      expect(result!.blob.type).toBe("audio/wav");
      expect(result!.duration).toBeCloseTo(2 / 44_100, 6);
      const bytes = new Uint8Array(await result!.blob.arrayBuffer());
      expect(new TextDecoder().decode(bytes.slice(0, 4))).toBe("RIFF");
      expect(new TextDecoder().decode(bytes.slice(8, 12))).toBe("WAVE");
      expect(bytes.length).toBe(44 + 8);
    } finally {
      URL.createObjectURL = originalCreate;
      URL.revokeObjectURL = originalRevoke;
    }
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

describe("iOS: скретч «винила» переменной скоростью буфера", () => {
  it("ведёт тот же буфер скоростью руки и не перезапускает его на seek", async () => {
    setupIos();
    const engine = new AudioEngine();
    engine.unlock();
    const context = FakeAudioContext.last!;
    context.decodeHandler = async () => ({ duration: 120 }) as AudioBuffer;
    engine.load("blob:track-1", true);
    await flushMicrotasks();
    engine.setVinylMode(true);
    foreground(engine).currentTime = 10;

    // Рука берёт пластинку на 10-й секунде: звук переезжает на буфер.
    engine.setVinylScratch(true, 10);
    expect(context.bufferSources).toHaveLength(1);
    const source = context.bufferSources[0];
    expect(source.started?.offset).toBeCloseTo(10, 10);
    expect(source.playbackRate.value).toBeCloseTo(1, 10);
    expect(foreground(engine).paused).toBe(true);
    expect(foreground(engine).playbackRate).toBe(1);
    expect(engine.playing).toBe(true);

    // Палец погнал вперёд: звук идёт скоростью 2× того же источника.
    engine.setScratchRate(2);
    expect(source.playbackRate.value).toBeCloseTo(2, 10);
    context.currentTime = 1;
    // Тик досылки позиции лишь уточняет учёт — источник не перезапущен.
    engine.seek(12);
    expect(context.bufferSources).toHaveLength(1);
    expect(source.stopped).toBe(false);
    expect(engine.currentTime).toBeCloseTo(12, 10);

    // Разворот назад: знак скорости разворачивает чтение буфера.
    engine.setScratchRate(-1.5);
    expect(source.playbackRate.value).toBeCloseTo(-1.5, 10);
    context.currentTime = 3;
    engine.seek(9);
    expect(context.bufferSources).toHaveLength(1);
    expect(engine.currentTime).toBeCloseTo(9, 10);

    // Рука замерла: скорость 0, звук стоит на месте, источник жив.
    engine.setScratchRate(0);
    expect(source.playbackRate.value).toBe(0);
    context.currentTime = 4;
    expect(engine.currentTime).toBeCloseTo(9, 10);

    // Отпустила рядом с позицией источника: тот же буфер едет дальше с 1×,
    // без перезапуска-щелчка.
    engine.setVinylScratch(false);
    engine.seek(9.05);
    expect(context.bufferSources).toHaveLength(1);
    expect(source.stopped).toBe(false);
    expect(source.playbackRate.value).toBeCloseTo(1, 10);
    expect(engine.playing).toBe(true);
    expect(engine.playbackRate).toBeCloseTo(1, 10);
    context.currentTime = 5;
    expect(engine.currentTime).toBeCloseTo(10.05, 10);

    // Далёкий seek в обычном режиме по-прежнему перезапускает буфер.
    engine.currentTime = 60;
    expect(source.stopped).toBe(true);
    expect(context.bufferSources).toHaveLength(2);
    expect(context.bufferSources[1].started?.offset).toBeCloseTo(60, 10);
  });

  it("ждёт декодер: буфер подхватывает руку, как только готов", async () => {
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
    foreground(engine).currentTime = 5;

    engine.setVinylScratch(true, 5);
    engine.setScratchRate(2);
    // Буфера ещё нет: элемент играет на 1×, скорость запомнена.
    expect(context.bufferSources).toHaveLength(0);
    expect(foreground(engine).paused).toBe(false);
    expect(foreground(engine).playbackRate).toBe(1);

    releaseDecode({ duration: 120 } as AudioBuffer);
    await flushMicrotasks();
    expect(context.bufferSources).toHaveLength(1);
    const source = context.bufferSources[0];
    expect(source.started?.offset).toBeCloseTo(5, 10);
    expect(source.playbackRate.value).toBeCloseTo(2, 10);
    expect(foreground(engine).paused).toBe(true);
    expect(foreground(engine).playbackRate).toBe(1);
    expect(engine.playing).toBe(true);
  });

  it("без обратной скорости в WebKit назад не пускает (скорость 0)", async () => {
    setupIos();
    const engine = new AudioEngine();
    engine.unlock();
    const context = FakeAudioContext.last!;
    context.playbackRateMin = 0;
    context.decodeHandler = async () => ({ duration: 120 }) as AudioBuffer;
    engine.load("blob:track-1", true);
    await flushMicrotasks();
    engine.setVinylMode(true);
    foreground(engine).currentTime = 10;

    engine.setVinylScratch(true, 10);
    const source = context.bufferSources[0];
    engine.setScratchRate(2);
    expect(source.playbackRate.value).toBeCloseTo(2, 10);
    engine.setScratchRate(-3);
    expect(source.playbackRate.value).toBe(0);
    context.currentTime = 1;
    // Учёт позиции не уезжает назад вместе с «замершей» пластинкой.
    expect(engine.currentTime).toBeCloseTo(10, 10);
  });

  it("у кромки буфера душит скорость, а onended посреди скретча не кончает трек", async () => {
    setupIos();
    const engine = new AudioEngine();
    let ended = 0;
    engine.onEnded = () => {
      ended += 1;
    };
    engine.unlock();
    const context = FakeAudioContext.last!;
    context.decodeHandler = async () => ({ duration: 120 }) as AudioBuffer;
    engine.load("blob:track-1", true);
    await flushMicrotasks();
    engine.setVinylMode(true);
    foreground(engine).currentTime = 119.99;

    engine.setVinylScratch(true, 119.99);
    const source = context.bufferSources[0];
    // Источник стартует с позиции руки (не с нуля), чуть не доезжая кромки.
    expect(source.started?.offset).toBeCloseTo(119.98, 10);
    expect(source.playbackRate.value).toBeCloseTo(0.5, 5);
    engine.setScratchRate(4);
    expect(source.playbackRate.value).toBeCloseTo(0.5, 5);

    // Даже если источник всё же завершился, скретч не конец трека.
    source.onended?.();
    expect(ended).toBe(0);
    expect(engine.playing).toBe(false);
    engine.setScratchRate(1);
    expect(context.bufferSources).toHaveLength(2);
    expect(context.bufferSources[1].started?.offset).toBeCloseTo(119.98, 10);
    expect(engine.playing).toBe(true);
    expect(ended).toBe(0);
  });

  it("без буфера скретч по-прежнему двигает элемент seek'ом", async () => {
    setupIos();
    const engine = new AudioEngine();
    engine.unlock();
    const context = FakeAudioContext.last!;
    context.decodeHandler = async () => {
      throw new Error("decoder failed");
    };
    engine.load("blob:track-1", true);
    await flushMicrotasks();
    engine.setVinylMode(true);
    foreground(engine).currentTime = 10;

    engine.setVinylScratch(true, 10);
    engine.setScratchRate(-2);
    engine.seek(8);
    expect(context.bufferSources).toHaveLength(0);
    expect(foreground(engine).playbackRate).toBe(1);
    expect(foreground(engine).currentTime).toBeCloseTo(8, 10);
  });
});

describe("DJ-вертушка: отдельный голос текущего трека мимо общей громкости", () => {
  it("звучит в обход громкости трека, скорость и громкость независимы", async () => {
    setupIos();
    const engine = new AudioEngine();
    engine.unlock();
    const context = FakeAudioContext.last!;
    const buffer = { duration: 120 } as AudioBuffer;
    context.decodeHandler = async () => buffer;
    // Гейн создаётся в unlock четвертым: left, right, master, dj.
    const djGain = context.gains[3];
    expect(djGain.connections.map((link) => link.destination)).toContain(
      context.destination,
    );
    expect(djGain.connections.map((link) => link.destination)).not.toContain(
      context.gains[2],
    );
    expect(engine.djVolume).toBeCloseTo(0.7, 10);

    // Общая громкость трека на нуле — DJ-голос от неё не зависит.
    engine.setVolume(0);
    expect(engine.volume).toBe(0);
    engine.load("blob:track-1", true);
    await flushMicrotasks();
    expect(context.bufferSources).toHaveLength(0);
    foreground(engine).currentTime = 42;
    const mainBefore = engine.currentTime;
    expect(mainBefore).toBeCloseTo(42, 10);

    engine.setDjScratch(true, 42);
    expect(context.bufferSources).toHaveLength(1);
    const source = context.bufferSources[0];
    expect(source.buffer).toBe(buffer);
    expect(source.loop).toBe(false);
    expect(source.started).toEqual({ when: 0, offset: 42 });
    expect(source.connections[0].destination).toBe(djGain);
    // Основной трек не сдвигается и продолжает играть на месте.
    expect(foreground(engine).paused).toBe(false);
    expect(foreground(engine).playbackRate).toBe(1);
    expect(foreground(engine).currentTime).toBeCloseTo(42, 10);
    expect(engine.currentTime).toBeCloseTo(mainBefore, 10);
    // До первой команды скорости голос стоит и молчит.
    expect(source.playbackRate.value).toBe(0);
    expect(djGain.gain.value).toBe(0);

    // Скорость руки ведёт и тон, и громкость (не громче 1×).
    engine.setDjScratchRate(2);
    expect(source.playbackRate.value).toBeCloseTo(2, 10);
    expect(djGain.gain.value).toBeCloseTo(0.7, 10);
    engine.setDjScratchRate(0.5);
    expect(source.playbackRate.value).toBeCloseTo(0.5, 10);
    expect(djGain.gain.value).toBeCloseTo(0.35, 10);

    // Разворот руки читается назад (если WebKit умеет отрицательный rate).
    engine.setDjScratchRate(-2);
    expect(source.playbackRate.value).toBeCloseTo(-2, 10);
    expect(djGain.gain.value).toBeCloseTo(0.7, 10);

    // Громкость DJ своя: бегунок трека её не меняет.
    engine.setDjVolume(0.25);
    expect(engine.volume).toBe(0);
    expect(engine.djVolume).toBeCloseTo(0.25, 10);
    expect(djGain.gain.value).toBeCloseTo(0.25, 10);
    engine.setVolume(0.9);
    expect(djGain.gain.value).toBeCloseTo(0.25, 10);
    expect(engine.volume).toBeCloseTo(0.9, 10);
    engine.setDjVolume(7);
    expect(engine.djVolume).toBe(1);
    engine.setDjVolume(0.25);

    // Предел скорости ±8 и защита от нечислового значения.
    engine.setDjScratchRate(100);
    expect(source.playbackRate.value).toBeCloseTo(8, 10);
    expect(djGain.gain.value).toBeCloseTo(0.25, 10);
    engine.setDjScratchRate(Number.NaN);
    expect(source.playbackRate.value).toBe(0);
    expect(djGain.gain.value).toBe(0);

    // Отпускание: короткий хвост и стоп источника, команды скорости больше
    // не действуют.
    engine.setDjScratchRate(1);
    engine.setDjScratch(false);
    expect(source.stopped).toBe(true);
    expect(djGain.gain.value).toBe(0);
    engine.setDjScratchRate(3);
    expect(source.playbackRate.value).toBe(0);

    // Следующий захват запускает новый голос с текущей позиции трека.
    engine.setDjScratch(true, 50);
    expect(context.bufferSources).toHaveLength(2);
    expect(context.bufferSources[1].loop).toBe(false);
    expect(context.bufferSources[1].started?.offset).toBeCloseTo(50, 10);
  });

  it("ждёт декодер трека и запоминает скорость до старта источника", async () => {
    setupIos();
    const engine = new AudioEngine();
    engine.unlock();
    const context = FakeAudioContext.last!;
    let releaseDecode!: (buffer: AudioBuffer) => void;
    context.decodeHandler = () =>
      new Promise<AudioBuffer>((resolve) => {
        releaseDecode = resolve;
      });
    engine.setDjVolume(0.5);
    engine.load("blob:track-1", true);
    engine.setDjScratch(true, 5);
    engine.setDjScratchRate(3);
    await flushMicrotasks();
    expect(context.bufferSources).toHaveLength(0);

    releaseDecode({ duration: 120 } as AudioBuffer);
    await flushMicrotasks();
    expect(context.bufferSources).toHaveLength(1);
    const source = context.bufferSources[0];
    expect(source.loop).toBe(false);
    expect(source.started?.offset).toBeCloseTo(5, 10);
    expect(source.playbackRate.value).toBeCloseTo(3, 10);
    expect(context.gains[3].gain.value).toBeCloseTo(0.5, 10);
  });

  it("на старом WebKit захват сразу назад стартует источник на нуле", async () => {
    setupIos();
    const engine = new AudioEngine();
    engine.unlock();
    const context = FakeAudioContext.last!;
    context.playbackRateMin = 0;
    context.decodeHandler = async () => ({ duration: 120 }) as AudioBuffer;
    engine.load("blob:track-1", true);
    await flushMicrotasks();
    engine.setDjScratch(true, 10);
    engine.setDjScratchRate(-3);
    expect(context.bufferSources).toHaveLength(1);
    expect(context.bufferSources[0].playbackRate.value).toBe(0);
    expect(context.gains[3].gain.value).toBe(0);
  });

  it("без обратной скорости в WebKit назад молчит; пауза глушит голос", async () => {
    setupIos();
    const engine = new AudioEngine();
    engine.unlock();
    const context = FakeAudioContext.last!;
    context.playbackRateMin = 0;
    context.decodeHandler = async () => ({ duration: 120 }) as AudioBuffer;
    engine.load("blob:track-1", true);
    await flushMicrotasks();
    engine.setDjScratch(true, 10);
    expect(context.bufferSources).toHaveLength(1);
    const source = context.bufferSources[0];
    engine.setDjScratchRate(-2);
    expect(source.playbackRate.value).toBe(0);
    expect(context.gains[3].gain.value).toBe(0);

    engine.setDjScratchRate(1);
    expect(source.playbackRate.value).toBeCloseTo(1, 10);
    expect(context.gains[3].gain.value).toBeCloseTo(0.7, 10);
    engine.pause();
    expect(source.stopped).toBe(true);
    expect(context.gains[3].gain.value).toBe(0);
    expect(engine.djVolume).toBeCloseTo(0.7, 10);
    expect(foreground(engine).paused).toBe(true);
  });

  it("у кромок трека душит скорость и не сдвигает основной трек", async () => {
    setupIos();
    const engine = new AudioEngine();
    engine.unlock();
    const context = FakeAudioContext.last!;
    context.decodeHandler = async () => ({ duration: 120 }) as AudioBuffer;
    engine.load("blob:track-1", true);
    await flushMicrotasks();
    foreground(engine).currentTime = 119.99;
    const mainBefore = engine.currentTime;

    engine.setDjScratch(true, 119.99);
    expect(context.bufferSources).toHaveLength(1);
    const source = context.bufferSources[0];
    // Голос стартует с позиции руки, чуть не доезжая кромки, и не зациклен.
    expect(source.started?.offset).toBeCloseTo(119.98, 10);
    expect(source.loop).toBe(false);
    engine.setDjScratchRate(4);
    expect(source.playbackRate.value).toBeCloseTo(0.5, 5);
    expect(context.gains[3].gain.value).toBeCloseTo(0.35, 5);
    expect(engine.currentTime).toBeCloseTo(mainBefore, 10);
    expect(foreground(engine).paused).toBe(false);
    expect(foreground(engine).currentTime).toBeCloseTo(119.99, 10);

    // У начала трека назад скорость тоже душится до нуля.
    engine.setDjScratch(false);
    engine.setDjScratch(true, 0);
    const startSource = context.bufferSources[1];
    engine.setDjScratchRate(-4);
    expect(startSource.playbackRate.value).toBe(0);
    expect(context.gains[3].gain.value).toBe(0);
  });

  it("смена трека снимает прежний голос и берёт буфер нового", async () => {
    setupIos();
    const engine = new AudioEngine();
    engine.unlock();
    const context = FakeAudioContext.last!;
    const first = { duration: 100 } as AudioBuffer;
    const second = { duration: 80 } as AudioBuffer;
    let calls = 0;
    context.decodeHandler = async () => {
      calls += 1;
      return calls === 1 ? first : second;
    };
    engine.load("blob:track-1", true);
    await flushMicrotasks();
    engine.setDjScratch(true, 10);
    const firstSource = context.bufferSources[0];
    expect(firstSource.buffer).toBe(first);

    engine.load("blob:track-2", true);
    expect(firstSource.stopped).toBe(true);
    await flushMicrotasks();
    engine.setDjScratch(true, 30);
    expect(context.bufferSources).toHaveLength(2);
    const secondSource = context.bufferSources[1];
    expect(secondSource.buffer).toBe(second);
    expect(secondSource.started?.offset).toBeCloseTo(30, 10);
  });
});

