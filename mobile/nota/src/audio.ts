//! Звуковой тракт «Ноты» в браузере.
//!
//! Мастер — обычный `<audio>`: он переживает блокировку экрана и не глушится
//! переключателем «Без звука» на iPhone (Web Audio глушится, поэтому звук
//! идёт через медиаэлемент, а граф отвечает только за СШП и VU).
//!
//! Цепочка: element → high shelf 2 кГц (кривая СШП) → splitter →
//! GainNode каналов I/II → анализаторы VU → merger → выход.

export type EffectName = "pressed" | "stop" | "on_powered_btn" | "off_powered_btn";

const EFFECT_FILES: EffectName[] = [
  "pressed",
  "stop",
  "on_powered_btn",
  "off_powered_btn",
];

/** Ослабление СШП на полной глубине, дБ (NOISE_MAX_DB в wp-audio). */
const NOISE_MAX_DB = 10;
const NOISE_SHELF_HZ = 2000;

export class AudioEngine {
  readonly element: HTMLAudioElement;
  private readonly rewind: HTMLAudioElement;
  private readonly effects = new Map<EffectName, HTMLAudioElement[]>();
  private context: AudioContext | null = null;
  private filter: BiquadFilterNode | null = null;
  private gains: [GainNode, GainNode] | null = null;
  private analysers: [AnalyserNode, AnalyserNode] | null = null;
  private buffers: [Float32Array<ArrayBuffer>, Float32Array<ArrayBuffer>] | null =
    null;
  private levels: [number, number] = [1, 1];
  private noise = { on: false, level: 1 };
  private rate = 1;
  private currentUrl: string | null = null;

  onError: ((error: unknown) => void) | null = null;

  constructor() {
    const element = new Audio();
    element.preload = "auto";
    element.setAttribute("playsinline", "");
    element.setAttribute("webkit-playsinline", "");
    element.addEventListener("error", () => {
      if (element.error) {
        this.onError?.(element.error);
      }
    });
    this.element = element;
    this.rewind = new Audio("./sfx/rewind.mp3");
    this.rewind.loop = true;
    this.rewind.volume = 0.85;
    for (const name of EFFECT_FILES) {
      const pool: HTMLAudioElement[] = [];
      for (let copy = 0; copy < 2; copy += 1) {
        const audio = new Audio(`./sfx/${name}.mp3`);
        audio.preload = "auto";
        audio.volume = 0.8;
        pool.push(audio);
      }
      this.effects.set(name, pool);
    }
  }

  /** Создаёт граф в жесте пользователя: iOS не даёт это сделать позже. */
  unlock(): void {
    if (!this.context) {
      const Ctor =
        window.AudioContext ??
        (window as unknown as { webkitAudioContext?: typeof AudioContext })
          .webkitAudioContext;
      if (!Ctor) {
        return;
      }
      const context = new Ctor({ latencyHint: "interactive" });
      const source = context.createMediaElementSource(this.element);
      const filter = context.createBiquadFilter();
      filter.type = "highshelf";
      filter.frequency.value = NOISE_SHELF_HZ;
      filter.gain.value = 0;
      const splitter = context.createChannelSplitter(2);
      const merger = context.createChannelMerger(2);
      const left = context.createGain();
      const right = context.createGain();
      const analyserLeft = context.createAnalyser();
      const analyserRight = context.createAnalyser();
      analyserLeft.fftSize = 2048;
      analyserRight.fftSize = 2048;
      source.connect(filter);
      filter.connect(splitter);
      splitter.connect(left, 0);
      splitter.connect(right, 1);
      left.connect(analyserLeft);
      right.connect(analyserRight);
      analyserLeft.connect(merger, 0, 0);
      analyserRight.connect(merger, 0, 1);
      merger.connect(context.destination);
      this.context = context;
      this.filter = filter;
      this.gains = [left, right];
      this.analysers = [analyserLeft, analyserRight];
      this.buffers = [
        new Float32Array(analyserLeft.fftSize),
        new Float32Array(analyserRight.fftSize),
      ];
      this.applyGains();
      this.applyNoise();
    }
    void this.context.resume();
  }

  get ready(): boolean {
    return this.context !== null;
  }

  get playing(): boolean {
    return !this.element.paused && !this.element.ended;
  }

  get duration(): number {
    const value = this.element.duration;
    return Number.isFinite(value) ? value : 0;
  }

  get currentTime(): number {
    return this.element.currentTime || 0;
  }

  set currentTime(value: number) {
    try {
      this.element.currentTime = value;
    } catch {
      // Метаданные ещё не пришли — позиция применится при следующем seek.
    }
  }

  /** Загружает трек; `url` — blob-ссылка, созданная библиотекой. */
  load(url: string, autoplay: boolean): void {
    this.unlock();
    if (this.currentUrl !== url) {
      this.currentUrl = url;
      this.element.src = url;
      this.element.load();
    }
    this.element.playbackRate = this.rate;
    this.applyPitchMode();
    if (autoplay) {
      this.play();
    }
  }

  play(): void {
    this.unlock();
    const promise = this.element.play();
    if (promise) {
      promise.catch((error: unknown) => this.onError?.(error));
    }
  }

  pause(): void {
    this.element.pause();
  }

  seek(seconds: number): void {
    this.currentTime = Math.max(0, seconds);
  }

  /** Скорость ленты: 19 → 1.0, 9 → 0.5 (на октаву ниже, как в оригинале). */
  setRate(rate: number): void {
    this.rate = rate;
    this.element.playbackRate = rate;
    this.applyPitchMode();
  }

  setChannelLevels(levels: [number, number]): void {
    this.levels = [levels[0], levels[1]];
    this.applyGains();
  }

  setNoiseReduction(on: boolean, level: number): void {
    this.noise = { on, level: Math.min(1, Math.max(0, level)) };
    this.applyNoise();
  }

  /** Пиковые уровни каналов 0..1 для стрелок VU. */
  vu(): [number, number] {
    if (!this.analysers || !this.buffers) {
      return [0, 0];
    }
    const [left, right] = this.analysers;
    const [bufferLeft, bufferRight] = this.buffers;
    left.getFloatTimeDomainData(bufferLeft);
    right.getFloatTimeDomainData(bufferRight);
    return [peak(bufferLeft), peak(bufferRight)];
  }

  playEffect(name: EffectName): void {
    const pool = this.effects.get(name);
    if (!pool) {
      return;
    }
    const audio = pool.find((item) => item.paused) ?? pool[0];
    audio.currentTime = 0;
    void audio.play().catch(() => undefined);
  }

  startRewind(): void {
    this.rewind.currentTime = 0;
    void this.rewind.play().catch(() => undefined);
  }

  stopRewind(): void {
    this.rewind.pause();
    this.rewind.currentTime = 0;
  }

  private applyGains(): void {
    if (!this.gains || !this.context) {
      return;
    }
    const now = this.context.currentTime;
    this.gains[0].gain.setTargetAtTime(this.levels[0], now, 0.01);
    this.gains[1].gain.setTargetAtTime(this.levels[1], now, 0.01);
  }

  private applyNoise(): void {
    if (!this.filter || !this.context) {
      return;
    }
    const gain = this.noise.on ? -NOISE_MAX_DB * this.noise.level : 0;
    this.filter.gain.setTargetAtTime(gain, this.context.currentTime, 0.01);
  }

  private applyPitchMode(): void {
    // Без этого Safari сохраняет тон и «9,53 см/с» звучит как обычная запись.
    const element = this.element as HTMLAudioElement & {
      preservesPitch?: boolean;
      webkitPreservesPitch?: boolean;
    };
    if ("preservesPitch" in element) {
      element.preservesPitch = false;
    }
    if ("webkitPreservesPitch" in element) {
      element.webkitPreservesPitch = false;
    }
  }
}

function peak(buffer: Float32Array): number {
  let value = 0;
  for (let index = 0; index < buffer.length; index += 1) {
    const sample = Math.abs(buffer[index]);
    if (sample > value) {
      value = sample;
    }
  }
  return value;
}
