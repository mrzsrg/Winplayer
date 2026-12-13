//! Звуковой тракт «Ноты» в браузере.
//!
//! Мастер — обычный `<audio>`: он переживает блокировку экрана и не глушится
//! переключателем «Без звука» на iPhone (Web Audio глушится, поэтому звук
//! идёт через медиаэлемент, а граф отвечает только за СШП и VU).
//!
//! Цепочка: element → high shelf 2 кГц (кривая СШП) → splitter →
//! GainNode каналов I/II → анализаторы VU → merger → выход.

import { describeError, diagLog } from "./diag";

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

// Баллистика метра VU — точный перенос `update_meter` из wp-audio/tone/dsp.rs:
// RMS блока, шумовой порог −50 дБFS и экспоненциальные attack/release.
// Именно она делает стрелку тяжёлой, как у механического индикатора;
// «сырой» пик окна анализатора дёргается и в Windows так не выглядит.
const METER_ATTACK_SECONDS = 0.03;
const METER_RELEASE_SECONDS = 0.35;
const METER_GATE_RMS = 0.003_162_3;
/** Размер блока RMS (DECODE_BLOCK_FRAMES в wp-audio). */
const METER_BLOCK_SAMPLES = 1024;

/** Сколько копий `rewind.mp3` склеиваем в WAV-луп. */
const REWIND_LOOP_COPIES = 8;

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
  /** Сглаженные показания метра (линейный RMS 0..1), как `meter_l/r` в wp-audio. */
  private meter: [number, number] = [0, 0];
  private meterTime = 0;
  /** WAV-луп перемотки: MP3 с `loop` на WebKit щёлкает на стыке. */
  private rewindUrl: string | null = null;
  private buildingRewind = false;

  onError: ((error: unknown) => void) | null = null;

  constructor() {
    const element = new Audio();
    element.preload = "auto";
    element.setAttribute("playsinline", "");
    element.setAttribute("webkit-playsinline", "");
    element.addEventListener("error", () => {
      const mediaError = element.error;
      if (!mediaError) {
        return;
      }
      // При быстром переключении треков ошибка может прийти от прежнего
      // файла: элемент уже перешёл на новый src. Сообщить о ней — значит
      // напугать пользователя «форматом» у файла, который играет нормально.
      if (this.currentUrl !== null && element.currentSrc !== this.currentUrl) {
        diagLog("warn", "звук: ошибка старого файла пропущена", {
          code: mediaError.code,
          currentSrc: element.currentSrc,
          expected: this.currentUrl,
        });
        return;
      }
      this.onError?.(mediaError);
    });
    this.element = element;
    this.rewind = new Audio("./sfx/rewind.mp3");
    this.rewind.loop = true;
    this.rewind.volume = 0.85;
    // Без preload iOS держит элемент небуферизованным: первый запуск
    // перемотки захлёбывается загрузкой и обрывается.
    this.rewind.preload = "auto";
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
        diagLog("warn", "звук: Web Audio недоступен — без СШП и метра");
        return;
      }
      try {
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
        // Готовим бесшовный луп перемотки заранее: decodeAudioData работает
        // и без запущенного контекста, а к первому нажатию FF/REW WAV уже будет.
        void this.buildSeamlessRewind();
      } catch (error) {
        // На iOS граф может не построениться при нехватке памяти. Дека
        // продолжает работать: звук идёт напрямую через элемент.
        diagLog("error", "звук: граф не построен", describeError(error));
        this.context = null;
      }
    }
    void this.context?.resume();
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

  /** Загружает трек; `url` — blob-ссылка, созданная библиотекой. Пустой
   * `url` сбрасывает элемент: лента пуста или файл повреждён. */
  load(url: string, autoplay: boolean): void {
    this.unlock();
    if (url === "") {
      // src="" Safari понимает как ошибку — без нового src просто сбрасываем.
      if (this.currentUrl !== null) {
        this.currentUrl = null;
        this.element.removeAttribute("src");
        this.element.load();
      }
      return;
    }
    if (this.currentUrl !== url) {
      this.currentUrl = url;
      this.element.src = url;
      this.element.load();
      diagLog("info", "звук: трек загружен", { url });
      // Как в wp-audio: старые показания индикаторов не должны «залипать».
      this.meter = [0, 0];
      this.meterTime = 0;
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
      promise.catch((error: unknown) => {
        diagLog("warn", "звук: воспроизведение отклонено", describeError(error));
        this.onError?.(error);
      });
    }
  }

  /** Поднимает Web Audio-граф после того, как iOS подвесила его при
   * сворачивании или прервал звонок. На уже работающем контексте resume()
   * — no-op, поэтому вызывать безопасно из visibilitychange/pageshow. */
  resumeContext(): void {
    if (this.context) {
      void this.context.resume();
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

  /**
   * Показания VU-метра (0..1, линейный RMS) — перенос цепочки wp-audio:
   * RMS блока 1024 сэмплов → гейт −50 дБFS → экспоненциальные
   * attack 30 мс / release 350 мс. Дальше приложение переводит в дБ
   * (`vuLevel`) и сглаживает стрелку (`smoothVuDt`), как `tick_nota`.
   */
  vu(): [number, number] {
    if (!this.analysers || !this.buffers || !this.context) {
      return [0, 0];
    }
    const now = this.context.currentTime;
    const dt =
      this.meterTime === 0 ? 1 / 60 : Math.min(0.25, now - this.meterTime);
    this.meterTime = now;
    const attack = Math.exp(-dt / METER_ATTACK_SECONDS);
    const release = Math.exp(-dt / METER_RELEASE_SECONDS);
    const [left, right] = this.analysers;
    const [bufferLeft, bufferRight] = this.buffers;
    left.getFloatTimeDomainData(bufferLeft);
    right.getFloatTimeDomainData(bufferRight);
    // Баллистика метра — накопитель с состоянием: новый показатель обязан
    // записаться в this.meter, иначе каждый кадр считается от нуля и
    // стрелка следует за сырым RMS (низко и дёргано) вместо плавного
    // интегрирования, как meter_l/r в wp-audio.
    const nextLeft = this.updateMeter(
      this.meter[0],
      rmsTail(bufferLeft, METER_BLOCK_SAMPLES),
      attack,
      release,
    );
    const nextRight = this.updateMeter(
      this.meter[1],
      rmsTail(bufferRight, METER_BLOCK_SAMPLES),
      attack,
      release,
    );
    this.meter = [nextLeft, nextRight];
    return [nextLeft, nextRight];
  }

  /** `update_meter` из wp-audio/tone/dsp.rs, один к переносу. */
  private updateMeter(
    previous: number,
    value: number,
    attack: number,
    release: number,
  ): number {
    const gated = value < METER_GATE_RMS ? 0 : value;
    if (gated >= previous) {
      return previous * attack + gated * (1 - attack);
    }
    return Math.max(previous * release, gated);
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
    this.unlock();
    // Seek до загрузки бросает элемент в очередь и на iOS рвёт запуск.
    if (this.rewind.readyState > 0) {
      this.rewind.currentTime = 0;
    }
    void this.rewind.play().catch(() => undefined);
  }

  stopRewind(): void {
    this.rewind.pause();
    if (this.rewind.readyState > 0) {
      this.rewind.currentTime = 0;
    }
  }

  /**
   * Бесшовный луп перемотки. `loop` у MP3 на WebKit щёлкает и рвёт звук на
   * стыке (кодек добавляет padding), а rodio в Windows заворачивает сэмплы
   * точно. Поэтому декодируем `rewind.mp3`, склеиваем несколько копий в
   * WAV (PCM16 — без кодекового мусора) и отдаём элементу его: WAV
   * зацикливается чисто, а длинная петля делает стык недостижимым.
   */
  private async buildSeamlessRewind(): Promise<void> {
    if (this.rewindUrl || this.buildingRewind || !this.context) {
      return;
    }
    this.buildingRewind = true;
    try {
      const response = await fetch("./sfx/rewind.mp3");
      const decoded = await this.context.decodeAudioData(
        await response.arrayBuffer(),
      );
      const blob = encodeWav(decoded, REWIND_LOOP_COPIES);
      this.rewindUrl = URL.createObjectURL(blob);
      this.rewind.src = this.rewindUrl;
      this.rewind.load();
    } catch (error) {
      console.warn("rewind loop", error);
    } finally {
      this.buildingRewind = false;
    }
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

/** RMS последних `block` сэмплов окна анализатора. */
function rmsTail(buffer: Float32Array, block: number): number {
  const start = Math.max(0, buffer.length - block);
  let sum = 0;
  for (let index = start; index < buffer.length; index += 1) {
    const sample = buffer[index];
    sum += sample * sample;
  }
  return Math.sqrt(sum / (buffer.length - start));
}

/** WAV PCM16 из декодированного буфера, склеенного `copies` раз. */
function encodeWav(buffer: AudioBuffer, copies: number): Blob {
  const channels = Math.min(2, buffer.numberOfChannels);
  const frames = buffer.length * copies;
  const sampleRate = buffer.sampleRate;
  const bytes = 44 + frames * channels * 2;
  const view = new DataView(new ArrayBuffer(bytes));
  const text = (offset: number, value: string) => {
    for (let index = 0; index < value.length; index += 1) {
      view.setUint8(offset + index, value.charCodeAt(index));
    }
  };
  text(0, "RIFF");
  view.setUint32(4, bytes - 8, true);
  text(8, "WAVE");
  text(12, "fmt ");
  view.setUint32(16, 16, true);
  view.setUint16(20, 1, true);
  view.setUint16(22, channels, true);
  view.setUint32(24, sampleRate, true);
  view.setUint32(28, sampleRate * channels * 2, true);
  view.setUint16(32, channels * 2, true);
  view.setUint16(34, 16, true);
  text(36, "data");
  view.setUint32(40, frames * channels * 2, true);
  const data: Float32Array[] = [];
  for (let channel = 0; channel < channels; channel += 1) {
    data.push(buffer.getChannelData(channel));
  }
  let offset = 44;
  for (let copy = 0; copy < copies; copy += 1) {
    for (let frame = 0; frame < buffer.length; frame += 1) {
      for (let channel = 0; channel < channels; channel += 1) {
        const sample = Math.max(-1, Math.min(1, data[channel][frame]));
        view.setInt16(offset, sample < 0 ? sample * 0x8000 : sample * 0x7fff, true);
        offset += 2;
      }
    }
  }
  return new Blob([view.buffer], { type: "audio/wav" });
}
