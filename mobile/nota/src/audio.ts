//! Звуковой тракт «Ноты» в браузере.
//!
//! Два медиаэлемента на один и тот же трек:
//!
//! * `element` — передний план: he → high shelf 2 кГц (кривая СШП) →
//!   splitter → GainNode каналов I/II → анализаторы VU → merger → выход.
//!   Граф даёт СШП и стрелки, но iOS приостанавливает `AudioContext` при
//!   сворачивании — и всё, что через него идёт, замолкает.
//! * `background` — фон: обычный `<audio>` без графа. Установленная PWA
//!   играет такой элемент и с заблокированным экраном (iOS 15.4+), пока
//!   Media Session активна.
//!
//! При `document.hidden` звук переезжает на `background` (позиция и скорость
//! переносятся), при возврате — обратно на `element`. `createMediaElementSource`
//! необратим, поэтому элемент приходится дублировать, а не отключать.
//!
//! Ограничение WebKit на iPhone: до Safari 27 смена `playbackRate` у
//! медиаэлемента, подключённого к `AudioContext` через
//! `createMediaElementSource`, искажает или глушит звук (WebKit #240405).
//! Поэтому на iOS `this.element` в графе всегда остаётся на скорости 1, а
//! не-1 темп (строуб «винила», скорость 9, живая перемотка) играет
//! декодированный через `decodeAudioData` трек в `AudioBufferSourceNode`,
//! подключённый к тому же фильтру СШП и тракту VU. Пока буфер декодируется
//! или трек слишком длинный для памяти, элемент продолжает звучать на 1×,
//! так что регулировка строуба не обрывает звук.
//!
//! Скретч «винила» на iOS ведёт тот же буферный источник, но не seek'ами:
//! его `playbackRate` плавно уходит в знаковую скорость руки (0 — пластинка
//! замерла, минус — назад), поэтому звук тянется за пальцем без ступенек.
//! Отрицательная скорость есть не во всех сборках WebKit — если
//! `AudioParam.minValue >= 0`, назад источник не пускается (скорость
//! зажимается в 0), а без готового буфера остаётся прежний seek по позиции.

import { describeError, diagLog } from "./diag";
import { STEM_SAMPLE_RATE } from "./stem-core";
import { VINYL_SCRATCH_RATE_MAX } from "./vinyl";

export type EffectName =
  | "pressed"
  | "stop"
  | "on_powered_btn"
  | "off_powered_btn"
  | "vinyl_btn";

const EFFECT_FILES: EffectName[] = [
  "pressed",
  "stop",
  "on_powered_btn",
  "off_powered_btn",
  "vinyl_btn",
];

/** Ослабление СШП на полной глубине, дБ (NOISE_MAX_DB в wp-audio). */
const NOISE_MAX_DB = 10;
const NOISE_SHELF_HZ = 2000;

/** Ожидание метаданных фонового элемента, прежде чем играть без них. */
const BACKGROUND_METADATA_FALLBACK_MS = 700;
/** Повторы `play()` фонового тракта, если iOS отклонила первый запуск. */
const BACKGROUND_RETRY_LIMIT = 3;
const BACKGROUND_RETRY_MS = 400;
/** Сколько раз перезагружаем медиаэлемент, залипший с ошибкой на том же
 * URL. Ошибка кодека на самом деле может быть сбоем WebKit: одна повторная
 * загрузка со сбросом лечит его, а настоящий неподдерживаемый файл всё равно
 * дойдёт до `onError` и журнала. */
const MEDIA_RETRY_LIMIT = 1;

// Баллистика метра VU — точный перенос `update_meter` из wp-audio/tone/dsp.rs:
// RMS блока, шумовой порог −50 дБFS и экспоненциальные attack/release.
// Именно она делает стрелку тяжёлой, как у механического индикатора;
// «сырой» пик окна анализатора дёргается и в Windows так не выглядит.
const METER_ATTACK_SECONDS = 0.03;
const METER_RELEASE_SECONDS = 0.35;
const METER_GATE_RMS = 0.003_162_3;
/** Размер блока RMS (DECODE_BLOCK_FRAMES в wp-audio). */
const METER_BLOCK_SAMPLES = 1024;

/**
 * Компенсация −6 дБ при сведении стерео-входа к моно (0.5·(L+R)).
 *
 * WebKit на iPhone отдаёт «стерео»-шину микрофона, где сигнал есть только
 * в одном канале, а второй пустой. Сведение в моно с множителем 2 сохраняет
 * уровень одиночного активного канала и позволяет продублировать его в оба
 * канала ленты и VU.
 */
export const RECORD_MONO_FOLD_GAIN = 2;

/**
 * Предусиление микрофона до регуляторов «ЗАПИСЬ», раз (+12 дБ).
 *
 * На iPhone WebKit отдаёт сырой микрофон без системного усиления: при
 * выключенных AGC/шумодаве речи «прямо в микрофон» едва хватало на треть
 * шкалы VU, а запись получалась тихой. Усиление стоит после моно-свёртки и
 * до splitter, поэтому его видят и VU, и оба канала записи; регуляторы
 * «ЗАПИСЬ» по-прежнему плавно ослабляют сигнал от этого уровня до нуля.
 */
export const RECORD_PREAMP_GAIN = 4;
/** Порог лимитера записи, дБFS: близкие к микрофону пики не срезаются. */
const RECORD_LIMITER_THRESHOLD_DB = -3;
const RECORD_LIMITER_RATIO = 20;
const RECORD_LIMITER_ATTACK = 0.003;
const RECORD_LIMITER_RELEASE = 0.15;

/** Сколько копий `rewind.mp3` склеиваем в WAV-луп. */
const REWIND_LOOP_COPIES = 8;

/** Пределы буфера для смены темпа на iOS: длинный трек в PCM-памяти
 * (10 минут стерео ≈ 100 МБ) на телефоне лучше не декодировать — такой
 * трек продолжит играть на 1× обычным элементом без обрыва звука. */
const BUFFER_MAX_SECONDS = 10 * 60;
const BUFFER_MAX_BYTES = 64 * 1024 * 1024;

/** Скретч «винила»: сглаживание `playbackRate` буфера, с. Сигнал скорости
 * приходит каждый кадр (≈60 Гц); экспонента сглаживает ступеньки команд,
 * чтобы WebKit не перестраивал скорость рывками на быстрых движениях. */
const SCRATCH_RATE_SMOOTHING = 0.012;
/** Скретч «винила»: запас у краёв буфера, с. У самой кромки скорость руки
 * душится, чтобы источник не доехал до конца (или нуля) и `onended` не
 * оборвал воспроизведение посреди скретча. */
const SCRATCH_EDGE_MARGIN = 0.005;
/** Скретч «винила»: за сколько секунд до кромки буфера скорость начинает
 * душиться (≈два кадра). */
const SCRATCH_EDGE_HORIZON = 0.03;
/** Скретч «винила»: допустимое расхождение позиции при «склейке» после
 * отпускания, с. Если рука ушла дальше, источник перезапускается точно. */
const SCRATCH_RELEASE_GLUE_SECONDS = 0.25;

/** DJ-вертушка: отдельный голос скретча читает буфер текущего трека с
 * позиции захвата и переменной скоростью руки, не трогая основной вывод.
 * Сглаживание и клампы у кромок — как у `ScratchVoice` в
 * `crates/wp-audio/src/scratch.rs` и основного скретча «винила». */
const DJ_RATE_SMOOTHING = 0.012;
const DJ_GAIN_RAMP_SEC = 0.003;
const DJ_VOLUME_DEFAULT = 0.7;
/** Сколько секунд держим затухающий голос DJ после отпускания пластинки. */
const DJ_RELEASE_TAIL_SEC = 0.05;

/** iPhone/iPad (включая iPadOS в режиме настольного UA). */
function isIosWebKit(): boolean {
  if (typeof navigator === "undefined") {
    return false;
  }
  const ua = navigator.userAgent ?? "";
  if (/iP(hone|ad|od)/.test(ua)) {
    return true;
  }
  return (
    /Macintosh/.test(ua) &&
    ((navigator as Navigator & { maxTouchPoints?: number }).maxTouchPoints ??
      0) > 1
  );
}

/** Итог записи с микрофона: готовый файл, MIME и длительность. */
export interface RecordingResult {
  blob: Blob;
  mime: string;
  duration: number;
}

/** Запуск записи отменён (Stop/выключение питания до готовности микрофона). */
export class RecordCancelledError extends Error {
  constructor() {
    super("запись отменена");
    this.name = "RecordCancelledError";
  }
}

type RecordRoute = "m4a" | "wav";

interface RecordSession {
  route: RecordRoute;
  stream: MediaStream;
  nodes: AudioNode[];
  leftGain: GainNode;
  rightGain: GainNode;
  leftAnalyser: AnalyserNode;
  rightAnalyser: AnalyserNode;
  buffers: [Float32Array<ArrayBuffer>, Float32Array<ArrayBuffer>];
  recorder: MediaRecorder | null;
  recorderChunks: Blob[];
  worklet: AudioWorkletNode | null;
  workletChunks: Int16Array<ArrayBuffer>[];
  workletFrames: number;
  startedAt: number;
  error: unknown;
  stopped: boolean;
}

/** Процессор AudioWorklet для запасной записи WAV: шлёт PCM-кадры в main. */
const CAPTURE_WORKLET_NAME = "nota-capture";
const CAPTURE_WORKLET_SOURCE = `
class NotaCaptureProcessor extends AudioWorkletProcessor {
  process(inputs) {
    const input = inputs[0];
    if (!input || input.length === 0) return true;
    const left = input[0];
    if (!left) return true;
    const right = input[1] || left;
    const frames = left.length;
    const out = new Float32Array(frames * 2);
    for (let i = 0; i < frames; i += 1) {
      out[i * 2] = left[i] || 0;
      out[i * 2 + 1] = right[i] || 0;
    }
    this.port.postMessage(out, [out.buffer]);
    return true;
  }
}
registerProcessor(${JSON.stringify(CAPTURE_WORKLET_NAME)}, NotaCaptureProcessor);
`;

/** MIME для записи AAC/M4A: основной формат на iPhone — audio/mp4. */
function pickM4aMime(): string | null {
  if (typeof MediaRecorder === "undefined") {
    return null;
  }
  if (typeof MediaRecorder.isTypeSupported !== "function") {
    return null;
  }
  for (const mime of ["audio/mp4", "audio/mp4;codecs=mp4a.40.2"]) {
    try {
      if (MediaRecorder.isTypeSupported(mime)) {
        return mime;
      }
    } catch {
      // Некоторые сборки бросают на незнакомом codec — пробуем следующий.
    }
  }
  return null;
}

export class AudioEngine {
  /** Передний план: элемент, подключённый к Web Audio (СШП и VU). */
  readonly element: HTMLAudioElement;
  /** Фон: обычный `<audio>` вне графа — iOS не глушит его при сворачивании. */
  readonly background: HTMLAudioElement;
  private readonly rewind: HTMLAudioElement;
  private readonly effects = new Map<EffectName, HTMLAudioElement[]>();
  private context: AudioContext | null = null;
  private filter: BiquadFilterNode | null = null;
  /** Общая громкость графа: `volume` самого медиаэлемента WebKit на iOS
   * игнорирует (особенно после `createMediaElementSource`), поэтому уровень
   * бегунка применяется отдельным GainNode перед выходом. */
  private masterGain: GainNode | null = null;
  /** Громкость DJ-вертушки: отдельная от общей громкости плеера (0..1). */
  private djVolumeValue = DJ_VOLUME_DEFAULT;
  /** Голос DJ-вертушки: GainNode идёт напрямую в `destination`, мимо
   * `masterGain`, поэтому бегунок основного винила его не глушит. */
  private djGain: GainNode | null = null;
  private djScratchSource: AudioBufferSourceNode | null = null;
  /** Затухающий хвост прошлого голоса DJ: доживает до stop() и отключается. */
  private djScratchTail: AudioBufferSourceNode | null = null;
  private djScratchActive = false;
  private djScratchReleasing = false;
  /** Целевая знаковая скорость руки DJ (доли 1×, ±8). */
  private djScratchRate = 0;
  /** Применённая скорость голоса DJ (с клампами у кромок) и якорь позиции. */
  private djRate = 0;
  /** Позиция голоса DJ в текущем треке (с) и время начала её учёта. */
  private djPosition = 0;
  private djStartedAt = 0;
  /** Уровень громкости голоса DJ от скорости руки. */
  private djScratchGain = 0;
  private gains: [GainNode, GainNode] | null = null;
  private analysers: [AnalyserNode, AnalyserNode] | null = null;
  private buffers: [Float32Array<ArrayBuffer>, Float32Array<ArrayBuffer>] | null =
    null;
  private levels: [number, number] = [1, 1];
  private noise = { on: false, level: 1 };
  private rate = 1;
  /** Винил-режим: темп задаёт ручка строуба, а не скорости «Ноты». */
  private vinylMode = false;
  /** Множитель темпа от ручки строуба (1.0 — норма, ±8 %). */
  private pitch = 1;
  /** Ускорение живой перемотки «винила»: 10× на удержании NEXT, 1 — обычный
   * темп. Умножается на базовый темп (`pitch` в винил-режиме). */
  private seekBoost = 1;
  /** Идёт скретч «винила» (палец на бороздках): на iOS звук ведёт буферный
   * источник переменной скоростью (см. `setScratchRate`), а seek лишь
   * запоминает позицию. */
  private vinylScratchActive = false;
  /** Скорость скретча относительно 1× (секунд трека за секунду, знак —
   * направление): её шлёт приложение каждый кадр, пока палец на бороздках. */
  private scratchRate = 0;
  /** Звук скретча уже ведёт буферный источник (переменный playbackRate). */
  private scratchDriven = false;
  /** Позиция в руке (с): уходит в буфер, когда он станет готов. */
  private scratchPosition = 0;
  /** Пластинку только что отпустили: первый seek после скретча не
   * перезапускает источник, а «приклеивает» учёт позиции к руке. */
  private scratchRelease = false;
  /** Общая громкость: одна на оба плеера (бегунок на «виниле»). */
  private masterVolume = 1;
  private currentUrl: string | null = null;
  /** iOS-обход WebKit: графовый элемент не меняет playbackRate. */
  private readonly iosPitchSafe = isIosWebKit();
  private decodedUrl: string | null = null;
  private decodedBuffer: AudioBuffer | null = null;
  private decodeInFlight: string | null = null;
  private decodeFailed: string | null = null;
  /** Декодер отказался из-за длины трека: это не сбой, повторно не пробуем
   * даже когда подоспеют байты в памяти. */
  private decodeSkipped: string | null = null;
  private decodeToken = 0;
  /** Байты текущего трека в памяти: декодер берёт их вместо `fetch`
   * blob-ссылки, который на iOS падает с «Load failed». */
  private currentBytes: ArrayBuffer | null = null;
  /** Разрешено ли заранее декодировать текущий источник целиком для
   * скорости/скретча. Для стемов (большие WAV) декодер запускается только
   * по необходимости — при скорости не 1× или скретче «винила». */
  private decodeAllowed = true;
  /** Передний план сейчас играет буфером (а не медиаэлементом). */
  private bufferRoute = false;
  private bufferSource: AudioBufferSourceNode | null = null;
  private bufferPlaying = false;
  /** Позиция буфера на якоре `bufferStartedAt` (секунды трека). */
  private bufferOffset = 0;
  private bufferStartedAt = 0;
  private bufferRate = 1;
  /** Фоновый тракт включён: страница скрыта, звук должен идти через него. */
  private backgroundActive = false;
  /** Какой трек уже загружен в фоновый элемент. */
  private backgroundUrl: string | null = null;
  /** Позиция, ожидающая метаданных фонового элемента. */
  private backgroundPending: { position: number; play: boolean } | null = null;
  /** Сколько раз уже перезапускали отклонённый фоновый `play()`. */
  private backgroundRetries = 0;
  /** Позиция, с которой передний элемент должен продолжить после возврата. */
  private foregroundPending: number | null = null;
  /** Позиция на момент переключения тракта — пока новый не готов. */
  private fallbackTime = 0;
  /** Приложение хочет играть. Не совпадает с `paused`: iOS может сама
   * приостановить элемент при уходе в фон, а звук при этом нужно отдать
   * фоновому тракту. */
  private wantedPlay = false;
  /** Сколько раз уже перезагружали залипший медиаэлемент на этом треке. */
  private mediaRetries = 0;
  /** Сглаженные показания метра (линейный RMS 0..1), как `meter_l/r` в wp-audio. */
  private meter: [number, number] = [0, 0];
  private meterTime = 0;
  /** WAV-луп перемотки: MP3 с `loop` на WebKit щёлкает на стыке. */
  private rewindUrl: string | null = null;
  private buildingRewind = false;
  /** Уровни регуляторов «ЗАПИСЬ» каналов I/II (0..1). */
  private recordLevels: [number, number] = [1, 1];
  private recordSession: RecordSession | null = null;
  private recordPending = false;
  /** Сколько записей сейчас финализируется (M4A дописывает хвост асинхронно). */
  private recordFinalizing = 0;
  private recordToken = 0;
  private recordMeter: [number, number] = [0, 0];
  private recordMeterTime = 0;
  /** Когда последний раз просили iOS возобновить контекст во время записи. */
  private recordResumeAt = 0;

  onError: ((error: unknown) => void) | null = null;
  onEnded: (() => void) | null = null;
  onTimeUpdate: (() => void) | null = null;
  onLoadedMetadata: (() => void) | null = null;
  /** Сбой уже начавшейся записи (MediaRecorder.onerror): приложение снимет REC. */
  onRecordError: ((error: unknown) => void) | null = null;
  /** Даёт свежую blob-ссылку на текущий трек при самолечении элемента: WebKit
   * на iOS открывает blob-адрес в медиаэлементе один раз, и повторная
   * загрузка того же адреса после смены трека даёт MediaError 4. Если колбэк
   * не задан (тесты), перезагрузка идёт по прежнему адресу. */
  onFreshUrl: (() => string) | null = null;

  constructor() {
    this.element = this.createElement("auto");
    // «metadata» — чтобы метаданные пришли до запуска: позиция восстанавливается
    // seek-ом, а не слышимым прыжком с начала трека.
    this.background = this.createElement("metadata");
    this.applyPitchMode(this.element);
    this.applyPitchMode(this.background);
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

  /** Элемент активного тракта: события и позиция читаются с него. */
  get activeElement(): HTMLAudioElement {
    return this.backgroundActive ? this.background : this.element;
  }

  /** Звук сейчас идёт фоновым трактом (страница скрыта). */
  get hiddenMode(): boolean {
    return this.backgroundActive;
  }

  private createElement(preload: "auto" | "metadata"): HTMLAudioElement {
    const audio = new Audio();
    audio.preload = preload;
    audio.setAttribute("playsinline", "");
    audio.setAttribute("webkit-playsinline", "");
    audio.addEventListener("error", () => {
      const mediaError = audio.error;
      if (!mediaError) {
        return;
      }
      // При быстром переключении треков ошибка может прийти от прежнего
      // файла: элемент уже перешёл на новый src. Сообщить о ней — значит
      // напугать пользователя «форматом» у файла, который играет нормально.
      if (this.currentUrl !== null && audio.currentSrc !== this.currentUrl) {
        diagLog("warn", "звук: ошибка старого файла пропущена", {
          code: mediaError.code,
          currentSrc: audio.currentSrc,
          expected: this.currentUrl,
          background: audio === this.background,
        });
        return;
      }
      // WebKit «залипает» на blob-ссылке: элемент отдаёт код 4 и больше не
      // грузит тот же src, хотя байты в IndexedDB целы (журнал: «файл
      // читается, формат не открылся»). Сброс элемента со сбросом src лечит
      // такой сбой без новой blob-ссылки; повтор ограничен, чтобы настоящий
      // неподдерживаемый файл дошёл до `onError`.
      if (
        this.currentUrl !== null &&
        audio === this.activeElement &&
        (mediaError.code === 3 || mediaError.code === 4) &&
        this.mediaRetries < MEDIA_RETRY_LIMIT
      ) {
        this.mediaRetries += 1;
        diagLog("warn", "звук: элемент залип — перезагрузка трека", {
          code: mediaError.code,
          attempt: this.mediaRetries,
          background: audio === this.background,
          url: this.currentUrl,
        });
        // Свежий blob-адрес, если приложение умеет его дать: повторная
        // загрузка прежнего адреса на iOS обычно падает снова.
        const fresh = this.onFreshUrl ? this.onFreshUrl() : this.currentUrl;
        this.load(
          fresh,
          this.wantedPlay,
          undefined,
          true,
          this.currentBytes,
          true,
        );
        return;
      }
      this.onError?.(mediaError);
    });
    audio.addEventListener("ended", () => {
      // Конец трека засчитываем только активному тракту: пока один элемент
      // глушится при переключении, второй может доиграть хвост.
      if (audio !== this.activeElement) {
        return;
      }
      this.wantedPlay = false;
      this.onEnded?.();
    });
    audio.addEventListener("timeupdate", () => {
      if (audio !== this.activeElement) {
        return;
      }
      this.onTimeUpdate?.();
    });
    audio.addEventListener("loadedmetadata", () => {
      if (audio === this.background) {
        this.flushBackground();
      }
      if (
        audio === this.element &&
        this.foregroundPending !== null &&
        !this.backgroundActive
      ) {
        const position = this.foregroundPending;
        this.foregroundPending = null;
        this.setPosition(audio, position);
        this.bufferOffset = position;
        // Пауза во время загрузки (в т.ч. из фона) не должна запускать звук
        // после метаданных: позиция применена, но играем только по намерению.
        if (this.wantedPlay) {
          this.startForeground(position);
        }
      }
      if (audio === this.activeElement) {
        this.onLoadedMetadata?.();
      }
    });
    return audio;
  }

  /** Создаёт граф в жесте пользователя: iOS не даёт это сделать позже. */
  unlock(): void {
    // Во время записи сессия уже `play-and-record`: не сбиваем её обратно в
    // playback, если трек загружается/переключается посреди записи.
    if (!this.recording) {
      this.usePlaybackSession();
    }
    if (!this.context) {
      const Ctor =
        window.AudioContext ??
        (window as unknown as { webkitAudioContext?: typeof AudioContext })
          .webkitAudioContext;
      if (!Ctor) {
        diagLog("warn", "звук: Web Audio недоступен — без СШП и метра");
        return;
      }
      // Пока граф ещё не подключён, элемент мог получить скорость не 1
      // (например, 9,53 см/с до первого жеста). Возвращаем 1 до создания
      // MediaElementSource, чтобы WebKit не унаследовал сломанный темп.
      if (this.iosPitchSafe && this.element.playbackRate !== 1) {
        this.element.playbackRate = 1;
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
        const master = context.createGain();
        master.gain.value = this.masterVolume;
        const dj = context.createGain();
        dj.gain.value = 0;
        dj.connect(context.destination);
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
        merger.connect(master);
        master.connect(context.destination);
        this.context = context;
        this.filter = filter;
        this.masterGain = master;
        this.djGain = dj;
        this.gains = [left, right];
        this.analysers = [analyserLeft, analyserRight];
        this.buffers = [
          new Float32Array(analyserLeft.fftSize),
          new Float32Array(analyserRight.fftSize),
        ];
        this.applyGains();
        this.applyNoise();
        this.applyRate();
        if (this.djScratchActive) {
          this.ensureDecoded(this.currentUrl, true);
          this.startDjScratchVoice();
        }
        if (
          this.wantsDecodedBuffer() &&
          this.currentUrl !== null &&
          !this.backgroundActive
        ) {
          this.ensureDecoded(this.currentUrl);
        }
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
    if (!this.backgroundActive && this.bufferRoute) {
      return this.bufferPlaying;
    }
    const audio = this.activeElement;
    return !audio.paused && !audio.ended;
  }

  get duration(): number {
    if (
      !this.backgroundActive &&
      this.bufferRoute &&
      this.decodedBuffer !== null
    ) {
      return this.decodedBuffer.duration;
    }
    const audio = this.activeElement;
    const value = audio.duration;
    if (Number.isFinite(value) && value > 0) {
      return value;
    }
    // Фоновый элемент мог ещё не получить метаданные — длительность у того же
    // трека уже известна переднему.
    const other = audio === this.background ? this.element : this.background;
    const fallback = other.duration;
    return Number.isFinite(fallback) && fallback > 0 ? fallback : 0;
  }

  get playbackRate(): number {
    if (this.iosPitchSafe && this.context && !this.backgroundActive) {
      return this.targetRate();
    }
    return this.activeElement.playbackRate || (this.vinylMode ? this.pitch : this.rate);
  }

  /** Общая громкость плеера (0..1): её ставит бегунок «винила». */
  get volume(): number {
    return this.masterVolume;
  }

  get currentTime(): number {
    if (this.foregroundPending !== null && !this.backgroundActive) {
      return this.foregroundPending;
    }
    if (
      this.backgroundActive &&
      (this.backgroundPending !== null || this.backgroundUrl !== this.currentUrl)
    ) {
      return this.fallbackTime;
    }
    if (!this.backgroundActive && this.bufferRoute) {
      return this.bufferPositionNow();
    }
    return this.activeElement.currentTime || 0;
  }

  set currentTime(value: number) {
    const position = Math.max(0, Number.isFinite(value) ? value : 0);
    this.fallbackTime = position;
    if (this.backgroundPending) {
      this.backgroundPending.position = position;
      return;
    }
    // Фоновый элемент ещё не получил src — позиция применится при запуске.
    if (
      this.backgroundActive &&
      this.backgroundUrl !== this.currentUrl
    ) {
      return;
    }
    if (this.backgroundActive) {
      this.setPosition(this.background, position);
      return;
    }
    if (this.foregroundPending !== null) {
      this.foregroundPending = position;
      this.setPosition(this.element, position);
      return;
    }
    // Скретч «винила» на iOS: звук уже идёт за рукой переменной скоростью
    // буфера (см. `setScratchRate`), поэтому seek здесь — только позиция для
    // учёта: перезапуск источника на каждом тике и был бы «ступеньками».
    // Пока декодер не готов, позиция хотя бы пишется в элемент.
    if (this.iosPitchSafe && this.vinylScratchActive && this.wantedPlay) {
      this.scratchPosition = position;
      if (this.canUseDecodedBuffer()) {
        if (!this.scratchDriven && this.enterScratchVoice()) {
          this.applyScratchRate(this.scratchRate);
        }
        return;
      }
      this.ensureDecoded(this.currentUrl, true);
    }
    if (this.bufferRoute && this.canUseDecodedBuffer()) {
      // После скретча источник ещё играет: если рука отпустила пластинку
      // рядом с его фактической позицией, не перезапускаем (перезапуск —
      // щелчок), а только синхронизируем учёт позиции и возвращаем темп.
      const glued = this.scratchRelease && this.glueScratchRelease(position);
      this.scratchRelease = false;
      if (!glued) {
        this.seekBuffer(position);
      }
      return;
    }
    this.scratchRelease = false;
    this.setPosition(this.element, position);
  }

  /** Загружает трек во оба элемента; `url` — blob-ссылка из библиотеки.
   * Пустой `url` сбрасывает деку: лента пуста или файл повреждён.
   * `name` — имя трека для журнала: по одним blob-ссылкам журнал не
   * сопоставить с ошибками, и разбирать его приходится по uuid.
   * `force` — перезагрузить и тот же `url`: так лечится залипший в WebKit
   * медиаэлемент, когда ссылка на месте, а внутри элемента уже ошибка.
   * `bytes` — содержимое трека в памяти: декодер темпа возьмёт его вместо
   * `fetch` blob-ссылки.
   * `keepRetries` — не сбрасывать счётчик самолечения: свежий адрес того же
   * трека не должен выдавать бесконечный запас попыток.
   * `decode` — разрешить заранее декодировать трек целиком для темпа и
   * скретча: большие WAV-стемы так не декодируются, только по необходимости. */
  load(
    url: string,
    autoplay: boolean,
    name?: string,
    force = false,
    bytes: ArrayBuffer | null = null,
    keepRetries = false,
    decode = true,
  ): void {
    this.unlock();
    if (url === "") {
      // src="" Safari понимает как ошибку — без нового src просто сбрасываем.
      if (this.currentUrl !== null) {
        this.currentUrl = null;
        this.mediaRetries = 0;
        this.currentBytes = null;
        this.decodeAllowed = true;
        this.resetBufferState();
        for (const audio of [this.element, this.background]) {
          audio.removeAttribute("src");
          audio.load();
        }
        this.backgroundUrl = null;
        this.backgroundPending = null;
        this.foregroundPending = null;
      }
      return;
    }
    let started = false;
    const sameUrl = this.currentUrl === url;
    // Элемент мог залипнуть с ошибкой от прошлой загрузки (WebKit помнит её
    // для того же src): тогда тот же URL перезагружается со сбросом. Просто
    // повторный `load()` того же трека элемент не трогает — иначе
    // перезагрузка обрывала бы уже идущее воспроизведение (перемотка).
    const stale = sameUrl && (force || this.elementStale());
    // Позиция для продолжения после перезагрузки залипшего элемента:
    // ошибка кодека приходит на старте, но и посреди трека бывает.
    const resumeAt = sameUrl || keepRetries ? this.currentTime : 0;
    if (sameUrl && !stale) {
      // Тот же трек и элемент здоров: оставляем загрузку как есть.
      if (bytes && !this.currentBytes) {
        this.currentBytes = bytes;
      }
    } else {
      this.currentUrl = url;
      if (!sameUrl && !keepRetries) {
        this.mediaRetries = 0;
      }
      this.resetBufferState();
      this.currentBytes = bytes;
      // Самолечение перезагружает тот же источник — сохраняем его политику
      // декодирования (стемы не должны внезапно начать декодироваться целиком).
      this.decodeAllowed = keepRetries ? this.decodeAllowed : decode;
      // Оба элемента грузят один и тот же трек. Фоновому хватает метаданных:
      // так при сворачивании позиция восстанавливается seek-ом сразу, ещё до
      // того, как iOS подвесит JavaScript вкладки, а не «дождётся событий».
      this.backgroundUrl = url;
      for (const audio of [this.element, this.background]) {
        this.assignSource(audio, url);
      }
      if ((sameUrl || keepRetries) && resumeAt > 0 && !this.backgroundActive) {
        // После перезагрузки элемента возвращаем звук на прежнее место:
        // метаданные новых ещё не пришли, поэтому позиция ждёт их события.
        this.fallbackTime = resumeAt;
        this.bufferOffset = resumeAt;
        this.foregroundPending = resumeAt;
      }
      if (this.backgroundActive) {
        this.startBackground(resumeAt, autoplay);
        started = true;
      } else {
        this.backgroundPending = null;
      }
      diagLog("info", "звук: трек загружен", {
        url,
        name: name ?? "",
        background: this.backgroundActive,
      });
      // Как в wp-audio: старые показания индикаторов не должны «залипать».
      this.meter = [0, 0];
      this.meterTime = 0;
    }
    this.applyRate();
    if (
      this.wantsDecodedBuffer() &&
      this.context &&
      this.currentUrl !== null &&
      !this.backgroundActive
    ) {
      // Прогреваем декодирование сразу: к первому движению строуба буфер уже
      // готов и звук переключается на новую скорость без паузы.
      this.ensureDecoded(this.currentUrl);
    }
    if (autoplay && !started) {
      // Не через `play()`: тот сбрасывает счётчик самолечения, а повтор после
      // ошибки не должен выдавать себе новый запас попыток.
      this.startPlayback();
    }
  }

  /**
   * Переключает источник текущего трека (микс ↔ вокал ↔ инструментал) с
   * сохранением позиции и намерения играть. В отличие от `load()` позиция
   * ждёт метаданных нового источника: seek до них на iOS ставится в очередь
   * и рвёт запуск. `decode = false` нужен для больших WAV-стемов: заранее
   * целиком их не декодируем, только при скорости не 1× или скретче.
   */
  loadAt(
    url: string,
    autoplay: boolean,
    position: number,
    name?: string,
    bytes: ArrayBuffer | null = null,
    decode = true,
  ): void {
    this.unlock();
    if (url === "") {
      this.load("", false);
      return;
    }
    const start = Number.isFinite(position) ? Math.max(0, position) : 0;
    if (this.currentUrl === url) {
      this.currentTime = start;
      if (autoplay) {
        this.play();
      } else {
        this.pause();
      }
      return;
    }
    this.currentUrl = url;
    this.mediaRetries = 0;
    this.resetBufferState();
    this.currentBytes = bytes;
    this.decodeAllowed = decode;
    this.backgroundRetries = 0;
    this.backgroundUrl = url;
    this.fallbackTime = start;
    this.bufferOffset = start;
    this.wantedPlay = autoplay;
    this.meter = [0, 0];
    this.meterTime = 0;
    for (const audio of [this.element, this.background]) {
      this.assignSource(audio, url);
    }
    diagLog("info", "звук: источник переключён", {
      url,
      name: name ?? "",
      position: Math.round(start * 10) / 10,
      autoplay,
      background: this.backgroundActive,
    });
    if (this.backgroundActive) {
      this.foregroundPending = null;
      this.startBackground(start, autoplay);
    } else {
      this.backgroundPending = null;
      this.foregroundPending = start;
    }
    this.applyRate();
    if (
      decode &&
      this.wantsDecodedBuffer() &&
      this.context &&
      !this.backgroundActive
    ) {
      this.ensureDecoded(this.currentUrl);
    }
  }

  /**
   * Декодирует переданные байты трека для разделения на стемы. Не трогает
   * текущее воспроизведение и буфер темпа; вызывающий сам отпустит буфер
   * после рендера. `decodeAudioData` забирает ArrayBuffer, поэтому отдаём
   * копию.
   */
  async decodeForStems(bytes: ArrayBuffer): Promise<AudioBuffer> {
    this.unlock();
    if (bytes.byteLength > BUFFER_MAX_BYTES) {
      throw new Error("трек слишком большой для разделения на стемы");
    }
    // Декодируем сразу на 44,1 кГц — частоте модели: так не нужно держать
    // в памяти ещё одну копию трека для передискретизации (на iPhone
    // AudioContext обычно работает на 48 кГц).
    let context: BaseAudioContext | null = null;
    if (typeof OfflineAudioContext !== "undefined") {
      try {
        context = new OfflineAudioContext(2, 1, STEM_SAMPLE_RATE);
      } catch {
        context = null;
      }
    }
    if (!context) {
      context = this.context;
    }
    if (!context) {
      throw new Error("Web Audio недоступен — разделение на стемы невозможно");
    }
    return context.decodeAudioData(bytes.slice(0));
  }

  /**
   * Приложение догрузило байты текущего трека в память. Декодер темпа
   * берёт их вместо `fetch` blob-ссылки, а если прошлая попытка скачать
   * ссылку не удалась — пробует ещё раз уже по байтам.
   */
  setTrackBytes(data: ArrayBuffer | null): void {
    if (!data) {
      return;
    }
    this.currentBytes = data;
    const url = this.currentUrl;
    if (url === null || this.decodeSkipped === url) {
      return;
    }
    if (this.decodeFailed === url) {
      this.decodeFailed = null;
    }
    if (
      this.wantsDecodedBuffer() &&
      this.context &&
      !this.backgroundActive &&
      this.decodedUrl !== url &&
      this.decodeInFlight !== url
    ) {
      this.ensureDecoded(url);
    }
  }

  /**
   * Активный элемент потерял источник или залип в ошибке. Такой элемент
   * WebKit сам уже не перечитает: тот же `src` в нём не запускает новую
   * загрузку, поэтому `load()` с тем же URL обязан сбросить его.
   */
  private elementStale(): boolean {
    const audio = this.activeElement;
    return (
      audio.error !== null || audio.getAttribute("src") !== this.currentUrl
    );
  }

  /**
   * Ставит элементу источник. Новый адрес — обычная загрузка; тот же адрес
   * (или элемент с ошибкой) сперва очищается: без `removeAttribute("src")`
   * присвоение прежнего адреса в WebKit — no-op, и элемент остаётся с
   * прежней ошибкой декодирования.
   */
  private assignSource(audio: HTMLAudioElement, url: string): void {
    if (audio.getAttribute("src") === url || audio.error !== null) {
      audio.removeAttribute("src");
      audio.load();
    }
    audio.src = url;
    audio.load();
  }

  play(): void {
    // После shutdown() (закрытие страницы) играть нечего до нового load().
    if (this.currentUrl === null) {
      return;
    }
    // Явный запуск приложением (кнопка Play): новая попытка сбросить
    // залипший элемент, если предыдущая уже израсходована.
    this.mediaRetries = 0;
    this.startPlayback();
  }

  /** Запуск воспроизведения без сброса счётчика самолечения: им пользуется
   * и `load()`, и `startBackground()`-повтор после ошибки. */
  private startPlayback(): void {
    this.unlock();
    this.wantedPlay = true;
    this.backgroundRetries = 0;
    if (this.backgroundActive) {
      // Фоновый элемент не в графе: iOS продолжает играть им и при
      // заблокированном экране.
      if (
        this.backgroundUrl === this.currentUrl &&
        this.backgroundPending === null &&
        this.background.readyState >= 1
      ) {
        this.startAudio(this.background);
      } else {
        this.startBackground(this.currentTime, true);
      }
      return;
    }
    if (this.wantsDecodedBuffer() && this.context && this.currentUrl !== null) {
      this.ensureDecoded(this.currentUrl, this.targetRate() !== 1);
    }
    // Повторный play() на уже играющем буфере — no-op, как у элемента:
    // иначе seek()+play() в конце живой перемотки перезапускал бы источник.
    if (this.bufferRoute && this.bufferPlaying) {
      return;
    }
    this.startForeground();
  }

  /** Поднимает Web Audio-граф после того, как iOS подвесила его при
   * сворачивании или прервал звонок. На уже работающем контексте resume()
   * — no-op, поэтому вызывать безопасно из visibilitychange/pageshow. */
  resumeContext(): void {
    if (this.context) {
      void this.context.resume();
    }
  }

  /**
   * Страница ушла в фон. Переводим звук на обычный `<audio>`: Web Audio на
   * iOS в фоне приостанавливается вместе со всем, что через него идёт.
   */
  enterBackground(): void {
    if (this.backgroundActive) {
      return;
    }
    // Опираемся на намерение, а не на `paused`: iOS вправе сама остановить
    // элемент при уходе в фон, но музыка должна продолжиться.
    const playing = this.wantedPlay && !this.element.ended;
    const time = this.currentTime;
    this.fallbackTime = Number.isFinite(time) ? Math.max(0, time) : 0;
    if (this.bufferRoute) {
      this.haltBufferSource();
      this.bufferRoute = false;
      this.bufferOffset = this.fallbackTime;
    }
    this.scratchDriven = false;
    this.scratchRelease = false;
    this.haltDjScratch();
    this.backgroundActive = true;
    this.foregroundPending = null;
    this.backgroundRetries = 0;
    // Запись держит сессию `play-and-record`: фоновое воспроизведение ей не
    // нужно (лента на записи стоит), а сброс типа сессии сорвал бы захват.
    if (!this.recording) {
      this.usePlaybackSession();
    }
    // Сначала запускаем фоновый тракт и только потом глушим передний: если
    // сессия на миг останется без активного элемента, iOS может отклонить
    // `play()` без жеста пользователя.
    if (playing) {
      this.startBackground(this.fallbackTime, true);
    } else {
      this.background.pause();
    }
    this.element.pause();
    diagLog("info", "звук: фон — медиаэлемент без графа", {
      position: Math.round(this.fallbackTime * 10) / 10,
      playing,
      url: this.currentUrl,
    });
  }

  /** Страница вернулась: звук снова идёт через Web Audio (СШП и VU). */
  enterForeground(): void {
    if (!this.backgroundActive) {
      this.resumeContext();
      return;
    }
    const background = this.background;
    // Опираемся на намерение, а не на `paused`: iOS вправе остановить фоновый
    // элемент (например, при блокировке экрана), но пользователь музыку не
    // ставил на паузу — при возврате звук должен продолжиться.
    const playing =
      this.backgroundPending?.play === true ||
      (this.wantedPlay && !background.ended);
    const time = background.currentTime;
    const position = this.backgroundPending
      ? this.backgroundPending.position
      : Number.isFinite(time) && time > 0
        ? time
        : this.fallbackTime;
    if (!background.paused) {
      background.pause();
    }
    this.haltDjScratch();
    this.backgroundActive = false;
    this.backgroundPending = null;
    this.backgroundRetries = 0;
    this.fallbackTime = position;
    this.bufferRoute = false;
    this.bufferOffset = position;
    if (this.currentUrl !== null) {
      if (
        this.element.getAttribute("src") !== this.currentUrl ||
        this.element.error !== null
      ) {
        this.assignSource(this.element, this.currentUrl);
      }
      this.applyRate();
      if (playing) {
        const canBuffer =
          this.iosPitchSafe &&
          this.targetRate() !== 1 &&
          this.canUseDecodedBuffer();
        if (canBuffer) {
          this.playBufferAt(position);
        } else if (this.element.readyState >= 1) {
          this.startForeground(position);
        } else {
          // Позицию применим и запустим по loadedmetadata — seek до
          // метаданных на iOS ставится в очередь и рвёт запуск.
          this.foregroundPending = position;
        }
      } else {
        this.setPosition(this.element, position);
      }
    }
    diagLog("info", "звук: передний план — граф Web Audio", {
      position: Math.round(position * 10) / 10,
      playing,
    });
    this.resumeContext();
  }

  pause(): void {
    this.wantedPlay = false;
    this.backgroundRetries = 0;
    this.background.pause();
    if (this.bufferRoute) {
      this.stopBufferPlayback();
      this.setPosition(this.element, this.bufferOffset);
    }
    this.scratchDriven = false;
    this.scratchRelease = false;
    this.haltDjScratch();
    this.element.pause();
    // Отложенный запуск фона не должен «выстрелить» после паузы.
    if (this.backgroundPending) {
      this.backgroundPending.play = false;
    }
    this.foregroundPending = null;
  }

  /**
   * Страница закрывается (свайп приложения из списка задач, закрытие вкладки,
   * уход со страницы). В отличие от сворачивания, звук продолжать некому,
   * поэтому глушим оба тракта и отпускаем файлы. После этого `play()` снова
   * работает только через явный `load()`.
   */
  shutdown(): void {
    const wasPlaying =
      this.wantedPlay || this.bufferPlaying || !this.activeElement.paused;
    this.pause();
    this.stopRewind();
    for (const pool of this.effects.values()) {
      for (const audio of pool) {
        audio.pause();
      }
    }
    this.resetBufferState();
    this.backgroundActive = false;
    this.backgroundRetries = 0;
    this.backgroundPending = null;
    this.backgroundUrl = null;
    this.foregroundPending = null;
    this.fallbackTime = 0;
    this.bufferOffset = 0;
    this.currentUrl = null;
    this.currentBytes = null;
    this.decodeAllowed = true;
    for (const audio of [this.element, this.background]) {
      audio.removeAttribute("src");
      audio.load();
    }
    diagLog("info", "звук: страница закрывается — оба тракта остановлены", {
      playing: wasPlaying,
    });
  }

  seek(seconds: number): void {
    this.currentTime = Math.max(0, seconds);
  }

  /** Скорость ленты: 19 → 1.0, 9 → 0.5 (на октаву ниже, как в оригинале). */
  setRate(rate: number): void {
    this.rate = rate;
    this.applyRate();
  }

  /** Винил-режим: пока открыто окно «винил», темп идёт от ручки строуба.
   * При возвращении к «ноте» скорости снова выбирают кнопки 19/9. */
  setVinylMode(on: boolean): void {
    this.vinylMode = on;
    this.applyRate();
    // Буфер для скретча и строуба декодируется заранее: к моменту, когда
    // рука возьмёт пластинку, он уже готов и seek пойдёт буферным
    // источником (на iOS seek графового элемента звука не даёт).
    if (on) {
      this.ensureDecoded(this.currentUrl, true);
    }
  }

  /** Идёт скретч «винила» (палец на бороздках). На iOS звук ведёт буферный
   * источник: `playbackRate` тянется за скоростью руки (`setScratchRate`), а
   * сам источник не перезапускается, пока рука не отпустит пластинку.
   * `position` — позиция под пальцем в момент захвата: с неё подхватывается
   * звук, если декодер уже готов. Пока буфера нет, запускается декодирование,
   * чтобы источник подхватил скретч, как только трек декодируется. */
  setVinylScratch(active: boolean, position?: number): void {
    this.vinylScratchActive = active;
    if (active) {
      this.scratchRelease = false;
      const anchor = position ?? this.currentTime;
      this.scratchPosition = Number.isFinite(anchor) ? Math.max(0, anchor) : 0;
      // До первой команды скорости пластинка едет с обычного темпа — звук
      // входит в скретч без рывка.
      this.scratchRate = this.clampScratchRate(this.targetRate());
      this.ensureDecoded(this.currentUrl, true);
      if (
        this.iosPitchSafe &&
        this.context &&
        this.wantedPlay &&
        !this.backgroundActive &&
        this.canUseDecodedBuffer() &&
        this.enterScratchVoice()
      ) {
        this.applyScratchRate(this.scratchRate);
      }
      return;
    }
    if (this.scratchDriven) {
      this.scratchDriven = false;
      this.scratchRelease = true;
    }
    this.scratchRate = 0;
  }

  /** Скорость руки во время скретча «винила»: секунд трека за секунду
   * относительно 1×, знак — направление (минус — назад), 0 — пластинка
   * замерла. Приложение шлёт её каждый кадр. На iOS скорость становится
   * `playbackRate` буферного источника, поэтому звук тянется за пальцем без
   * seek'ов; на остальных платформах и без готового буфера позицию, как и
   * раньше, доводит `seek` (см. `set currentTime`). */
  setScratchRate(rate: number): void {
    const value = this.clampScratchRate(rate);
    this.scratchRate = value;
    if (
      !this.vinylScratchActive ||
      !this.iosPitchSafe ||
      !this.wantedPlay ||
      this.backgroundActive
    ) {
      return;
    }
    if (!this.canUseDecodedBuffer()) {
      this.ensureDecoded(this.currentUrl, true);
      return;
    }
    if (this.enterScratchVoice()) {
      this.applyScratchRate(value);
    }
  }

  private clampScratchRate(rate: number): number {
    if (!Number.isFinite(rate)) {
      return 0;
    }
    return Math.min(
      VINYL_SCRATCH_RATE_MAX,
      Math.max(-VINYL_SCRATCH_RATE_MAX, rate),
    );
  }

  /** Множитель темпа от строуба «винила» (1.0 — норма). */
  setPitch(pitch: number): void {
    const value = Math.min(1.5, Math.max(0.5, pitch));
    if (Math.abs(value - this.pitch) < 0.0001) {
      return;
    }
    this.pitch = value;
    this.applyRate();
  }

  /** Ускорение живой перемотки «винила»: 10× на удержании NEXT (звук едет
   * вместе с диском). Для перемотки назад остаётся 1 — там позиция идёт
   * шагами seek, как в Windows. */
  setSeekBoost(factor: number): void {
    const value = Number.isFinite(factor) ? Math.max(1, factor) : 1;
    if (Math.abs(value - this.seekBoost) < 0.0001) {
      return;
    }
    this.seekBoost = value;
    this.applyRate();
  }

  /** Общая громкость: бегунок «винила» управляет и «нотой» — звук один. */
  setVolume(volume: number): void {
    const value = Number.isFinite(volume)
      ? Math.min(1, Math.max(0, volume))
      : 0;
    this.masterVolume = value;
    // На iOS свойство volume у медиаэлемента только для чтения; реальный
    // уровень в графе задаёт masterGain (см. unlock/applyMasterVolume).
    this.element.volume = value;
    this.background.volume = value;
    this.applyMasterVolume();
  }

  /** Громкость DJ-вертушки (0..1), независимая от общей громкости трека. */
  get djVolume(): number {
    return this.djVolumeValue;
  }

  setDjVolume(volume: number): void {
    const value = Number.isFinite(volume)
      ? Math.min(1, Math.max(0, volume))
      : 0;
    this.djVolumeValue = value;
    this.applyDjGain(this.djScratchGain);
  }

  /** Палец на DJ-пластинке: включает или отпускает отдельный голос скретча.
   * Он читает буфер текущего трека с позиции `position` (по умолчанию —
   * текущая позиция основного плеера) и не трогает его вывод. Пока буфер
   * декодируется, скорость запоминается и голос подхватывает руку, как только
   * PCM будет готов. */
  setDjScratch(active: boolean, position?: number): void {
    if (active) {
      this.djScratchActive = true;
      this.djScratchReleasing = false;
      const anchor = position ?? this.currentTime;
      this.djPosition = Number.isFinite(anchor) ? Math.max(0, anchor) : 0;
      this.djScratchRate = 0;
      this.djRate = 0;
      this.djScratchGain = 0;
      this.ensureDecoded(this.currentUrl, true);
      this.startDjScratchVoice();
      return;
    }
    if (!this.djScratchActive && !this.djScratchReleasing) {
      return;
    }
    this.djScratchActive = false;
    this.djScratchReleasing = true;
    this.djScratchRate = 0;
    this.djRate = 0;
    this.djScratchGain = 0;
    const source = this.djScratchSource;
    const context = this.context;
    this.djScratchSource = null;
    this.applyDjGain(0);
    if (!source) {
      this.djScratchReleasing = false;
      return;
    }
    this.setAudioParamTarget(source.playbackRate, 0, DJ_RATE_SMOOTHING);
    this.djScratchTail = source;
    source.onended = () => {
      if (this.djScratchTail === source) {
        this.djScratchTail = null;
      }
      if (!this.djScratchActive) {
        this.djScratchReleasing = false;
      }
      try {
        source.disconnect();
      } catch {
        // Уже отключён.
      }
    };
    try {
      if (context) {
        source.stop(context.currentTime + DJ_RELEASE_TAIL_SEC);
      } else {
        source.stop();
      }
    } catch {
      // Источник уже остановлен.
    }
  }

  /** Скорость руки на DJ-пластинке (доли 1×, знак — направление, ±8).
   * Громкость голоса пропорциональна скорости: замершая пластинка молчит. */
  setDjScratchRate(rate: number): void {
    if (!this.djScratchActive) {
      return;
    }
    const value = this.clampScratchRate(rate);
    this.djScratchRate = value;
    const source = this.djScratchSource;
    if (!source) {
      // Буфер догрузился или прежний источник доехал до кромки: поднимаем
      // голос с сохранённой позиции под текущую скорость.
      if (this.context && this.canUseDecodedBuffer()) {
        this.startDjScratchVoice();
      }
      return;
    }
    this.syncDjPosition();
    // Как и у скретча основного «винила»: у кромок трека скорость душится,
    // а старые сборки WebKit назад не читают — там голос замирает.
    const effective = this.limitDjScratchRate(value, source);
    this.djRate = effective;
    this.djStartedAt = this.context?.currentTime ?? 0;
    this.setAudioParamTarget(
      source.playbackRate,
      effective,
      DJ_RATE_SMOOTHING,
    );
    this.applyDjGain(Math.min(1, Math.abs(effective)));
  }

  private applyDjGain(speedGain: number): void {
    this.djScratchGain = Number.isFinite(speedGain)
      ? Math.min(1, Math.max(0, speedGain))
      : 0;
    const volume = Math.min(1, Math.max(0, this.djVolumeValue));
    const context = this.context;
    const gain = this.djGain;
    if (!gain || !context) {
      return;
    }
    const target = this.djScratchGain * volume;
    this.setAudioParamTarget(gain.gain, target, DJ_GAIN_RAMP_SEC);
  }

  private resetDjGain(): void {
    const context = this.context;
    const gain = this.djGain;
    if (!gain || !context) {
      return;
    }
    const param = gain.gain;
    if (typeof param.cancelScheduledValues === "function") {
      param.cancelScheduledValues(context.currentTime);
    }
    param.value = 0;
  }

  private setAudioParamTarget(
    param: AudioParam | null | undefined,
    value: number,
    smoothing: number,
  ): void {
    if (!param) {
      return;
    }
    const now = this.context?.currentTime ?? 0;
    if (typeof param.cancelScheduledValues === "function") {
      param.cancelScheduledValues(now);
    }
    if (typeof param.setTargetAtTime === "function") {
      param.setTargetAtTime(value, now, smoothing);
    } else {
      param.value = value;
    }
  }

  private stopDjSource(source: AudioBufferSourceNode | null): void {
    if (!source) {
      return;
    }
    source.onended = null;
    try {
      source.stop();
    } catch {
      // Источник уже остановлен.
    }
    try {
      source.disconnect();
    } catch {
      // Не был подключён.
    }
  }

  private stopDjTail(): void {
    const tail = this.djScratchTail;
    this.djScratchTail = null;
    this.stopDjSource(tail);
  }

  /** Позиция голоса DJ с учётом прошедшего времени на применённой скорости. */
  private syncDjPosition(): void {
    if (!this.djScratchSource || !this.context) {
      return;
    }
    const max = this.decodedBuffer?.duration ?? Number.POSITIVE_INFINITY;
    const now = this.context.currentTime;
    const elapsed = Math.max(0, now - this.djStartedAt);
    this.djPosition = Math.min(
      max,
      Math.max(0, this.djPosition + elapsed * this.djRate),
    );
    this.djStartedAt = now;
  }

  /** Скорость голоса DJ с клампами у кромок трека и защитой старого WebKit
   * от отрицательного `playbackRate` (`minValue >= 0`). */
  private limitDjScratchRate(
    rate: number,
    source: AudioBufferSourceNode,
  ): number {
    let limited = rate;
    if (limited < 0 && !this.canPlayBufferReverse(source)) {
      limited = 0;
    }
    const buffer = this.decodedBuffer;
    if (!buffer) {
      return limited;
    }
    const startRoom = this.djPosition - SCRATCH_EDGE_MARGIN;
    const endRoom = buffer.duration - SCRATCH_EDGE_MARGIN - this.djPosition;
    if (limited > 0) {
      limited = Math.min(limited, Math.max(0, endRoom) / SCRATCH_EDGE_HORIZON);
    } else if (limited < 0) {
      limited = Math.max(limited, -Math.max(0, startRoom) / SCRATCH_EDGE_HORIZON);
    }
    return limited === 0 ? 0 : limited;
  }

  private startDjScratchVoice(): void {
    const context = this.context;
    const buffer = this.decodedBuffer;
    const gain = this.djGain;
    if (!context || !buffer || !gain || !this.canUseDecodedBuffer()) {
      return;
    }
    this.stopDjTail();
    this.stopDjSource(this.djScratchSource);
    this.djScratchSource = null;
    this.resetDjGain();
    // Стартуем с позиции захвата (текущей позиции трека), но не в самый
    // последний кадр: у кромки голос должен иметь место для реверса.
    const anchor = Number.isFinite(this.djPosition)
      ? Math.max(0, this.djPosition)
      : 0;
    const start = Math.min(anchor, Math.max(0, buffer.duration - 0.02));
    this.djPosition = start;
    const source = context.createBufferSource();
    source.buffer = buffer;
    source.loop = false;
    const limited = this.limitDjScratchRate(this.djScratchRate, source);
    this.djRate = limited;
    this.djStartedAt = context.currentTime;
    // Свежий источник ещё без автоматизации: начальную скорость ставим
    // напрямую, дальнейшие тики сглаживают её через setTargetAtTime.
    source.playbackRate.value = limited;
    source.connect(gain);
    this.djScratchSource = source;
    source.onended = () => {
      if (this.djScratchSource === source) {
        this.djScratchSource = null;
        this.djRate = 0;
      }
    };
    try {
      source.start(0, start);
    } catch {
      // Запуск не удался — голос останется без источника.
    }
    this.applyDjGain(Math.min(1, Math.abs(limited)));
  }

  private haltDjScratch(): void {
    this.djScratchActive = false;
    this.djScratchReleasing = false;
    this.djScratchRate = 0;
    this.djRate = 0;
    this.djPosition = 0;
    this.djStartedAt = 0;
    this.djScratchGain = 0;
    const source = this.djScratchSource;
    this.djScratchSource = null;
    this.stopDjSource(source);
    this.stopDjTail();
    this.resetDjGain();
  }

  setChannelLevels(levels: [number, number]): void {
    this.levels = [levels[0], levels[1]];
    this.applyGains();
  }

  setNoiseReduction(on: boolean, level: number): void {
    this.noise = { on, level: Math.min(1, Math.max(0, level)) };
    this.applyNoise();
  }

  /** Идёт ли запись с микрофона (включая ожидание разрешения и дописывание файла). */
  get recording(): boolean {
    return (
      this.recordSession !== null ||
      this.recordPending ||
      this.recordFinalizing > 0
    );
  }

  /** Уровни регуляторов «ЗАПИСЬ»: усиление микрофона до записи и VU. */
  setRecordLevels(levels: [number, number]): void {
    this.recordLevels = [
      Math.min(1, Math.max(0, Number.isFinite(levels[0]) ? levels[0] : 0)),
      Math.min(1, Math.max(0, Number.isFinite(levels[1]) ? levels[1] : 0)),
    ];
    this.applyRecordGains();
  }

  /**
   * Возвращает контекст в рабочее состояние после смены аудиосессии.
   * На iOS `getUserMedia` и запуск `MediaRecorder` переводят AVAudioSession
   * в режим записи и прерывают уже работающий `AudioContext`. Пока он не
   * возобновлён, граф не обрабатывает микрофон: `MediaRecorder` пишет тишину,
   * анализаторы VU отдают нули, а регуляторы «ЗАПИСЬ» ни на что не влияют.
   */
  private resumeRecordContext(context: AudioContext): void {
    try {
      // Не ждём промис: во время системного прерывания WebKit может держать
      // его незавершённым, а запись должна запуститься сразу.
      void context.resume().catch(() => undefined);
    } catch {
      // Контекст мог быть закрыт или ещё прерван системой — попробуем позже.
    }
  }

  /** Страховка на случай повторного прерывания контекста уже во время записи. */
  private nudgeRecordContext(context: AudioContext): void {
    const state = (context as AudioContext & { state?: string }).state;
    if (typeof state !== "string" || state === "running" || state === "closed") {
      return;
    }
    const now = Date.now();
    if (now - this.recordResumeAt < 500) {
      return;
    }
    this.recordResumeAt = now;
    this.resumeRecordContext(context);
  }

  private applyRecordGains(): void {
    const session = this.recordSession;
    if (!session || !this.context) {
      return;
    }
    const now = this.context.currentTime;
    const set = (param: AudioParam, value: number) => {
      if (typeof param.setTargetAtTime === "function") {
        param.setTargetAtTime(value, now, 0.003);
      } else {
        param.value = value;
      }
    };
    set(session.leftGain.gain, this.recordLevels[0]);
    set(session.rightGain.gain, this.recordLevels[1]);
  }

  /**
   * Запускает запись с микрофона. Основной маршрут — `MediaRecorder` с
   * `audio/mp4` (AAC/M4A); если он недоступен или не стартовал, запасной
   * маршрут — PCM через AudioWorklet с сохранением в WAV. Микрофонный граф
   * отдельный от графа воспроизведения и не выводится в динамики.
   */
  async startRecording(): Promise<void> {
    if (
      this.recordSession ||
      this.recordPending ||
      this.recordFinalizing > 0
    ) {
      throw new Error("Запись уже идёт");
    }
    const token = ++this.recordToken;
    this.recordPending = true;
    const nodes: AudioNode[] = [];
    let stream: MediaStream | null = null;
    let pendingRecorder: MediaRecorder | null = null;
    try {
      if (
        typeof navigator === "undefined" ||
        !navigator.mediaDevices ||
        typeof navigator.mediaDevices.getUserMedia !== "function"
      ) {
        throw new Error("микрофон недоступен в этом браузере");
      }
      // Сессию переключаем до создания/возобновления графа: иначе WebKit
      // успевает открыть AudioContext в режиме playback и прерывает его.
      this.useRecordSession();
      this.unlock();
      const context = this.context;
      if (!context) {
        throw new Error("Web Audio недоступен — запись невозможна");
      }
      this.resumeRecordContext(context);
      stream = await navigator.mediaDevices.getUserMedia({
        audio: {
          echoCancellation: false,
          noiseSuppression: false,
          autoGainControl: false,
        },
      });
      if (token !== this.recordToken) {
        throw new RecordCancelledError();
      }
      // Разрешение на микрофон активирует запись в системе и прерывает
      // контекст на iOS — поднимаем его сразу после получения потока.
      this.resumeRecordContext(context);
      if (
        typeof context.createMediaStreamSource !== "function" ||
        typeof context.createMediaStreamDestination !== "function"
      ) {
        throw new Error("Web Audio не умеет работать с микрофоном");
      }

      const source = context.createMediaStreamSource(stream);
      // Сначала сводим вход в моно: WebKit на iPhone отдаёт микрофон
      // «стерео»-шиной, где сигнал есть только в одном канале. Явное сведение
      // гарантирует одинаковый сигнал для обоих каналов VU и записи, а
      // множитель 2 компенсирует 0.5·(L+R) от speaker-микширования.
      const fold = context.createGain();
      fold.channelCount = 1;
      fold.channelCountMode = "explicit";
      fold.channelInterpretation = "speakers";
      fold.gain.value = RECORD_MONO_FOLD_GAIN;
      // Моно поднимаем обратно до стерео по правилам speakers: GainNode
      // дублирует единственный канал в оба, и splitter больше не отдаёт
      // во второй канал тишину.
      const input = context.createGain();
      input.channelCount = 2;
      input.channelCountMode = "explicit";
      input.channelInterpretation = "speakers";
      input.gain.value = RECORD_PREAMP_GAIN;
      // Лимитер после предусиления: громкая речь вплотную к микрофону не
      // срежется в каше, а тихая — дотянется до середины шкалы VU.
      const limiter = context.createDynamicsCompressor();
      limiter.threshold.value = RECORD_LIMITER_THRESHOLD_DB;
      limiter.knee.value = 0;
      limiter.ratio.value = RECORD_LIMITER_RATIO;
      limiter.attack.value = RECORD_LIMITER_ATTACK;
      limiter.release.value = RECORD_LIMITER_RELEASE;
      const splitter = context.createChannelSplitter(2);
      const leftGain = context.createGain();
      const rightGain = context.createGain();
      leftGain.gain.value = this.recordLevels[0];
      rightGain.gain.value = this.recordLevels[1];
      const leftAnalyser = context.createAnalyser();
      const rightAnalyser = context.createAnalyser();
      leftAnalyser.fftSize = 2048;
      rightAnalyser.fftSize = 2048;
      const merger = context.createChannelMerger(2);
      // Тихий выход в аппаратный destination: WebKit не тянет граф, у которого
      // есть только MediaStreamDestination. Без него замолкают анализаторы VU
      // и запись (особенно на iOS). Gain 0 не выводит микрофон в динамики.
      const monitor = context.createGain();
      monitor.gain.value = 0;
      source.connect(fold);
      fold.connect(input);
      input.connect(limiter);
      limiter.connect(splitter);
      splitter.connect(leftGain, 0);
      splitter.connect(rightGain, 1);
      leftGain.connect(leftAnalyser);
      rightGain.connect(rightAnalyser);
      leftAnalyser.connect(merger, 0, 0);
      rightAnalyser.connect(merger, 0, 1);
      merger.connect(monitor);
      monitor.connect(context.destination);
      nodes.push(
        source,
        fold,
        input,
        limiter,
        splitter,
        leftGain,
        rightGain,
        leftAnalyser,
        rightAnalyser,
        merger,
        monitor,
      );

      const session: RecordSession = {
        route: "wav",
        stream,
        nodes,
        leftGain,
        rightGain,
        leftAnalyser,
        rightAnalyser,
        buffers: [
          new Float32Array(leftAnalyser.fftSize),
          new Float32Array(rightAnalyser.fftSize),
        ],
        recorder: null,
        recorderChunks: [],
        worklet: null,
        workletChunks: [],
        workletFrames: 0,
        startedAt: Date.now(),
        error: null,
        stopped: false,
      };

      let started = false;
      const mime = pickM4aMime();
      if (mime !== null && typeof MediaRecorder !== "undefined") {
        let destination: MediaStreamAudioDestinationNode | null = null;
        let recorder: MediaRecorder | null = null;
        try {
          destination = context.createMediaStreamDestination();
          merger.connect(destination);
          try {
            recorder = new MediaRecorder(destination.stream, {
              mimeType: mime,
              audioBitsPerSecond: 128_000,
            });
          } catch {
            recorder = new MediaRecorder(destination.stream, { mimeType: mime });
          }
          pendingRecorder = recorder;
          recorder.ondataavailable = (event: BlobEvent) => {
            if (event.data && event.data.size > 0) {
              session.recorderChunks.push(event.data);
            }
          };
          recorder.onerror = (event: Event) => {
            const error =
              (event as Event & { error?: unknown }).error ??
              new Error("ошибка MediaRecorder");
            session.error = error;
            diagLog("error", "запись: сбой MediaRecorder", describeError(error));
            this.onRecordError?.(error);
          };
          recorder.start();
          session.route = "m4a";
          session.recorder = recorder;
          nodes.push(destination);
          started = true;
        } catch (error) {
          diagLog(
            "warn",
            "запись: M4A не запустился — перехожу на WAV",
            describeError(error),
          );
          if (recorder) {
            recorder.ondataavailable = null;
            recorder.onerror = null;
            try {
              if (recorder.state !== "inactive") {
                recorder.stop();
              }
            } catch {
              // Процессор уже остановлен.
            }
            pendingRecorder = null;
          }
          if (destination) {
            try {
              destination.disconnect();
            } catch {
              // Не был подключён.
            }
            const index = nodes.indexOf(destination);
            if (index >= 0) {
              nodes.splice(index, 1);
            }
          }
        }
      }

      if (!started) {
        pendingRecorder = null;
        if (
          !context.audioWorklet ||
          typeof AudioWorkletNode === "undefined" ||
          typeof URL === "undefined" ||
          typeof URL.createObjectURL !== "function"
        ) {
          throw new Error("запись WAV недоступна: нет AudioWorklet");
        }
        const moduleUrl = URL.createObjectURL(
          new Blob([CAPTURE_WORKLET_SOURCE], {
            type: "application/javascript",
          }),
        );
        try {
          await context.audioWorklet.addModule(moduleUrl);
        } finally {
          URL.revokeObjectURL(moduleUrl);
        }
        if (token !== this.recordToken) {
          throw new RecordCancelledError();
        }
        const capture = new AudioWorkletNode(context, CAPTURE_WORKLET_NAME, {
          numberOfInputs: 1,
          numberOfOutputs: 1,
          channelCount: 2,
          channelCountMode: "explicit",
          channelInterpretation: "speakers",
        });
        capture.port.onmessage = (event: MessageEvent) => {
          const data = event.data as Float32Array | undefined;
          if (!data || session.stopped || session.error) {
            return;
          }
          const chunk = new Int16Array(data.length);
          for (let index = 0; index < data.length; index += 1) {
            const sample = Math.max(-1, Math.min(1, data[index]));
            chunk[index] =
              sample < 0
                ? Math.round(sample * 0x8000)
                : Math.round(sample * 0x7fff);
          }
          session.workletChunks.push(chunk);
          session.workletFrames += data.length >> 1;
        };
        merger.connect(capture);
        capture.connect(monitor);
        session.route = "wav";
        session.worklet = capture;
        nodes.push(capture);
      }

      session.startedAt = Date.now();
      // Запуск MediaRecorder/AudioWorklet тоже может прервать контекст на iOS:
      // просим resume повторно; recordVu() добьёт, если система ещё прервана.
      this.resumeRecordContext(context);
      this.recordSession = session;
      this.recordMeter = [0, 0];
      this.recordMeterTime = 0;
      this.applyRecordGains();
      diagLog("info", "запись: начата", {
        route: session.route,
        mime,
        sampleRate: context.sampleRate,
        contextState: context.state,
      });
    } catch (error) {
      if (pendingRecorder) {
        try {
          pendingRecorder.ondataavailable = null;
          pendingRecorder.onerror = null;
          if (pendingRecorder.state !== "inactive") {
            pendingRecorder.stop();
          }
        } catch {
          // Процессор уже остановлен.
        }
      }
      for (const node of nodes) {
        try {
          node.disconnect();
        } catch {
          // Не был подключён.
        }
      }
      if (stream) {
        for (const track of stream.getTracks()) {
          try {
            track.stop();
          } catch {
            // Дорожка уже остановлена.
          }
        }
      }
      if (!(error instanceof RecordCancelledError)) {
        diagLog("error", "запись: не удалось начать", describeError(error));
      }
      throw error;
    } finally {
      if (token === this.recordToken) {
        this.recordPending = false;
      }
      // Возвращаем playback-сессию, только если никакая запись не осталась
      // активной: отменённый запуск мог идти уже после новой попытки.
      if (
        this.recordSession === null &&
        !this.recordPending &&
        this.recordFinalizing === 0
      ) {
        this.usePlaybackSession();
      }
    }
  }

  /**
   * Останавливает запись и возвращает готовый файл (M4A или WAV). Если
   * запись ещё ждёт разрешения на микрофон, запуск отменяется и `null`.
   */
  async stopRecording(): Promise<RecordingResult | null> {
    if (this.recordPending) {
      this.recordToken += 1;
      this.recordPending = false;
    }
    const session = this.recordSession;
    if (!session) {
      return null;
    }
    this.recordSession = null;
    session.stopped = true;
    this.recordMeter = [0, 0];
    this.recordMeterTime = 0;
    this.recordFinalizing += 1;
    try {
      let duration = Math.max(0, (Date.now() - session.startedAt) / 1000);
      let blob: Blob;
      let mime: string;

      if (session.route === "m4a" && session.recorder) {
        const recorder = session.recorder;
        blob = await new Promise<Blob>((resolve) => {
          let done = false;
          let timer: ReturnType<typeof globalThis.setTimeout> | null = null;
          const finish = () => {
            if (done) {
              return;
            }
            done = true;
            if (timer !== null) {
              globalThis.clearTimeout(timer);
            }
            resolve(new Blob(session.recorderChunks, { type: "audio/mp4" }));
          };
          recorder.ondataavailable = (event: BlobEvent) => {
            if (event.data && event.data.size > 0) {
              session.recorderChunks.push(event.data);
            }
          };
          recorder.onstop = finish;
          recorder.onerror = () => finish();
          try {
            if (recorder.state !== "inactive") {
              recorder.stop();
            } else {
              finish();
            }
          } catch {
            finish();
          }
          timer = globalThis.setTimeout(finish, 1500);
        });
        mime = "audio/mp4";
      } else {
        const sampleRate = this.context?.sampleRate ?? 44100;
        blob = encodeWavChunks(session.workletChunks, sampleRate);
        mime = "audio/wav";
        if (session.workletFrames > 0) {
          duration = session.workletFrames / sampleRate;
        }
      }

      this.teardownRecordSession(session);
      if (session.error) {
        throw session.error;
      }
      if (blob.size === 0) {
        throw new Error("запись получилась пустой");
      }
      if (!Number.isFinite(duration) || duration <= 0) {
        duration = 0;
      }
      diagLog("info", "запись: завершена", {
        mime,
        duration: Math.round(duration * 10) / 10,
        bytes: blob.size,
      });
      return { blob, mime, duration };
    } finally {
      this.recordFinalizing -= 1;
      if (
        this.recordFinalizing === 0 &&
        this.recordSession === null &&
        !this.recordPending
      ) {
        this.usePlaybackSession();
      }
    }
  }

  private teardownRecordSession(session: RecordSession): void {
    if (session.recorder) {
      session.recorder.ondataavailable = null;
      session.recorder.onerror = null;
      session.recorder.onstop = null;
      try {
        if (session.recorder.state !== "inactive") {
          session.recorder.stop();
        }
      } catch {
        // Уже остановлен.
      }
    }
    if (session.worklet) {
      session.worklet.port.onmessage = null;
    }
    for (const node of session.nodes) {
      try {
        node.disconnect();
      } catch {
        // Не был подключён.
      }
    }
    for (const track of session.stream.getTracks()) {
      try {
        track.stop();
      } catch {
        // Дорожка уже остановлена.
      }
    }
  }

  /**
   * VU записи (0..1, линейный RMS) — по входному сигналу после регуляторов
   * «ЗАПИСЬ». Та же баллистика, что у метра воспроизведения.
   */
  recordVu(): [number, number] {
    const session = this.recordSession;
    if (!session || !this.context) {
      return [0, 0];
    }
    // Если система снова прервала контекст (звонок, переключение маршрута),
    // просим resume: без работающего контекста стрелки и регуляторы мертвы.
    this.nudgeRecordContext(this.context);
    const now = this.context.currentTime;
    const dt =
      this.recordMeterTime === 0
        ? 1 / 60
        : Math.min(0.25, Math.max(0, now - this.recordMeterTime));
    this.recordMeterTime = now;
    const attack = Math.exp(-dt / METER_ATTACK_SECONDS);
    const release = Math.exp(-dt / METER_RELEASE_SECONDS);
    const [left, right] = [session.leftAnalyser, session.rightAnalyser];
    const [bufferLeft, bufferRight] = session.buffers;
    left.getFloatTimeDomainData(bufferLeft);
    right.getFloatTimeDomainData(bufferRight);
    const nextLeft = this.updateMeter(
      this.recordMeter[0],
      rmsTail(bufferLeft, METER_BLOCK_SAMPLES),
      attack,
      release,
    );
    const nextRight = this.updateMeter(
      this.recordMeter[1],
      rmsTail(bufferRight, METER_BLOCK_SAMPLES),
      attack,
      release,
    );
    this.recordMeter = [nextLeft, nextRight];
    return [nextLeft, nextRight];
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

  /**
   * Запускает фоновый тракт с указанной позиции. Элемент без графа грузит
   * трек сам: seek до метаданных iOS ставит в очередь и может сорвать запуск,
   * поэтому позиция ждёт `loadedmetadata`.
   */
  private startBackground(position: number, play: boolean): void {
    if (this.currentUrl === null) {
      return;
    }
    const background = this.background;
    this.applyRate();
    if (
      background.getAttribute("src") !== this.currentUrl ||
      background.error !== null
    ) {
      this.backgroundUrl = this.currentUrl;
      const pending = { position, play };
      this.backgroundPending = pending;
      this.assignSource(background, this.currentUrl);
      this.scheduleBackgroundFallback(pending);
      return;
    }
    if (background.readyState < 1) {
      const pending = { position, play };
      this.backgroundPending = pending;
      this.scheduleBackgroundFallback(pending);
      return;
    }
    this.backgroundPending = null;
    this.setPosition(background, position);
    if (play) {
      this.startAudio(background);
    } else {
      background.pause();
    }
  }

  /**
   * Страховка: iOS иногда не отдаёт метаданные, пока элемент не начал играть.
   * Запускаем как есть — позицию применит flushBackground, когда метаданные
   * всё же придут.
   */
  private scheduleBackgroundFallback(pending: {
    position: number;
    play: boolean;
  }): void {
    window.setTimeout(() => {
      if (this.backgroundPending !== pending || !this.backgroundActive) {
        return;
      }
      if (!pending.play) {
        return;
      }
      if (this.background.readyState >= 1) {
        this.backgroundPending = null;
        this.setPosition(this.background, pending.position);
      }
      this.startAudio(this.background);
    }, BACKGROUND_METADATA_FALLBACK_MS);
  }

  private flushBackground(): void {
    const pending = this.backgroundPending;
    if (!pending) {
      return;
    }
    this.backgroundPending = null;
    this.setPosition(this.background, pending.position);
    if (pending.play && this.backgroundActive) {
      this.startAudio(this.background);
    }
  }

  private setPosition(audio: HTMLAudioElement, position: number): void {
    try {
      audio.currentTime = position;
    } catch {
      // Метаданные ещё не пришли — позиция применится при следующем seek.
    }
  }

  private startAudio(audio: HTMLAudioElement): void {
    const url = this.currentUrl;
    const promise = audio.play();
    if (!promise) {
      return;
    }
    const isBackground = audio === this.background;
    void promise.then(
      () => {
        if (isBackground) {
          this.backgroundRetries = 0;
        }
      },
      (error: unknown) => {
        if (isBackground) {
          // Возвращаться на передний тракт нельзя: граф в фоне всё равно
          // подвешен. Повторяем запуск, не снимая фоновый режим и не пугая
          // пользователя ошибкой файла, который играет нормально.
          diagLog("warn", "звук: фоновый тракт не запустился", {
            ...describeError(error),
            attempt: this.backgroundRetries + 1,
          });
          this.retryBackground();
          return;
        }
        // Отказ запуска устаревшей загрузки (AbortError, когда элемент уже
        // получил новый src после самолечения или смены трека) — не ошибка
        // файла: новый запуск идёт своим чередом.
        const name =
          typeof error === "object" && error !== null && "name" in error
            ? String((error as { name: unknown }).name)
            : "";
        if (
          url !== this.currentUrl ||
          (name === "AbortError" && audio.error === null)
        ) {
          diagLog("info", "звук: прерванный запуск пропущен", {
            ...describeError(error),
            url,
          });
          return;
        }
        diagLog(
          "warn",
          "звук: воспроизведение отклонено",
          describeError(error),
        );
        this.onError?.(error);
      },
    );
  }

  /** Повторный запуск фонового `play()` с нарастающей паузой. */
  private retryBackground(): void {
    if (
      !this.backgroundActive ||
      !this.wantedPlay ||
      this.background.ended ||
      this.backgroundRetries >= BACKGROUND_RETRY_LIMIT
    ) {
      if (
        this.backgroundActive &&
        this.wantedPlay &&
        this.backgroundRetries >= BACKGROUND_RETRY_LIMIT
      ) {
        diagLog("warn", "звук: фоновый тракт так и не запустился", {
          url: this.currentUrl,
        });
      }
      return;
    }
    this.backgroundRetries += 1;
    const attempt = this.backgroundRetries;
    window.setTimeout(() => {
      if (
        !this.backgroundActive ||
        !this.wantedPlay ||
        this.background.ended ||
        this.backgroundRetries !== attempt
      ) {
        return;
      }
      if (this.background.paused) {
        this.startAudio(this.background);
      }
    }, BACKGROUND_RETRY_MS * attempt);
  }

  private targetRate(): number {
    return (this.vinylMode ? this.pitch : this.rate) * this.seekBoost;
  }

  private setMediaRate(audio: HTMLAudioElement, rate: number): void {
    // Лишняя запись того же значения (на каждом pointermove строуба)
    // заставляет WebKit на iOS перестраивать аудиотракт и «роняет» звук.
    if (Math.abs(audio.playbackRate - rate) > 0.0001) {
      audio.playbackRate = rate;
    }
  }

  /** Графовый элемент на iOS всегда остаётся на 1×: иначе WebKit рвёт звук. */
  private guardElementRate(): void {
    if (Math.abs(this.element.playbackRate - 1) > 0.0001) {
      this.element.playbackRate = 1;
    }
  }

  private applyRate(): void {
    const rate = this.targetRate();
    this.setMediaRate(this.background, rate);
    this.applyPitchMode(this.background);
    if (this.iosPitchSafe && this.context) {
      this.guardElementRate();
      this.applyPitchMode(this.element);
      if (this.backgroundActive) {
        return;
      }
      if (this.vinylScratchActive && this.wantedPlay) {
        // Скретч ведёт буфер скоростью руки: настройки темпа (строуб,
        // перемотка) не должны перебивать её до отпускания пластинки.
        if (this.canUseDecodedBuffer()) {
          if (this.enterScratchVoice()) {
            this.applyScratchRate(this.scratchRate);
          }
        } else {
          this.ensureDecoded(this.currentUrl, true);
        }
        return;
      }
      if (this.bufferRoute && this.canUseDecodedBuffer()) {
        this.updateBufferRate(rate);
        return;
      }
      if (rate !== 1) {
        if (this.canUseDecodedBuffer()) {
          if (!this.element.paused && !this.element.ended) {
            this.playBufferAt(this.element.currentTime || 0);
          }
        } else {
          this.ensureDecoded(this.currentUrl, true);
        }
      }
      return;
    }
    this.setMediaRate(this.element, rate);
    this.applyPitchMode(this.element);
  }

  /**
   * Запускает передний план с текущей (или заданной) позиции. На iOS при
   * готовом буфере и темпе не 1 выбирает AudioBufferSourceNode; если буфера
   * ещё нет — играет элемент на 1×, а буфер подхватит после декодирования.
   */
  private startForeground(position?: number): void {
    if (position !== undefined) {
      this.setPosition(this.element, position);
      this.bufferOffset = position;
    }
    if (this.iosPitchSafe && this.context) {
      this.guardElementRate();
      if (this.bufferRoute && this.canUseDecodedBuffer()) {
        const pos =
          position !== undefined ? position : this.bufferPositionNow();
        this.playBufferAt(pos);
        return;
      }
      if (this.targetRate() !== 1 && this.canUseDecodedBuffer()) {
        const pos =
          position !== undefined ? position : this.element.currentTime || 0;
        this.playBufferAt(pos);
        return;
      }
    }
    this.startAudio(this.element);
  }

  /** Нужен ли декодированный PCM текущего трека: на iOS для темпа и
   * скретча, а в винил-режиме и при активном захвате DJ — на любой
   * платформе. */
  private wantsDecodedBuffer(): boolean {
    return this.iosPitchSafe || this.vinylMode || this.djScratchActive;
  }

  private canUseDecodedBuffer(): boolean {
    return (
      this.context !== null &&
      this.filter !== null &&
      !this.backgroundActive &&
      this.currentUrl !== null &&
      this.decodedUrl === this.currentUrl &&
      this.decodedBuffer !== null
    );
  }

  private ensureDecoded(url: string | null, force = false): void {
    if (!this.context || url === null) {
      return;
    }
    if (!this.decodeAllowed && !force) {
      return;
    }
    if (
      this.decodedUrl === url ||
      this.decodeInFlight === url ||
      this.decodeFailed === url ||
      this.decodeSkipped === url
    ) {
      return;
    }
    const context = this.context;
    const token = ++this.decodeToken;
    this.decodeInFlight = url;
    void this.decodeTrack(url, context, token, this.currentBytes);
  }

  private async decodeTrack(
    url: string,
    context: AudioContext,
    token: number,
    bytes: ArrayBuffer | null,
  ): Promise<void> {
    try {
      let data: ArrayBuffer;
      if (bytes) {
        // decodeAudioData забирает буфер себе (detach) — отдаём копию.
        data = bytes.slice(0);
      } else {
        const response = await fetch(url);
        if (response.ok === false) {
          throw new Error(`HTTP ${response.status}`);
        }
        data = await response.arrayBuffer();
      }
      if (token !== this.decodeToken || this.currentUrl !== url) {
        return;
      }
      if (data.byteLength > BUFFER_MAX_BYTES) {
        this.decodeInFlight = null;
        this.decodeSkipped = url;
        diagLog("info", "звук: трек длинный — темп без буфера", { url });
        return;
      }
      const buffer = await context.decodeAudioData(data);
      if (token !== this.decodeToken || this.currentUrl !== url) {
        return;
      }
      if (
        !Number.isFinite(buffer.duration) ||
        buffer.duration <= 0 ||
        buffer.duration > BUFFER_MAX_SECONDS
      ) {
        this.decodeInFlight = null;
        this.decodeSkipped = url;
        diagLog("info", "звук: трек длинный — темп без буфера", {
          url,
          duration: Math.round(buffer.duration * 10) / 10,
        });
        return;
      }
      this.decodeInFlight = null;
      this.decodedUrl = url;
      this.decodedBuffer = buffer;
      // Элемент мог уже играть на 1×, пока декодировался буфер: переводим звук
      // на нужную скорость с той же позиции без паузы.
      this.applyRate();
      // DJ-вертушку взяли рукой до готовности буфера — подхватываем голос
      // с позиции захвата и запомненной скоростью руки.
      if (this.djScratchActive && !this.djScratchSource) {
        this.startDjScratchVoice();
      }
    } catch (error) {
      if (token !== this.decodeToken) {
        return;
      }
      this.decodeInFlight = null;
      this.decodeFailed = url;
      diagLog("warn", "звук: не удалось декодировать трек для темпа", {
        url,
        ...describeError(error),
      });
    }
  }

  private resetBufferState(): void {
    // При смене источника прежние флаги «не декодировать» и «не удалось»
    // относятся к старому URL и мешать новому не должны.
    this.haltDjScratch();
    this.decodeFailed = null;
    this.decodeSkipped = null;
    this.haltBufferSource();
    this.bufferRoute = false;
    this.bufferOffset = 0;
    this.bufferRate = 1;
    this.vinylScratchActive = false;
    this.scratchDriven = false;
    this.scratchRelease = false;
    this.scratchRate = 0;
    this.scratchPosition = 0;
    this.decodeToken += 1;
    this.decodedUrl = null;
    this.decodedBuffer = null;
    this.decodeInFlight = null;
    this.decodeFailed = null;
    this.decodeSkipped = null;
  }

  private haltBufferSource(): void {
    const source = this.bufferSource;
    if (!source) {
      return;
    }
    this.bufferSource = null;
    this.bufferPlaying = false;
    source.onended = null;
    try {
      source.stop();
    } catch {
      // Источник уже остановлен.
    }
    try {
      source.disconnect();
    } catch {
      // Не был подключён.
    }
  }

  private stopBufferPlayback(): void {
    if (this.bufferPlaying) {
      this.syncBufferPosition();
    }
    this.haltBufferSource();
  }

  /** Запуск/перезапуск буфера с позиции `bufferOffset` на текущем темпе. */
  private startBufferSource(): boolean {
    const context = this.context;
    const buffer = this.decodedBuffer;
    const filter = this.filter;
    if (
      !context ||
      !buffer ||
      !filter ||
      this.backgroundActive ||
      !this.canUseDecodedBuffer()
    ) {
      return false;
    }
    this.haltBufferSource();
    const source = context.createBufferSource();
    source.buffer = buffer;
    const rate = this.targetRate();
    // Свежий источник ещё без автоматизации: скорость ставим напрямую, а
    // скретч потом сгладит её через setTargetAtTime (applyScratchRate).
    source.playbackRate.value = rate;
    source.connect(filter);
    source.onended = () => this.onBufferSourceEnded(source);
    this.bufferSource = source;
    this.bufferPlaying = true;
    this.bufferRate = rate;
    this.bufferStartedAt = context.currentTime;
    const offset = Math.min(
      Math.max(0, this.bufferOffset),
      Math.max(0, buffer.duration - 0.001),
    );
    source.start(0, offset);
    return true;
  }

  /** Делает буферный источник голосом скретча: если буфер уже звучит —
   * переиспользует его (никаких перезапусков на тиках), иначе запускает с
   * позиции под пальцем, а не с нуля (даже у конца дорожки). */
  private enterScratchVoice(): boolean {
    const buffer = this.decodedBuffer;
    if (!buffer) {
      return false;
    }
    if (this.bufferRoute && this.bufferPlaying && this.bufferSource) {
      this.scratchDriven = true;
      return true;
    }
    const safe = Math.min(
      Math.max(0, this.scratchPosition),
      Math.max(0, buffer.duration - 0.02),
    );
    if (!this.playBufferAt(safe)) {
      return false;
    }
    this.scratchDriven = true;
    return true;
  }

  /** Ведёт буферный источник скоростью руки. У кромок буфера скорость
   * душится, чтобы источник не доехал до конца и не оборвал скретч; если
   * сборка WebKit не умеет отрицательный `playbackRate` (`minValue >= 0`),
   * назад скорость не пускается — пластинка «замирает» на месте. */
  private applyScratchRate(rate: number): void {
    const source = this.bufferSource;
    const buffer = this.decodedBuffer;
    if (!source || !this.bufferPlaying || !buffer) {
      return;
    }
    this.syncBufferPosition();
    const position = this.bufferOffset;
    let limited = rate;
    if (limited < 0 && !this.canPlayBufferReverse(source)) {
      limited = 0;
    }
    const startRoom = position - SCRATCH_EDGE_MARGIN;
    const endRoom = buffer.duration - SCRATCH_EDGE_MARGIN - position;
    if (limited > 0) {
      limited = Math.min(limited, Math.max(0, endRoom) / SCRATCH_EDGE_HORIZON);
    } else if (limited < 0) {
      limited = Math.max(limited, -Math.max(0, startRoom) / SCRATCH_EDGE_HORIZON);
    }
    this.bufferRate = limited;
    this.setBufferPlaybackRate(limited, SCRATCH_RATE_SMOOTHING);
  }

  /** Умеет ли эта сборка WebKit читать буфер назад: отрицательный
   * `playbackRate` появился в свежей ветке main, поэтому судим по диапазону
   * AudioParam, а не по версии браузера. */
  private canPlayBufferReverse(source: AudioBufferSourceNode): boolean {
    const param = source.playbackRate as AudioParam & { minValue?: number };
    return typeof param.minValue === "number" && param.minValue < 0;
  }

  /** Ставит `playbackRate` источника: с экспоненциальным сглаживанием для
   * скретча или мгновенно для обычной смены темпа. Автоматизацию всегда
   * снимаем: иначе `setTargetAtTime` продолжит править скорость после
   * возврата к обычному темпу. */
  private setBufferPlaybackRate(rate: number, smoothing?: number): void {
    const source = this.bufferSource;
    if (!source) {
      return;
    }
    const param = source.playbackRate;
    const now = this.context?.currentTime ?? 0;
    if (typeof param.cancelScheduledValues === "function") {
      param.cancelScheduledValues(now);
    }
    if (
      smoothing !== undefined &&
      typeof param.setTargetAtTime === "function"
    ) {
      param.setTargetAtTime(rate, now, smoothing);
      return;
    }
    param.value = rate;
  }

  /** Возврат к обычному темпу после скретча без перезапуска источника: если
   * буфер звучит и его позиция рядом с рукой, поправляем только якорь учёта
   * и возвращаем темп (перезапуск был бы щелчком). Возвращает `false`, если
   * расхождение велико — тогда нужен честный seek. */
  private glueScratchRelease(position: number): boolean {
    if (!this.bufferPlaying || !this.bufferSource) {
      return false;
    }
    const current = this.bufferPositionNow();
    if (Math.abs(current - position) > SCRATCH_RELEASE_GLUE_SECONDS) {
      return false;
    }
    const clamped = Math.min(
      Math.max(0, position),
      this.decodedBuffer?.duration ?? position,
    );
    this.bufferOffset = clamped;
    this.bufferStartedAt = this.context?.currentTime ?? 0;
    this.setPosition(this.element, clamped);
    this.updateBufferRate(this.targetRate());
    return true;
  }

  /** Переводит передний план с элемента (или паузы) на буфер с позиции. */
  private playBufferAt(position: number): boolean {
    const buffer = this.decodedBuffer;
    if (!buffer || !this.canUseDecodedBuffer()) {
      return false;
    }
    let start = Number.isFinite(position) ? Math.max(0, position) : 0;
    if (start >= buffer.duration - 0.001) {
      start = 0;
    }
    this.haltBufferSource();
    this.bufferRoute = true;
    this.bufferOffset = start;
    this.element.pause();
    this.setPosition(this.element, start);
    return this.startBufferSource();
  }

  private seekBuffer(position: number): void {
    const buffer = this.decodedBuffer;
    if (!buffer) {
      this.setPosition(this.element, position);
      return;
    }
    const clamped = Math.min(Math.max(0, position), buffer.duration);
    const wasPlaying = this.bufferPlaying;
    if (wasPlaying) {
      this.haltBufferSource();
    }
    this.bufferOffset = clamped;
    this.setPosition(this.element, clamped);
    if (!wasPlaying) {
      return;
    }
    if (clamped >= buffer.duration - 0.001) {
      this.bufferOffset = buffer.duration;
      this.wantedPlay = false;
      this.onTimeUpdate?.();
      this.onEnded?.();
      return;
    }
    this.startBufferSource();
  }

  private syncBufferPosition(): void {
    if (!this.bufferPlaying || !this.context) {
      return;
    }
    const max = this.decodedBuffer?.duration ?? Number.POSITIVE_INFINITY;
    const now = this.context.currentTime;
    const elapsed = Math.max(0, now - this.bufferStartedAt);
    this.bufferOffset = Math.min(
      max,
      Math.max(0, this.bufferOffset + elapsed * this.bufferRate),
    );
    this.bufferStartedAt = now;
  }

  private bufferPositionNow(): number {
    if (!this.bufferPlaying || !this.context) {
      return this.bufferOffset;
    }
    const max = this.decodedBuffer?.duration ?? Number.POSITIVE_INFINITY;
    const elapsed = Math.max(0, this.context.currentTime - this.bufferStartedAt);
    return Math.min(
      max,
      Math.max(0, this.bufferOffset + elapsed * this.bufferRate),
    );
  }

  private updateBufferRate(rate: number): void {
    if (this.bufferPlaying) {
      // Сначала фиксируем позицию на старой скорости, потом меняем темп.
      this.syncBufferPosition();
    }
    this.bufferRate = rate;
    if (this.bufferSource) {
      this.setBufferPlaybackRate(rate);
    }
  }

  private onBufferSourceEnded(source: AudioBufferSourceNode): void {
    if (source !== this.bufferSource) {
      return;
    }
    this.bufferSource = null;
    if (!this.bufferPlaying) {
      return;
    }
    const buffer = this.decodedBuffer;
    this.bufferPlaying = false;
    try {
      source.disconnect();
    } catch {
      // Уже отключён.
    }
    if (this.vinylScratchActive && this.wantedPlay) {
      // Скретч не конец трека: если источник всё же доехал до кромки, на
      // следующем кадре скорости `enterScratchVoice` запустит буфер заново с
      // позиции руки, а плейлист не переключится.
      this.bufferOffset = this.bufferRate >= 0 ? (buffer?.duration ?? 0) : 0;
      this.scratchDriven = false;
      return;
    }
    this.bufferOffset = buffer?.duration ?? this.bufferPositionNow();
    this.wantedPlay = false;
    if (this.backgroundActive) {
      return;
    }
    this.onTimeUpdate?.();
    this.onEnded?.();
  }

  private applyMasterVolume(): void {
    if (!this.masterGain || !this.context) {
      return;
    }
    this.masterGain.gain.setTargetAtTime(
      this.masterVolume,
      this.context.currentTime,
      0.01,
    );
  }

  /** В установленной PWA iOS держит звук в фоне только при типе сессии
   * «playback»: иначе Safari считает вкладку обычным сайтом и глушит её. */
  private usePlaybackSession(): void {
    try {
      const session = (
        navigator as Navigator & { audioSession?: { type?: string } }
      ).audioSession;
      if (session) {
        session.type = "playback";
      }
    } catch {
      // Safari до 16.4 такого API не знает — медиаэлемент справится сам.
    }
  }

  /** На время записи сессии нужен и микрофон, и вывод: play-and-record. */
  private useRecordSession(): void {
    try {
      const session = (
        navigator as Navigator & { audioSession?: { type?: string } }
      ).audioSession;
      if (session) {
        session.type = "play-and-record";
      }
    } catch {
      // Safari до 16.4 такого API не знает.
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

  private applyPitchMode(audio: HTMLAudioElement = this.element): void {
    // Без этого Safari сохраняет тон и «9,53 см/с» звучит как обычная запись.
    // Свойство выставляем один раз при создании элемента: повторная запись
    // на каждом движении ручки строуба на iOS вызывает обрыв звука.
    const element = audio as HTMLAudioElement & {
      preservesPitch?: boolean;
      webkitPreservesPitch?: boolean;
    };
    if ("preservesPitch" in element && element.preservesPitch !== false) {
      element.preservesPitch = false;
    }
    if (
      "webkitPreservesPitch" in element &&
      element.webkitPreservesPitch !== false
    ) {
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

/** WAV PCM16 стерео из Int16-чанков, снятых AudioWorklet-ом. */
function encodeWavChunks(
  chunks: Int16Array<ArrayBuffer>[],
  sampleRate: number,
): Blob {
  let dataBytes = 0;
  for (const chunk of chunks) {
    dataBytes += chunk.length * 2;
  }
  const header = new DataView(new ArrayBuffer(44));
  const text = (offset: number, value: string) => {
    for (let index = 0; index < value.length; index += 1) {
      header.setUint8(offset + index, value.charCodeAt(index));
    }
  };
  text(0, "RIFF");
  header.setUint32(4, Math.min(0xffff_ffff, 36 + dataBytes), true);
  text(8, "WAVE");
  text(12, "fmt ");
  header.setUint32(16, 16, true);
  header.setUint16(20, 1, true);
  header.setUint16(22, 2, true);
  header.setUint32(24, sampleRate, true);
  header.setUint32(28, sampleRate * 4, true);
  header.setUint16(32, 4, true);
  header.setUint16(34, 16, true);
  text(36, "data");
  header.setUint32(40, Math.min(0xffff_ffff, dataBytes), true);
  const parts: BlobPart[] = [header.buffer];
  for (const chunk of chunks) {
    parts.push(
      new Uint8Array(chunk.buffer, chunk.byteOffset, chunk.byteLength),
    );
  }
  return new Blob(parts, { type: "audio/wav" });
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
