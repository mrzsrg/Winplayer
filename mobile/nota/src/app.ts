//! Приложение «Нота-203»: связывает деку, звук и ленту треков.
//!
//! Поведение повторяет мини-режим winplayer: защёлки транспорта, перемотка
//! на 16×, пауза, скорости 19/9, СШП и регуляторы каналов.

import {
  AudioEngine,
  RecordCancelledError,
  type RecordingResult,
} from "./audio";
import {
  buildDeck,
  deckImageSources,
  layout,
  type ButtonRef,
  type DeckRefs,
} from "./deck";
import {
  buildVinyl,
  vinylDjLayout,
  vinylImageSources,
  type VinylAction,
  type VinylRefs,
} from "./vinyl-ui";
import {
  VINYL_DISK_SPEED,
  VINYL_SCRATCH_RATE_MAX,
  VINYL_SEEK_HOLD_REPEAT_MS,
  VINYL_SEEK_SPEED_FACTOR,
  VINYL_SEEK_TIMELINE_SPEED,
  VinylDjMechanics,
  VinylMechanics,
  vinylDjRateStep,
  vinylPrevTarget,
  vinylScratchRateStep,
  type VinylPlayback,
} from "./vinyl";
import { WindowCarousel } from "./windows";
import {
  KNOB_TARGETS,
  NotaState,
  VU_SWEEP,
  notaAdvanceReels,
  notaApply,
  notaCounterOffset,
  notaHasTape,
  notaKnobAngle,
  notaMechanismLifted,
  notaPanelSprite,
  smoothVuDt,
  vuLevel,
  type NotaAction,
  type NotaStatus,
  type NotaPress,
} from "./nota";
import {
  addFiles,
  clearTracks,
  exportLibrary,
  extensionForMime,
  importLibrary,
  inspectAudioBlob,
  listTracks,
  putTrack,
  readTrackBytes,
  removeTrack,
  rereadTrack,
  storageUsage,
  updateDuration,
  type BlobHealth,
  type TrackRecord,
} from "./library";
import { SudokuUI } from "./sudoku-ui";
import { CardsUI } from "./cards-ui";
import { attachPinchZoom, type PinchZoom } from "./pinch";
import { describeError, diagClear, diagFormat, diagLog } from "./diag";
import { BUILD_ID } from "./build";
import { singleFlight } from "./single-flight";
import {
  STEM_MAX_SECONDS,
  StemCancelledError,
  renderStems,
  stemExportBaseName,
  type StemPair,
  type StemStage,
} from "./stems";

/** NOTA_REWIND_SPEED в wp-app: перемотка в 16 раз быстрее воспроизведения. */
const REWIND_SPEED = 16;
const SETTINGS_KEY = "nota203.settings";
const CURRENT_KEY = "nota203.current";
const VISITED_KEY = "nota203.visited";
/** Маркер «обработка стемов была прервана» (см. `restoreStemSafeMode`). */
const STEMS_INTERRUPT_KEY = "nota203.stems.interrupted";

/** Скретч «винила»: как часто позиция уходит в аудиодвижок, пока пластинка
 * в руке. На iOS (и в Windows с готовым буфером) звук тянется за рукой
 * переменной скоростью голоса (`setScratchRate`), поэтому seek лишь уточняет
 * позицию и закрепляет столл; без готового буфера позиция по-прежнему
 * доводится seek'ами. Паритет по позиции:
 * `VINYL_SCRATCH_SEEK_INTERVAL` в `crates/wp-app/src/main.rs`. */
const VINYL_SCRATCH_SEEK_MS = 25;
/** Скретч «винила»: рука замерла дольше этого — позиция закрепляется
 * (столл): один seek и без повторов, пока рука снова не тронется. На iOS
 * столл — это ещё и скорость звука 0: пластинка замирает на месте.
 * Паритет: `VINYL_SCRATCH_STALL_DELAY` в `crates/wp-app/src/main.rs`. */
const VINYL_SCRATCH_STALL_MS = 120;
/** Скретч «винила»: отступ от конца ленты, чтобы дотягивание руки до самого
 * конца не обрывало трек посреди скретча — конец придёт после отпускания.
 * Паритет: `VINYL_SCRATCH_END_MARGIN` в `crates/wp-app/src/main.rs`. */
const VINYL_SCRATCH_END_MARGIN = 0.01;

/** Сколько раз на один выбор трека пересоздаём его blob-ссылку, если элемент
 * отдал ошибку декодирования при читаемых байтах. Один раз лечит зависший
 * WebKit; настоящий неподдерживаемый кодек дальше просто показывает причину. */
const MEDIA_HEAL_ATTEMPTS = 1;

/** Сколько треков держим в памяти целиком (байты для свежих blob-ссылок).
 * Два — текущий и соседний: около 20–30 МБ, телефону посильно. */
const TRACK_BYTES_LIMIT = 2;

/** Коды MediaError → человекочитаемая причина (для диагностики на iPhone). */
const MEDIA_ERROR_REASONS: Record<number, string> = {
  1: "загрузка прервана",
  2: "ошибка сети или файла не скачан до конца",
  3: "файл не декодируется",
  4: "формат не поддерживается",
};

function audioErrorMessage(error: unknown): string {
  if (error instanceof MediaError) {
    return MEDIA_ERROR_REASONS[error.code] ?? `медиаошибка ${error.code}`;
  }
  if (error instanceof DOMException) {
    if (error.name === "NotAllowedError") {
      return "браузер заблокировал автозапуск — нажмите Play на деке";
    }
    return `${error.name}: ${error.message}`;
  }
  return error instanceof Error ? error.message : "неизвестная ошибка";
}

interface Settings {
  playLevels: [number, number];
  recordLevels: [number, number];
  noiseLevel: number;
  speed19: boolean;
  /** Общая громкость: бегунок «винила» управляет и «нотой». */
  volume: number;
  /** Громкость голоса DJ: отдельный бегунок DJ-вертушки. */
  djVolume: number;
}

/** Подготовленные стемы текущего трека: Blob-ы для сохранения и их
 * blob-ссылки для переключения источника. */
interface StemCache {
  trackId: string;
  pair: StemPair;
  vocalsUrl: string | null;
  instrumentalUrl: string | null;
}

interface StemTask {
  trackId: string;
  generation: number;
  progress: number;
  stage: StemStage;
  stageFraction: number;
  cancelled: boolean;
  promise: Promise<StemPair | null>;
}

/** Состояние пластинки «винила» в руке («диджейский» скретч): угол диска и
 * позиция звука следуют за пальцем. Паритет: `VinylScratch` в
 * `crates/wp-app/src/main.rs`; оценка скорости руки (`rate`, `lastTick`,
 * `lastTickPosition`) ведёт голос скретча (`playbackRate` буферного
 * источника на iOS, `ScratchVoice` в Windows). */
interface VinylScratchState {
  /** Угол пальца в момент захвата (рад): точка отсчёта для развёртки. */
  lastAngle: number;
  /** Накопленный поворот руки относительно точки захвата (рад): на столько
   * же повёрнута пластинка и на столько же сдвинута позиция звука. */
  accumulated: number;
  /** Угол пластинки в момент захвата (рад): к нему прибавляется поворот
   * руки. */
  discAngle: number;
  /** Позиция трека в момент захвата (с): к ней прибавляется поворот руки,
   * переведённый в секунды через скорость пластинки. */
  basePosition: number;
  /** Последняя вычисленная позиция: уходит в аудиодвижок на тике. */
  pending: number;
  /** Позиция, последний раз отправленная в аудиодвижок: пока она не
   * изменилась и рука не замерла, досылать нечего. */
  lastSent: number;
  /** Момент последнего движения руки (performance.now, мс): замерла дольше
   * `VINYL_SCRATCH_STALL_MS` — начинается столл. */
  lastMove: number;
  /** Момент последней отправки позиции (мс): отправки троттлятся
   * `VINYL_SCRATCH_SEEK_MS`. */
  lastSeek: number;
  /** Столл уже отправлен: замершая рука закрепляется одним seek'ом и не
   * досылается каждый кадр (на iOS seek перезапускает буферный источник). */
  stalled: boolean;
  /** Сглаженная скорость руки (секунд трека за секунду, знак — направление):
   * каждый кадр уходит в движок (`setScratchRate`). */
  rate: number;
  /** Момент прошлого тика скорости (performance.now, мс) и позиция звука на
   * нём (с): по ним считается производная позиции. */
  lastTick: number;
  lastTickPosition: number;
}

/** Ручное вращение DJ-пластинки: у второго плеера нет своей позиции
 * трека — только угол диска и отдельный голос скретча текущего трека.
 * Паритет: `VinylDjScratch` в `crates/wp-app/src/vinyl.rs`. */
interface VinylDjScratchState {
  lastAngle: number;
  accumulated: number;
  discAngle: number;
  rate: number;
  lastTick: number;
  lastTickAngle: number;
}

export class NotaApp {
  private readonly state = new NotaState();
  private readonly engine = new AudioEngine();
  private refs!: DeckRefs;
  /** Окно «винил»: DOM-раскладка и ссылки на кнопки. */
  private vinylRefs!: VinylRefs;
  private readonly vinylMech = new VinylMechanics();
  /** Второе DJ-окно винила: отдельная механика и голос скретча текущего трека. */
  private vinylDjRefs!: VinylRefs;
  private readonly vinylDjMech = new VinylDjMechanics();
  private vinylDjScratch: VinylDjScratchState | null = null;
  /** Громкость голоса DJ (0..1); общий бегунок основного винила её не трогает. */
  private djVolume = 0.7;
  /** Карусель окон: свайп «нота» ↔ «винил». */
  private carousel!: WindowCarousel;
  private activeWindow: "nota" | "vinyl" = "nota";
  /** Запрошенный запуск «винила»: звук ждёт касания иглы пластинки. */
  private vinylPendingStart = false;
  private tracks: TrackRecord[] = [];
  private currentIndex = 0;
  /**
   * Перемотка ленты. `silent` — удержание NEXT/PREV на «виниле»: звук стоит,
   * лента едет молча (в Windows её ведёт `seek_hold`), поэтому шум перемотки
   * не включается. `speed` — секунд ленты за секунду (16 у защёлки «Ноты»,
   * 10 у удержания на «виниле»).
   */
  private rewind: {
    dir: 1 | -1;
    position: number;
    speed: number;
    silent: boolean;
  } | null = null;
  /** Удержание NEXT/PREV на «виниле» при идущем звуке: как `seek_hold` в
   * wp-app, позиция переставляется шагами, а воспроизведение не глушится. */
  private vinylSeekLive = false;
  /** Накопитель шага живой перемотки, секунды (см. `tickRewind`). */
  private vinylSeekClock = 0;
  /** Скретч «винила»: пластинка в руке пальцем — угол диска и позиция звука
   * идут за рукой (см. `onVinylScratchBegin`). `null` — пластинка не в руке. */
  private vinylScratch: VinylScratchState | null = null;
  private readonly urls = new Map<string, string>();
  /** Байты треков в памяти. Blob из IndexedDB на iOS со временем перестаёт
   * открываться медиаэлементом, а ArrayBuffer — нет: из него собирается
   * свежий Blob для каждой загрузки. */
  private readonly trackBytes = new Map<string, ArrayBuffer>();
  /** Чтения байтов в полёте: параллельные запросы одного трека делят одно. */
  private readonly readingBytes = new Map<
    string,
    Promise<ArrayBuffer | null>
  >();
  /** Восстановления, уже идущие по трекам: лавина ошибок одного сбоя не
   * должна запускать его несколько раз одновременно. */
  private readonly recovering = new Map<string, Promise<boolean>>();
  /** Сколько раз уже пересоздавали blob-ссылку трека после ошибки элемента
   * при читаемых байтах (см. `healMediaUrl`). */
  private readonly healing = new Map<string, number>();
  private readonly needle = [0, 0];
  private raf = 0;
  private lastFrame = 0;
  private scale = 1;
  private clearArmed = false;
  private clearTimer = 0;
  private plateTimer = 0;
  /** Когда приложение ушло в фон: ошибки сразу после возврата — частый
   * спутник убийства процесса iOS, в журнал это нужно писать. */
  private lastHiddenAt = 0;
  private sudoku: SudokuUI | null = null;
  private cards: CardsUI | null = null;
  private pinch: PinchZoom | null = null;
  /** Щипок окна «винил»: отдельный от деки «Ноты». */
  private vinylPinch: PinchZoom | null = null;
  /** Щипок DJ-вертушки: свой экземпляр с фильтром по зоне #vinyl-dj. */
  private vinylDjPinch: PinchZoom | null = null;
  private pendingBackup: { blob: Blob; name: string } | null = null;
  /** Запись запускается или сохраняется: защищает от повторных нажатий REC. */
  private recordStarting = false;
  private recordStopping = false;
  /** Стемы текущего трека и задача их подготовки. */
  private stemCache: StemCache | null = null;
  private stemTask: StemTask | null = null;
  private stemGeneration = 0;
  /** Какой источник сейчас загружен в звук: микс или один из стемов. */
  private stemSource: "mix" | "vocals" | "instrumental" = "mix";
  /** Деку поставила на паузу подготовка стемов: после готовности или
   * отмены вернуть звук, если транспорт всё ещё Play. */
  private stemPausedDeck = false;
  private stemSaving = false;
  /** Безопасный режим стемов: CPU-инференс вместо WebGPU на следующий
   * запуск после того, как iOS убила PWA по лимиту памяти вкладки. */
  // В тестовой сборке Cloudflare Pages (`__NOTA_CF_TEST__`) CPU включён с
  // первого запуска: эксперимент — потоки в изолированном контексте, а
  // WebGPU-путь на iOS и так убивался по памяти.
  private stemsForceCpu = __NOTA_CF_TEST__;

  private readonly appEl: HTMLElement;
  private readonly deck: HTMLElement;
  private readonly boot: HTMLElement;
  private readonly plate: HTMLButtonElement;
  private readonly plateTitle: HTMLElement;
  private readonly plateMeta: HTMLElement;
  private readonly plateBar: HTMLElement;
  private readonly sheet: HTMLElement;
  private readonly backdrop: HTMLElement;
  private readonly trackList: HTMLElement;
  private readonly storage: HTMLElement;
  private readonly toast: HTMLElement;
  private readonly importInput: HTMLInputElement;
  private readonly restoreInput: HTMLInputElement;
  private readonly clearButton: HTMLButtonElement;
  private readonly backupButton: HTMLButtonElement;

  constructor() {
    this.appEl = must("app");
    this.deck = must("deck");
    this.boot = must("boot");
    this.plate = must<HTMLButtonElement>("plate");
    this.plateTitle = must("plate-title");
    this.plateMeta = must("plate-meta");
    this.plateBar = must("plate-bar");
    this.sheet = must("sheet");
    this.backdrop = must("sheet-backdrop");
    this.trackList = must("tracks");
    this.storage = must("storage");
    this.toast = must("toast");
    this.importInput = must<HTMLInputElement>("import");
    this.restoreInput = must<HTMLInputElement>("restore");
    this.clearButton = must<HTMLButtonElement>("clear");
    this.backupButton = must<HTMLButtonElement>("backup");
    this.engine.onError = (error) => {
      // Полная картина сбоя уходит в журнал: на iPhone это единственный
      // способ узнать, почему файл, который «иногда играет», не открылся.
      const track = this.tracks[this.currentIndex];
      diagLog("error", "звук: файл не открылся", {
        track: track?.name,
        error: describeError(error),
        reason: audioErrorMessage(error),
        blobSize: track?.blob.size ?? -1,
        blobType: track?.blob.type ?? "",
        readyState: this.engine.activeElement.readyState,
        networkState: this.engine.activeElement.networkState,
        background: this.engine.hiddenMode,
        backgroundAgoSec: this.lastHiddenAt
          ? Math.round((Date.now() - this.lastHiddenAt) / 1000)
          : 0,
      });
      console.warn("audio", error);
      void this.explainAudioError(error, track);
    };
    this.engine.onRecordError = (error) => {
      diagLog("error", "запись: сбой микрофона", describeError(error));
      // Защёлку снимаем, а сессию закрываем обычным путём: он освободит
      // микрофон и покажет причину сбоя.
      this.clearRecordingLatch();
      this.stopNotaRecording();
    };
    // Самолечение элемента просит свежий blob-адрес: прежний WebKit на iOS
    // после смены трека уже не открывает.
    this.engine.onFreshUrl = () => this.freshUrlForCurrent();
  }

  /**
   * Уточняет причину медиаошибки. Код 4 на iOS одинаково означает «кодек не
   * поддерживается» и «blob в IndexedDB потерял содержимое»; проверяем байты,
   * чтобы не пугать пользователя форматом файла, который просто стёрся.
   * `NotSupportedError` от `play()` — тот же сбой чтения, поэтому проверка
   * байтов и повторное чтение идут и для него.
   */
  private async explainAudioError(
    error: unknown,
    track: TrackRecord | undefined,
  ): Promise<void> {
    const mediaError =
      typeof MediaError !== "undefined" && error instanceof MediaError
        ? error
        : null;
    const notSupported =
      typeof DOMException !== "undefined" &&
      error instanceof DOMException &&
      error.name === "NotSupportedError";
    const decodeLoss =
      mediaError !== null && (mediaError.code === 3 || mediaError.code === 4);
    if (track && (decodeLoss || notSupported)) {
      // Событие ошибки могло прийти уже после восстановления или после
      // переключения трека: если в ленте уже другая запись, проверять
      // нечего — иначе один сбой рождает лавину повторных циклов и
      // устаревших тостов.
      const current = this.tracks[this.currentIndex];
      if (!current || current.id !== track.id || current.blob !== track.blob) {
        return;
      }
      const health = await inspectAudioBlob(track.blob);
      if (!health.ok) {
        await this.handleLostBlob(track, health);
        return;
      }
      if (decodeLoss) {
        diagLog("warn", "звук: файл читается, формат не открылся", {
          track: track.name,
          id: track.id,
          header: health.header,
          code: mediaError?.code,
        });
        // Байты целы — значит, завис сам медиаэлемент или его blob-ссылка
        // (WebKit «забывает» содержимое ссылки, не потеряв данные). Даём
        // треку новую ссылку из свежего чтения, прежде чем пугать кодеком.
        if (await this.healMediaUrl(track)) {
          return;
        }
        this.showToast(
          `Звук не открылся: ${audioErrorMessage(mediaError ?? error)} — файл читается, вероятно, кодек. Журнал — в шторке`,
        );
        return;
      }
      // NotSupportedError при читаемом файле — тот же залипший элемент:
      // пробуем новую blob-ссылку, и только потом показываем общий тост.
      if (await this.healMediaUrl(track)) {
        return;
      }
    }
    this.showToast(
      `Звук не открылся: ${audioErrorMessage(error)}. Подробности — в «Журнале»`,
    );
  }

  /**
   * Blob не читается: сначала пробуем вернуть данные повторным чтением из
   * IndexedDB — в живом процессе WebKit иногда «забывает» содержимое
   * blob'ов, а на диске байты обычно целы. Удалять трек и предлагать
   * копию имеем право только если и свежее чтение не помогло.
   */
  private async handleLostBlob(
    track: TrackRecord,
    health: BlobHealth,
  ): Promise<void> {
    const { result: recovered, initiated } = await this.recoverTrack(track);
    if (!recovered) {
      diagLog("error", "звук: содержимое трека потеряно", {
        track: track.name,
        id: track.id,
        reason: health.reason,
        header: health.header,
      });
      this.showToast(
        `Трек «${track.name}» не читается даже после повторного чтения — перезапустите плеер`,
      );
      return;
    }
    if (!initiated) {
      // Эту же поломку уже восстановил и перезагрузил другой вызов лавины
      // событий: побочные действия выполняются ровно один раз.
      return;
    }
    const current = this.tracks[this.currentIndex];
    if (current && current.id === track.id) {
      this.reloadCurrentSource(current);
    }
    this.showToast(
      `Трек «${track.name}» не читался — данные восстановлены из памяти`,
    );
  }

  /**
   * Читаемый blob не открылся медиаэлементом. Перечитываем трек из IndexedDB
   * и заменяем blob-ссылку — это то самое восстановление, которое на iPhone
   * возвращает звук, но без тоста «данные повреждены». Попытка ограничена
   * `MEDIA_HEAL_ATTEMPTS` на выбор трека, чтобы неподдерживаемый кодек не
   * перечитывался по кругу. Возвращает true, когда звук перезапущен.
   */
  private async healMediaUrl(track: TrackRecord): Promise<boolean> {
    const attempts = this.healing.get(track.id) ?? 0;
    if (attempts >= MEDIA_HEAL_ATTEMPTS) {
      return false;
    }
    this.healing.set(track.id, attempts + 1);
    // Сначала байты в память: даже если blob из IndexedDB перестал
    // открываться, свежий Blob из ArrayBuffer медиаэлемент примет.
    const bytes = await this.rememberTrackBytes(track);
    const { result: recovered, initiated } = await this.recoverTrack(track);
    if (!recovered && !bytes) {
      return false;
    }
    if (!initiated) {
      // Параллельный вызов уже перезагрузил деку с новой ссылкой.
      return true;
    }
    const current = this.tracks[this.currentIndex];
    if (current && current.id === track.id) {
      this.reloadCurrentSource(current);
      diagLog("info", "звук: ссылка трека пересоздана", {
        track: track.name,
        id: track.id,
        attempt: attempts + 1,
        fromMemory: bytes !== null,
      });
    }
    return true;
  }

  /** Пересоздаёт ссылку текущего источника после сбоя: для стема — свежий
   * blob-адрес стема с той же позиции, для микса — свежий адрес трека. */
  private reloadCurrentSource(track: TrackRecord): void {
    if (this.stemSource !== "mix" && this.stemCache?.trackId === track.id) {
      this.switchStemSource(this.stemSource);
      return;
    }
    this.loadTrack(track, this.freshUrl(track), this.isPlaying());
  }

  /**
   * Восстановление трека с дедупликацией: лавина событий ошибки одного сбоя
   * (отклонение `play()` и медиаошибки) приходит почти одновременно, и без
   * дедупликации каждое событие перезапускало бы полный цикл «перечитать →
   * заменить запись → перезагрузить деку». Повторные вызовы получают результат
   * первого и молча выходят: побочные действия (перезагрузка, тост) выполняет
   * только вызов с `initiated: true`.
   */
  private recoverTrack(
    track: TrackRecord,
  ): Promise<{ result: boolean; initiated: boolean }> {
    return singleFlight(this.recovering, track.id, () =>
      this.recoverTrackOnce(track),
    );
  }

  /**
   * Перечитывает трек из IndexedDB: если свежие байты читаются, подставляет
   * новую запись в ленту и сбрасывает устаревшую blob-ссылку. Возвращает
   * true, когда содержимое восстановилось без переустановки приложения.
   */
  private async recoverTrackOnce(track: TrackRecord): Promise<boolean> {
    let fresh: TrackRecord | undefined;
    try {
      fresh = await rereadTrack(track.id);
    } catch (error) {
      console.warn("recover", error);
      return false;
    }
    if (!fresh) {
      return false;
    }
    const health = await inspectAudioBlob(fresh.blob);
    if (!health.ok) {
      return false;
    }
    const index = this.tracks.findIndex((item) => item.id === track.id);
    if (index >= 0) {
      this.tracks[index] = fresh;
    }
    const url = this.urls.get(track.id);
    if (url) {
      URL.revokeObjectURL(url);
      this.urls.delete(track.id);
    }
    diagLog("info", "лента: трек восстановлен повторным чтением", {
      track: fresh.name,
      id: fresh.id,
    });
    return true;
  }

  async start(): Promise<void> {
    this.refs = buildDeck(this.deck, {
      onAction: (action) => this.onAction(action),
      onKnob: (index, level, live) => this.onKnob(index, level, live),
      onLogo: () => this.toggleSheet(),
    });
    // Второе окно плеера — виниловый проигрыватель; переключение — свайпом
    // по сцене.
    this.vinylRefs = buildVinyl(must("vinyl"), {
      onAction: (action) => this.onVinylAction(action),
      onButtonSound: () => {
        this.engine.unlock();
        this.engine.playEffect("vinyl_btn");
      },
      onSeekHold: (action, active) => this.onVinylSeekHold(action, active),
      onPitch: (level, live) => this.onVinylPitch(level, live),
      onVolume: (level, live) => this.onVinylVolume(level, live),
      getPitchLevel: () => this.vinylMech.pitchLevel,
      onScratchBegin: (angle) => this.onVinylScratchBegin(angle),
      onScratchMove: (angle) => this.onVinylScratchMove(angle),
      onScratchEnd: () => this.onVinylScratchEnd(true),
    });
    // Второе DJ-окно винила: своя раскладка и спрайты, общий транспорт и
    // строуб, но независимые громкость голоса скретча и угол диска.
    this.vinylDjRefs = buildVinyl(
      must("vinyl-dj"),
      {
        onAction: (action) => this.onVinylAction(action),
        onButtonSound: () => {
          this.engine.unlock();
          this.engine.playEffect("vinyl_btn");
        },
        onSeekHold: (action, active) => this.onVinylSeekHold(action, active),
        onPitch: (level, live) => this.onVinylPitch(level, live),
        onVolume: (level, live) => this.onVinylDjVolume(level, live),
        getPitchLevel: () => this.vinylDjMech.pitchLevel,
        onScratchBegin: (angle) => this.onVinylDjScratchBegin(angle),
        onScratchMove: (angle) => this.onVinylDjScratchMove(angle),
        onScratchEnd: () => this.onVinylDjScratchEnd(),
      },
      { layout: vinylDjLayout, kind: "dj" },
    );
    this.carousel = new WindowCarousel(
      must("stage"),
      must("stage-track"),
      [must("page-nota"), must("page-vinyl")],
      {
        onChange: (index) =>
          this.onWindowChange(index === 1 ? "vinyl" : "nota"),
        // Увеличенное окно не свайпают: палец на увеличенной деке ведёт
        // панораму, а не переключает окна.
        locked: () =>
          (this.pinch?.scale ?? 1) > 1.0001 ||
          (this.vinylPinch?.scale ?? 1) > 1.0001 ||
          (this.vinylDjPinch?.scale ?? 1) > 1.0001,
      },
    );
    this.restoreSettings();
    this.restoreStemSafeMode();
    this.engine.setDjVolume(this.djVolume);
    this.engine.setRecordLevels(this.state.recordLevels);
    this.bindUi();
    this.bindButtons();
    this.bindMediaSession();
    await Promise.all([this.preloadSprites(), this.loadLibrary()]);
    this.boot.classList.add("done");
    window.setTimeout(() => this.boot.remove(), 450);
    this.refs.root.classList.add("ready");
    // Щипок считаем сами: standalone-PWA на iOS не умеет системный зум.
    // Каждое окно зумится только само: щипок на «виниле» не трогает деку
    // «Ноты» (и наоборот) — иначе увеличенная скрытая страница «вылезала»
    // бы из-за карусели поверх соседнего окна.
    const gameClosed = () =>
      !this.appEl.classList.contains("sudoku-open") &&
      !this.appEl.classList.contains("cards-open");
    const within = (target: EventTarget | null, selector: string): boolean => {
      const element =
        target instanceof Element
          ? target
          : target instanceof Node
            ? target.parentElement
            : null;
      return Boolean(element?.closest(selector));
    };
    const mainVinylZoomed = () =>
      (this.vinylPinch?.scale ?? 1) > 1.0001;
    const djVinylZoomed = () =>
      (this.vinylDjPinch?.scale ?? 1) > 1.0001;
    this.pinch = attachPinchZoom(this.appEl, this.deck, {
      enabled: () => this.activeWindow === "nota" && gameClosed(),
    });
    // Основной и DJ-винил живут на одной странице: фильтр по зоне не даёт
    // щипку одного плеера одновременно масштабировать соседний.
    this.vinylPinch = attachPinchZoom(this.appEl, this.vinylRefs.root, {
      enabled: () =>
        this.activeWindow === "vinyl" && gameClosed() && !djVinylZoomed(),
      match: (target) => within(target, "#vinyl"),
      onActive: (active) =>
        this.vinylRefs.window.classList.toggle("is-zoomed", active),
    });
    this.vinylDjPinch = attachPinchZoom(this.appEl, this.vinylDjRefs.root, {
      enabled: () =>
        this.activeWindow === "vinyl" && gameClosed() && !mainVinylZoomed(),
      match: (target) => within(target, "#vinyl-dj"),
      onActive: (active) =>
        this.vinylDjRefs.window.classList.toggle("is-zoomed", active),
    });
    this.resize();
    window.addEventListener("resize", () => this.resize());
    window.addEventListener("orientationchange", () =>
      window.setTimeout(() => this.resize(), 120),
    );
    const observer = new ResizeObserver(() => this.resize());
    for (const element of [
      this.deck,
      this.vinylRefs.root,
      this.vinylDjRefs.root,
    ]) {
      observer.observe(element);
    }
    document.addEventListener("visibilitychange", () => {
      this.lastFrame = 0;
      // iOS часто убивает приложение в фоне: журнал отмечает границу, и
      // потом видно, случился ли сбой сразу после возврата из фона —
      // тогда blob в IndexedDB мог вернуться пустым.
      if (document.hidden) {
        this.lastHiddenAt = Date.now();
        diagLog("info", "приложение свёрнуто");
        // iOS приостанавливает AudioContext в фоне и вместе с ним глушит
        // всё, что идёт через граф. Уводим звук на обычный медиаэлемент,
        // который система продолжает играть при заблокированном экране.
        this.engine.enterBackground();
      } else {
        if (this.lastHiddenAt !== 0) {
          diagLog("info", "приложение раскрыто", {
            awaySec: Math.round((Date.now() - this.lastHiddenAt) / 1000),
          });
          this.lastHiddenAt = 0;
        }
        // Возвращаемся к графу (СШП и VU) и поднимаем контекст.
        this.engine.enterForeground();
      }
      this.kick();
    });
    // Восстановление из bfcache (кнопка «назад»): контекст тоже спал.
    window.addEventListener("pageshow", () => this.engine.enterForeground());
    // Закрытие приложения (свайп из списка задач, закрытие вкладки, уход со
    // страницы): в отличие от сворачивания, продолжать звук некому. `pagehide`
    // — единственное событие, которое WebKit отдаёт перед выгрузкой; журнал
    // покажет, дошло ли оно на конкретном iPhone (в режиме PWA событие может
    // не прийти, тогда звук глушится системой вместе с процессом).
    window.addEventListener("pagehide", (event) => {
      const playing = this.isPlaying();
      this.lastHiddenAt = 0;
      diagLog("info", "приложение закрыто — звук остановлен", {
        persisted: event.persisted,
        hidden: document.hidden,
        playing,
      });
      this.cancelStemTask();
      this.engine.shutdown();
      if ("mediaSession" in navigator) {
        navigator.mediaSession.playbackState = "none";
      }
    });
    this.refreshAll();
    this.paintKnobs();
    this.paintReels();
    this.paintCounter();
    this.updateMediaSession();
    this.maybeFirstRun();
    for (const audio of [this.engine.element, this.engine.background]) {
      audio.hidden = true;
      document.body.append(audio);
    }
    // Слушаем оба тракта через движок: в фоне события приходят от
    // background-элемента, на переднем плане — от элемента с графом.
    this.engine.onEnded = () => this.onTrackEnded();
    this.engine.onTimeUpdate = () => {
      this.updateProgress();
      this.syncPositionState();
    };
    // iOS не отдаёт длительность части MP3 до первого воспроизведения:
    // как только медиаэлемент назвал метаданные, дописываем длительность
    // в ленту и IndexedDB.
    this.engine.onLoadedMetadata = () => void this.fixDuration();
  }

  // ── Разметка и настройки ───────────────────────────────────────────────

  private bindUi(): void {
    this.plate.addEventListener("click", () => this.openSheet());
    must<HTMLButtonElement>("sheet-close").addEventListener("click", () =>
      this.closeSheet(),
    );
    this.backdrop.addEventListener("click", () => this.closeSheet());
    this.importInput.addEventListener("change", () => void this.importFiles());
    this.backupButton.addEventListener("click", () => void this.saveBackup());
    this.restoreInput.addEventListener("change", () => void this.restoreBackup());
    this.clearButton.addEventListener("click", () => void this.clearLibrary());
    must("diag").addEventListener("click", () => this.openDiag());
    must("diag-close").addEventListener("click", () => this.closeDiag());
    must("diag-copy").addEventListener("click", () => void this.copyDiag());
    must("diag-clear").addEventListener("click", () => {
      diagClear();
      this.renderDiag();
      this.showToast("Журнал очищен");
    });
    must("diag-gpu-reset").addEventListener("click", () => {
      this.resetStemSafeMode();
    });
    document.addEventListener("keydown", (event) => this.onKey(event));
  }

  private bindButtons(): void {
    for (const button of this.refs.buttons) {
      const refresh = () => this.refreshButtons();
      button.element.addEventListener("pointerup", refresh);
      button.element.addEventListener("pointercancel", refresh);
      button.element.addEventListener("pointerleave", refresh);
      button.element.addEventListener("click", (event) => event.preventDefault());
    }
  }

  private bindMediaSession(): void {
    if (!("mediaSession" in navigator)) {
      return;
    }
    const session = navigator.mediaSession;
    const handlers: [MediaSessionAction, MediaSessionActionHandler][] = [
      [
        "play",
        () => {
          if (this.activeWindow === "vinyl" && !this.isPlaying()) {
            // Кнопка Play повторяет механику «винила»: старт по касанию иглы.
            this.onVinylAction("play");
            return;
          }
          if (this.state.transport !== "play") {
            this.onAction("play");
          } else if (this.state.paused) {
            this.onAction("pause");
          }
        },
      ],
      [
        "pause",
        () => {
          if (this.state.transport === "play" && !this.state.paused) {
            this.onAction("pause");
          }
        },
      ],
      [
        "nexttrack",
        () => {
          this.select(this.currentIndex + 1, this.wantsPlayback());
        },
      ],
      [
        "previoustrack",
        () => {
          this.select(this.currentIndex - 1, this.wantsPlayback());
        },
      ],
    ];
    for (const [action, handler] of handlers) {
      try {
        session.setActionHandler(action, handler);
      } catch {
        // Safari не знает часть действий — это нормально.
      }
    }
  }

  private onKey(event: KeyboardEvent): void {
    if (event.target instanceof HTMLInputElement) {
      return;
    }
    switch (event.key) {
      case " ":
        event.preventDefault();
        this.onAction(this.isPlaying() ? "pause" : "play");
        break;
      case "ArrowLeft":
        event.preventDefault();
        this.onAction("prev");
        break;
      case "ArrowRight":
        event.preventDefault();
        this.onAction("next");
        break;
      case "s":
        this.onAction("stop");
        break;
      case "p":
        this.onAction("power");
        break;
      case "n":
        this.onAction("noise");
        break;
      case "l":
        this.toggleSheet();
        break;
      case "Escape":
        this.closeSheet();
        break;
    }
  }

  private restoreSettings(): void {
    try {
      const raw = localStorage.getItem(SETTINGS_KEY);
      if (!raw) {
        return;
      }
      const settings = JSON.parse(raw) as Partial<Settings>;
      if (settings.playLevels) {
        this.state.playLevels = [...settings.playLevels];
      }
      if (settings.recordLevels) {
        this.state.recordLevels = [...settings.recordLevels];
      }
      if (typeof settings.noiseLevel === "number") {
        this.state.noiseLevel = settings.noiseLevel;
      }
      if (typeof settings.speed19 === "boolean") {
        this.state.speed19 = settings.speed19;
      }
      if (typeof settings.volume === "number") {
        this.engine.setVolume(settings.volume);
      }
      if (typeof settings.djVolume === "number") {
        this.djVolume = clamp(settings.djVolume, 0, 1);
        this.engine.setDjVolume(this.djVolume);
      }
    } catch {
      // Битые настройки не должны мешать запуску.
    }
  }

  private saveSettings(): void {
    const settings: Settings = {
      playLevels: this.state.playLevels,
      recordLevels: this.state.recordLevels,
      noiseLevel: this.state.noiseLevel,
      speed19: this.state.speed19,
      volume: this.engine.volume,
      djVolume: this.djVolume,
    };
    try {
      localStorage.setItem(SETTINGS_KEY, JSON.stringify(settings));
    } catch {
      // Приватный режим — переживём.
    }
  }

  /**
   * Если WebGPU-инференс стемов убивал приложение по лимиту памяти
   * вкладки, безопасный режим (CPU-WASM) держится для всей сборки: на
   * iPhone 15 Pro WebGPU-путь MDX-сети падал при каждом запуске, и
   * пробовать его снова в той же сборке — только тратить время. Маркер
   * в localStorage хранит BUILD_ID прервавшейся сборки; при смене
   * BUILD_ID (новая публикация с фиксами) WebGPU получает ещё одну
   * попытку. Ручной сброс — кнопка в «Журнале».
   */
  private restoreStemSafeMode(): void {
    try {
      const marked = localStorage.getItem(STEMS_INTERRUPT_KEY);
      if (!marked) {
        return;
      }
      if (marked !== BUILD_ID) {
        // Прерывание было на прежней сборке: новую пробуем на WebGPU.
        localStorage.removeItem(STEMS_INTERRUPT_KEY);
        return;
      }
      this.stemsForceCpu = true;
      diagLog("info", "стемы: безопасный режим", {
        reason: "WebGPU этой сборки убивался по памяти — инференс на CPU",
      });
      this.showToast(
        "Безопасный режим стемов (CPU): WebGPU этой сборки убивался по памяти. Сброс — в «Журнале»",
      );
    } catch {
      // Приватный режим: маркер недоступен — работаем как обычно.
    }
  }

  /** Обработка началась: запоминаем BUILD_ID, чтобы при обрыве приложения
   * следующая сессия знала, какая сборка убивалась. */
  private markStemProcessing(): void {
    try {
      localStorage.setItem(STEMS_INTERRUPT_KEY, BUILD_ID);
    } catch {
      // Приватный режим — безопасный режим потом не включится, не страшно.
    }
  }

  private clearStemInterrupt(): void {
    try {
      localStorage.removeItem(STEMS_INTERRUPT_KEY);
    } catch {
      // Нечего чистить — и не страшно.
    }
  }

  /** Ручной сброс безопасного режима: следующая попытка — снова WebGPU. */
  private resetStemSafeMode(): void {
    this.stemsForceCpu = false;
    this.clearStemInterrupt();
    diagLog("info", "стемы: безопасный режим сброшен", { next: "webgpu" });
    this.showToast(
      "Безопасный режим сброшен — следующий запуск пойдёт на WebGPU",
    );
  }

  /**
   * Потолок потоков WASM для CPU-инференса. Обычно всегда 1: многопоточность
   * выключена до проверки на живом устройстве — в Chromium (в т.ч. headless)
   * ORT с numThreads>1 жёстко роняет Worker, а на iOS Safari проверить нельзя.
   * Однопоточный CPU-путь доказанно стабилен на iPhone. Механизм потоков
   * (maxThreads в worker'е, фолбэк на один поток) сохранён.
   *
   * Исключение — тестовая сборка Cloudflare Pages (`__NOTA_CF_TEST__`): там
   * страница отдаётся с COOP/COEP-заголовками (crossOriginIsolated →
   * SharedArrayBuffer), и проверяем, сможет ли iOS Safari крутить ORT в
   * 2 потока. Воркер срезает поток по crossOriginIsolated и имеет фолбэк.
   */
  private stemMaxThreads(): number {
    if (!__NOTA_CF_TEST__) {
      return 1;
    }
    const cores =
      typeof navigator !== "undefined"
        ? navigator.hardwareConcurrency || 2
        : 2;
    return Math.min(2, cores);
  }

  // ── Механика ───────────────────────────────────────────────────────────

  private onAction(action: NotaAction, playSound = true): void {
    this.engine.unlock();
    const press = notaApply(this.state, action);
    // Пока нейросеть делит трек, дека стоит: Play/Пауза не должны её
    // будить, а Stop/выключение питания снимают намерение «продолжить
    // после готовности» (сама обработка дойдёт в фоне и попадёт в кэш).
    if (this.stemPausedDeck || this.stemProcessingActive()) {
      if (action === "play" || action === "pause") {
        this.state.paused = true;
        press.status.paused = true;
      }
      // Включение питания при защёлкнутом Play, пока идёт разделение:
      // катушки не должны крутиться, пока стемы готовятся.
      if (
        action === "power" &&
        this.state.powerOn &&
        this.stemProcessingActive() &&
        this.state.transport === "play" &&
        !this.state.recording
      ) {
        this.state.paused = true;
        press.status.paused = true;
      }
      if (this.stemPausedDeck) {
        if (action === "stop" || (action === "power" && !this.state.powerOn)) {
          this.dropStemHold();
          press.status.paused = false;
        }
      }
    }
    // Звуки нажатий — механика деки «Ноты»; кнопки «винила» молчат.
    if (playSound) {
      this.playPressSounds(press);
    }
    // key:one — самая левая маленькая клавиша под индикаторами VU — кнопка
    // вызова встроенного судоку. Как в настоящем механизме: клавиша отпружинивает
    // и щёлкает, но само действие принадлежит игре, а не магнитофону.
    if (action === "key:one") {
      this.openSudoku();
      return;
    }
    // key:two — соседняя справа клавиша: карточные игры (свободная ячейка,
    // косынка и дурак). Игры живут в своей панели, магнитофон продолжает
    // играть, а дека уезжает вверх так же, как при судоку.
    if (action === "key:two") {
      this.openCards();
      return;
    }
    this.applyAudio(action, press.status);
    this.syncPlaybackState();
    this.refreshButtons();
    this.refreshPowerVisuals();
    this.updatePlate();
    this.showPlate();
    // «1-4» и «3-2» — защёлки стемов, «00» — сохранение стемов. Звук нажатия
    // уже прозвучал выше; сама работа (разделение, переключение источника)
    // асинхронная, поэтому не задерживает щелчок и возврат из onAction.
    if (action === "key:oneFour" || action === "key:threeTwo") {
      void this.applyStemMode();
    } else if (action === "key:zeroZero") {
      void this.saveStems();
    }
    // Сброс счётчика — механическая кнопка (как `NotaCounterReset` в
    // nota.rs): работает и при выключенном питании. Кадр перерисовывает
    // ленты только пока вращаются катушки, а без питания (и на паузе) они
    // стоят, поэтому без этого вызова цифры остались бы старыми.
    if (action === "counterReset") {
      this.paintCounter();
    }
    this.kick();
  }

  // ── Стемы: вокал / инструментал ─────────────────────────────────────────

  private currentTrack(): TrackRecord | undefined {
    return this.tracks[this.currentIndex];
  }

  private stemReadyFor(track: TrackRecord): boolean {
    return this.stemCache !== null && this.stemCache.trackId === track.id;
  }

  /** Отменяет идущее разделение (если есть) и снимает удержание деки. */
  private cancelStemTask(): void {
    this.stemGeneration += 1;
    if (this.stemTask) {
      this.stemTask.cancelled = true;
      this.stemTask = null;
    }
    if (this.stemPausedDeck) {
      this.stemPausedDeck = false;
      // Удержание само ставило state.paused; возвращаем исходное намерение
      // «играть», не запуская звук здесь — это сделает вызывающий код.
      this.state.paused = false;
    }
  }

  /** Полный сброс стемов текущего трека: защёлки, кэш и blob-ссылки. */
  private resetStemState(): void {
    this.cancelStemTask();
    this.state.stem = "mix";
    this.stemSource = "mix";
    if (this.stemCache) {
      if (this.stemCache.vocalsUrl) {
        URL.revokeObjectURL(this.stemCache.vocalsUrl);
      }
      if (this.stemCache.instrumentalUrl) {
        URL.revokeObjectURL(this.stemCache.instrumentalUrl);
      }
      this.stemCache = null;
    }
  }

  /** Blob-ссылка на готовый стем; создаётся один раз и переиспользуется. */
  private stemUrlFor(mode: "vocals" | "instrumental"): string {
    const cache = this.stemCache;
    const track = this.currentTrack();
    if (!cache || !track || cache.trackId !== track.id) {
      return "";
    }
    const key = mode === "vocals" ? "vocalsUrl" : "instrumentalUrl";
    if (!cache[key]) {
      cache[key] = URL.createObjectURL(cache.pair[mode]);
    }
    return cache[key];
  }

  /** Свежая blob-ссылка на стем: WebKit на iOS не открывает старый адрес
   * повторно после смены src. */
  private freshStemUrl(mode: "vocals" | "instrumental"): string {
    const cache = this.stemCache;
    const track = this.currentTrack();
    if (!cache || !track || cache.trackId !== track.id) {
      return "";
    }
    const key = mode === "vocals" ? "vocalsUrl" : "instrumentalUrl";
    const previous = cache[key];
    if (previous) {
      URL.revokeObjectURL(previous);
      cache[key] = null;
    }
    const url = URL.createObjectURL(cache.pair[mode]);
    cache[key] = url;
    return url;
  }

  /** Ошибка/невозможность стемов: отжимаем защёлку и сообщаем причину. */
  private revertStemLatch(message: string): void {
    this.cancelStemTask();
    this.state.stem = "mix";
    this.stemSource = "mix";
    this.refreshButtons();
    this.updatePlate();
    this.showToast(message);
    this.kick();
  }

  /**
   * Пауза на время разделения: как `stem_holds_playback` в wp-app.
   * `engine.pause()` сам по себе не останавливает катушки и `isPlaying()`
   * (они смотрят на `state.paused`), поэтому ставим и механическую паузу.
   */
  private holdDeckForStems(): void {
    if (this.stemPausedDeck || !this.isPlaying()) {
      return;
    }
    this.stemPausedDeck = true;
    this.state.paused = true;
    this.engine.pause();
    this.syncPlaybackState();
  }

  /**
   * Снимает удержание деки без возобновления звука (Stop, выключение
   * питания): задача разделения продолжается в фоне и попадёт в кэш.
   */
  private dropStemHold(): void {
    if (!this.stemPausedDeck) {
      return;
    }
    this.stemPausedDeck = false;
    this.state.paused = false;
  }

  /**
   * Снимает удержание деки: возвращает `state.paused = false` и, если звук
   * должен играть (транспорт Play, питание есть), запускает его. В пути
   * успешного завершения разделения `resume = false`: звук запустит
   * `switchStemSource` уже на готовом стеме, без короткого возврата микса.
   */
  private releaseStemHold(resume = true): boolean {
    if (!this.stemPausedDeck) {
      return false;
    }
    this.stemPausedDeck = false;
    this.state.paused = false;
    if (resume && this.isPlaying()) {
      this.engine.play();
    }
    return true;
  }

  /** Идёт разделение под активной защёлкой стемов: пока оно не готово,
   * дека не должна играть (даже если её пытаются запустить Play/Паузой). */
  private stemProcessingActive(): boolean {
    return this.stemTask !== null && this.state.stem !== "mix";
  }

  /** Было ли намерение играть до паузы ради стемов: выбор трека и
   * переключение на соседний должны продолжить звук, а не оставить паузу. */
  private wantsPlayback(): boolean {
    return (
      this.isPlaying() ||
      (this.stemPausedDeck &&
        this.state.powerOn &&
        this.state.transport === "play" &&
        !this.state.recording)
    );
  }

  /** Переключает источник текущего трека с сохранением позиции и намерения
   * играть (микс ↔ вокал ↔ инструментал). */
  private switchStemSource(mode: "mix" | "vocals" | "instrumental"): void {
    const track = this.currentTrack();
    if (!track) {
      return;
    }
    const position = this.engine.currentTime;
    const autoplay = this.isPlaying();
    if (mode === "mix") {
      if (this.stemSource === "mix") {
        this.engine.seek(position);
        if (autoplay) {
          this.engine.play();
        } else {
          this.engine.pause();
        }
        return;
      }
      const url = this.freshUrl(track);
      this.stemSource = "mix";
      this.engine.loadAt(
        url,
        autoplay,
        position,
        track.name,
        this.trackBytes.get(track.id) ?? null,
        true,
      );
      this.prepareTrack(track);
      return;
    }
    const cache = this.stemCache;
    if (!cache || cache.trackId !== track.id) {
      return;
    }
    const url = this.freshStemUrl(mode);
    this.stemSource = mode;
    this.engine.loadAt(url, autoplay, position, track.name, null, false);
  }

  /** Запускает (или находит уже идущее) разделение текущего трека. */
  private ensureStems(track: TrackRecord): Promise<StemPair | null> {
    if (this.stemCache && this.stemCache.trackId === track.id) {
      return Promise.resolve(this.stemCache.pair);
    }
    if (this.stemTask && this.stemTask.trackId === track.id) {
      return this.stemTask.promise;
    }
    this.cancelStemTask();
    const generation = this.stemGeneration;
    const task: StemTask = {
      trackId: track.id,
      generation,
      progress: 0,
      stage: "model",
      stageFraction: 0,
      cancelled: false,
      promise: Promise.resolve(null),
    };
    this.stemTask = task;
    task.promise = this.runStemTask(track, task);
    return task.promise;
  }

  private isStemTaskStale(task: StemTask): boolean {
    return (
      task.cancelled ||
      task.generation !== this.stemGeneration ||
      this.stemTask !== task
    );
  }

  private async runStemTask(
    track: TrackRecord,
    task: StemTask,
  ): Promise<StemPair | null> {
    let pair: StemPair | null = null;
    let errorMessage: string | null = null;
    let backend = "";
    const startedAt = performance.now();
    try {
      const bytes = await this.rememberTrackBytes(track);
      if (this.isStemTaskStale(task)) {
        return null;
      }
      if (!bytes) {
        throw new Error("не удалось прочитать файл трека");
      }
      const buffer = await this.engine.decodeForStems(bytes);
      if (this.isStemTaskStale(task)) {
        return null;
      }
      if (buffer.duration > STEM_MAX_SECONDS + 0.05) {
        throw new Error("трек длиннее 10 минут — разделение недоступно");
      }
      diagLog("info", "стемы: старт", {
        track: track.name,
        seconds: Math.round(buffer.duration * 10) / 10,
        safeMode: this.stemsForceCpu,
      });
      this.markStemProcessing();
      let lastMilestone = -1;
      let rendered: StemPair;
      try {
        rendered = await renderStems(buffer, {
          onProgress: (fraction, stage, stageFraction) => {
            if (this.isStemTaskStale(task)) {
              return;
            }
            const previousStage = task.stage;
            task.progress = fraction;
            if (stage) {
              task.stage = stage;
            }
            if (stageFraction !== undefined) {
              task.stageFraction = stageFraction;
            }
            if (stage === "separate" && previousStage !== "separate") {
              diagLog("info", "стемы: обработка", {
                backend: backend || "?",
              });
            }
            if (stage === "separate" && stageFraction !== undefined) {
              const milestone = Math.min(3, Math.floor(stageFraction * 4));
              if (milestone > lastMilestone) {
                lastMilestone = milestone;
                diagLog("info", "стемы: прогресс", {
                  percent: Math.round(stageFraction * 100),
                });
              }
            }
            this.updateStemProgress();
          },
          onBackend: (readyBackend, runtime, threads) => {
            backend = readyBackend;
            diagLog("info", "стемы: рантайм", {
              backend: readyBackend,
              runtime: runtime ?? "?",
              threads: threads ?? "?",
            });
            if (readyBackend !== "webgpu" && !this.isStemTaskStale(task)) {
              this.showToast(
                "WebGPU недоступен: разделение на этом устройстве идёт очень медленно",
              );
            }
          },
          forceCpu: this.stemsForceCpu,
          maxThreads: this.stemMaxThreads(),
          isCancelled: () => this.isStemTaskStale(task),
        });
      } finally {
        const usedSafeMode = this.stemsForceCpu;
        // В тестовой сборке CPU принудительный для каждого запуска.
        this.stemsForceCpu = __NOTA_CF_TEST__;
        if (!usedSafeMode) {
          // WebGPU-путь дожил до конца (успех или ошибка, но приложение
          // живо): эта сборка не убивается — безопасный режим не нужен.
          this.clearStemInterrupt();
        }
        // В безопасном режиме маркер остаётся: для этой сборки WebGPU
        // считается фатальным, пока не приедет новый BUILD_ID или пока
        // пользователь не сбросит режим в «Журнале».
      }
      if (this.isStemTaskStale(task)) {
        return null;
      }
      pair = rendered;
      diagLog("info", "стемы: готово", {
        ms: Math.round(performance.now() - startedAt),
        backend: backend || "?",
      });
    } catch (error) {
      if (error instanceof StemCancelledError || this.isStemTaskStale(task)) {
        return null;
      }
      console.warn("stems", error);
      diagLog("error", "стемы: разделение не удалось", describeError(error));
      errorMessage =
        error instanceof Error ? error.message : "не удалось разделить трек";
    }
    if (this.isStemTaskStale(task)) {
      return null;
    }
    this.stemTask = null;
    // Снимаем удержание до переключения источника: `switchStemSource`
    // смотрит на `isPlaying()`, чтобы понять, играть ли дальше. При ошибке
    // источник остаётся миксом, поэтому там звук возобновляется сразу.
    this.releaseStemHold(pair === null);
    if (pair === null) {
      // Ошибка: откатываем защёлку на микс (если она была на стеме) и
      // возвращаем звук, если дека стояла на паузе ради обработки.
      if (this.state.stem !== "mix") {
        this.state.stem = "mix";
        this.stemSource = "mix";
        this.refreshButtons();
      }
      this.updatePlate();
      this.showToast(errorMessage ?? "Не удалось разделить трек на стемы");
      this.kick();
      return null;
    }
    // Успех: кэшируем стемы и переключаем источник на выбранную защёлку
    // (если пользователь успел вернуться на микс — просто оставляем микс).
    this.stemCache = {
      trackId: track.id,
      pair,
      vocalsUrl: null,
      instrumentalUrl: null,
    };
    if (this.state.stem !== "mix") {
      this.switchStemSource(this.state.stem);
    }
    this.syncPlaybackState();
    this.refreshButtons();
    this.updatePlate();
    this.kick();
    return pair;
  }

  private updateStemProgress(): void {
    if (this.state.recording || !this.stemTask) {
      return;
    }
    this.showPlate();
    this.updateProgress();
  }

  /** Клавиши «1-4»/«3-2»: защёлка уже переключена механикой; здесь —
   * подготовка стемов и переключение звука. */
  private async applyStemMode(): Promise<void> {
    const mode = this.state.stem;
    if (mode === "mix") {
      // Возврат на микс: удержание снимаем и продолжаем играть, а само
      // разделение (как в Rust) не отменяем — оно дойдёт в фоне и результат
      // останется в кэше трека.
      this.releaseStemHold();
      if (this.stemSource !== "mix") {
        this.switchStemSource("mix");
      }
      this.syncPlaybackState();
      this.refreshButtons();
      this.updatePlate();
      this.kick();
      return;
    }
    const track = this.currentTrack();
    if (!track) {
      this.revertStemLatch("Нет трека для разделения на стемы");
      return;
    }
    if (track.duration > STEM_MAX_SECONDS) {
      this.revertStemLatch("Трек длиннее 10 минут — стемы недоступны");
      return;
    }
    if (!this.engine.ready) {
      this.revertStemLatch("Разделение недоступно: нет Web Audio");
      return;
    }
    if (this.stemReadyFor(track)) {
      this.switchStemSource(mode);
      this.syncPlaybackState();
      this.refreshButtons();
      this.updatePlate();
      this.kick();
      return;
    }
    // Не готово: пока идёт разделение, дека молчит (позиция сохранится).
    // Сначала запускаем задачу: `ensureStems` сбрасывает паузу прошлой
    // задачи, и только потом ставим деку на паузу ради новой.
    const promise = this.ensureStems(track);
    this.holdDeckForStems();
    this.refreshButtons();
    this.updatePlate();
    this.showPlate();
    this.kick();
    await promise;
  }

  /** Клавиша «00»: сохраняет вокал и инструментал текущего трека. */
  private async saveStems(): Promise<void> {
    if (this.stemSaving) {
      return;
    }
    const track = this.currentTrack();
    if (!track) {
      this.showToast("Лента пуста — сохранять нечего");
      return;
    }
    if (track.duration > STEM_MAX_SECONDS) {
      this.showToast("Трек длиннее 10 минут — стемы недоступны");
      return;
    }
    if (!this.engine.ready) {
      this.showToast("Сохранение стемов недоступно: нет Web Audio");
      return;
    }
    this.stemSaving = true;
    try {
      const cached =
        this.stemCache && this.stemCache.trackId === track.id
          ? this.stemCache.pair
          : null;
      if (cached) {
        // Готовые стемы — сразу в системное «Поделиться», пока живо касание.
        await this.deliverStems(track, cached);
        return;
      }
      this.showToast("Готовлю стемы…");
      const promise = this.ensureStems(track);
      this.updatePlate();
      this.showPlate();
      this.kick();
      const pair = await promise;
      if (!pair) {
        return;
      }
      // Пока шло разделение, трек могли сменить — чужие стемы не сохраняем.
      const current = this.currentTrack();
      if (!current || current.id !== track.id) {
        return;
      }
      await this.deliverStems(track, pair);
    } finally {
      this.stemSaving = false;
    }
  }

  private async deliverStems(track: TrackRecord, pair: StemPair): Promise<void> {
    const base = stemExportBaseName(track.name);
    const vocals = new File([pair.vocals], `${base} - вокал.wav`, {
      type: "audio/wav",
    });
    const instrumental = new File([pair.instrumental], `${base} - инструментал.wav`, {
      type: "audio/wav",
    });
    const files = [vocals, instrumental];
    try {
      if (navigator.share && navigator.canShare?.({ files })) {
        await navigator.share({
          files,
          title: `${base}: вокал и инструментал`,
        });
      } else {
        this.downloadBackup({ blob: pair.vocals, name: vocals.name });
        this.downloadBackup({ blob: pair.instrumental, name: instrumental.name });
      }
      this.showToast("Стемы сохранены в «Файлы»");
    } catch (error) {
      if (error instanceof DOMException && error.name === "AbortError") {
        return;
      }
      console.warn("share stems", error);
      if (error instanceof DOMException && error.name === "NotAllowedError") {
        // Лист «Поделиться» требует свежего касания: стемы уже в кэше,
        // повторное нажатие «00» откроет его без ожидания.
        this.showToast("Стемы готовы — нажмите «00» ещё раз");
        return;
      }
      this.downloadBackup({ blob: pair.vocals, name: vocals.name });
      this.downloadBackup({ blob: pair.instrumental, name: instrumental.name });
      this.showToast("Стемы скачаны в «Файлы»");
    }
  }

  /** Открыть встроенное судоку (вызов — клавиша key:one). Дека уменьшается
   *и приподнимается вверх, игра занимает низ экрана. Музыка продолжает
   *играть — здесь работает фикс фонового воспроизведения. */
  private openSudoku(): void {
    // Перед ужатием деки возвращаем её к 1:1, иначе увеличенная дека
    // заняла бы половину экрана судоку.
    this.pinch?.reset();
    this.vinylPinch?.reset();
    this.vinylDjPinch?.reset();
    this.cards?.minimize();
    if (!this.sudoku) {
      this.sudoku = new SudokuUI(this.appEl);
    }
    this.sudoku.open();
  }

  /** Открыть карточные игры (вызов — клавиша key:two, соседняя с судоку). */
  private openCards(): void {
    this.pinch?.reset();
    this.vinylPinch?.reset();
    this.vinylDjPinch?.reset();
    this.sudoku?.minimize();
    if (!this.cards) {
      this.cards = new CardsUI(this.appEl);
    }
    this.cards.open();
  }

  private playPressSounds(press: NotaPress): void {
    if (press.stop) this.engine.playEffect("stop");
    if (press.pressed) this.engine.playEffect("pressed");
    if (press.onPowered) this.engine.playEffect("on_powered_btn");
    if (press.offPowered) this.engine.playEffect("off_powered_btn");
  }

  /** Регуляторы: вертикальное перетаскивание, уровень 0..1. */
  private onKnob(index: number, level: number, live: boolean): void {
    const value = clamp(level, 0, 1);
    this.state.setKnobLevel(index, value);
    const knob = this.refs.knobs[index];
    if (knob) {
      knob.element.dataset.level = String(value);
      knob.image.style.transform = `rotate(${notaKnobAngle(value)}rad)`;
    }
    const target = KNOB_TARGETS[index];
    if (target?.kind === "record") {
      this.engine.setRecordLevels(this.state.recordLevels);
    }
    if (target?.kind === "play") {
      this.engine.setChannelLevels(this.state.playLevels);
    }
    if (target?.kind === "noise") {
      this.engine.setNoiseReduction(this.state.noiseOn, this.state.noiseLevel);
    }
    if (!live) {
      this.saveSettings();
    }
  }

  // ── Запись с микрофона ──────────────────────────────────────────────────

  /** Защёлка REC: лента замолкает, микрофон пишется в отдельном графе. */
  private startNotaRecording(): void {
    if (this.recordStarting) {
      return;
    }
    if (this.recordStopping) {
      // Предыдущая запись ещё дописывается — новая защёлка не висит впустую.
      this.clearRecordingLatch();
      this.showToast(
        "Предыдущая запись ещё сохраняется — нажмите REC чуть позже",
      );
      return;
    }
    if (this.engine.recording) {
      // Запись уже идёт: повторное нажатие защёлкнутой клавиши её не меняет.
      return;
    }
    this.recordStarting = true;
    this.cancelVinylPendingStart();
    this.finishRewind();
    this.engine.pause();
    this.engine.setRecordLevels(this.state.recordLevels);
    diagLog("info", "запись: запуск микрофона");
    void this.engine
      .startRecording()
      .then(() => {
        // Пока ждали разрешение на микрофон, запись могли снять Stop или
        // выключение питания: такой запуск сразу закрываем.
        if (!this.state.recording || !this.state.powerOn) {
          this.stopNotaRecording();
          return;
        }
        this.updatePlate();
        this.kick();
      })
      .catch((error: unknown) => {
        if (error instanceof RecordCancelledError) {
          return;
        }
        diagLog("error", "запись: не удалось начать", describeError(error));
        this.clearRecordingLatch();
        this.showToast(`Не удалось записать: ${recordingErrorMessage(error)}`);
      })
      .finally(() => {
        this.recordStarting = false;
      });
  }

  /** Останавливает запись и складывает готовый файл в ленту. */
  private stopNotaRecording(): void {
    if (this.recordStopping) {
      return;
    }
    if (!this.recordStarting && !this.engine.recording) {
      return;
    }
    this.recordStopping = true;
    diagLog("info", "запись: остановка");
    void this.engine
      .stopRecording()
      .then(
        (result: RecordingResult | null) => {
          if (result) {
            void this.addRecordedTrack(result);
          }
        },
        (error: unknown) => {
          if (error instanceof RecordCancelledError) {
            return;
          }
          diagLog("error", "запись: сбой", describeError(error));
          this.clearRecordingLatch();
          this.showToast(`Запись не удалась: ${recordingErrorMessage(error)}`);
        },
      )
      .finally(() => {
        this.recordStopping = false;
      });
  }

  /** Снимает защёлку REC в интерфейсе (ошибка записи, системный сброс). */
  private clearRecordingLatch(): void {
    if (!this.state.recording) {
      return;
    }
    this.state.recording = false;
    this.refreshButtons();
    this.refreshPowerVisuals();
    this.updatePlate();
    this.kick();
  }

  /** Кладёт готовую запись в IndexedDB и показывает её в ленте. */
  private async addRecordedTrack(result: RecordingResult): Promise<void> {
    const track: TrackRecord = {
      id: crypto.randomUUID(),
      name: recordingName(),
      blob: result.blob,
      duration: result.duration,
      addedAt: Date.now(),
      recorded: true,
    };
    try {
      await putTrack(track);
    } catch (error) {
      diagLog("error", "запись: не удалось сохранить в ленту", {
        reason: describeError(error),
      });
      this.showToast("Запись готова, но не сохранилась в память приложения");
      return;
    }
    const hadTracks = this.state.hasTracks;
    try {
      this.tracks = await listTracks();
    } catch {
      this.tracks = [...this.tracks, track];
    }
    this.state.hasTracks = this.tracks.length > 0;
    diagLog("info", "запись: добавлена в ленту", {
      name: track.name,
      duration: Math.round(track.duration * 10) / 10,
      bytes: track.blob.size,
    });
    if (!hadTracks && this.tracks.length > 0) {
      this.select(0, false);
    }
    this.renderTracks();
    this.refreshAll();
    this.updateStorage();
    this.showToast(`Запись «${track.name}» добавлена в ленту`);
  }

  /** Сохраняет запись с микрофона в «Файлы» (кнопка в строке ленты). */
  private async saveRecordedTrack(track: TrackRecord): Promise<void> {
    const extension = extensionForMime(track.blob.type || "audio/mp4");
    const fileName = `${track.name}${extension}`;
    const file = new File([track.blob], fileName, {
      type: track.blob.type || "audio/mp4",
    });
    try {
      if (navigator.share && navigator.canShare?.({ files: [file] })) {
        await navigator.share({ files: [file], title: track.name });
      } else {
        this.downloadBackup({ blob: track.blob, name: fileName });
      }
      this.showToast("Запись сохранена в «Файлы»");
    } catch (error) {
      if (error instanceof DOMException && error.name === "AbortError") {
        return;
      }
      console.warn("share recording", error);
      this.downloadBackup({ blob: track.blob, name: fileName });
      this.showToast("Запись скачана в «Файлы»");
    }
  }

  // ── Винил ────────────────────────────────────────────────────────────────

  /** Переключение окон: «нота» ↔ «винил» (свайп или код). */
  private onWindowChange(next: "nota" | "vinyl"): void {
    if (next === this.activeWindow) {
      return;
    }
    this.activeWindow = next;
    // Уходящее окно возвращаем к 1:1: иначе его зум и класс deck-zoomed
    // «залипают» и мешают соседнему окну (скрытая страница остаётся в DOM).
    if (next === "vinyl") {
      this.pinch?.reset();
      // Вход при уже идущей музыке: тонарм и диск встают на место
      // мгновенно (vinyl_snap_mechanics в Windows-версии).
      this.syncVinyl(true);
      this.engine.setVinylMode(true);
      this.engine.setPitch(this.vinylMech.pitchFactor());
      diagLog("info", "окно: винил");
    } else {
      this.vinylPinch?.reset();
      this.vinylDjPinch?.reset();
      this.engine.setVinylMode(false);
      if (this.vinylPendingStart) {
        // Окно закрыли, а запуск запрошен: звук начинается сразу.
        this.pumpVinylPendingStart(true);
      }
      diagLog("info", "окно: нота");
    }
    this.refreshVinyl();
    this.kick();
  }

  /** Состояние транспорта для механики «винила». */
  private vinylPlayback(): VinylPlayback {
    if (
      !this.state.powerOn ||
      this.state.transport !== "play" ||
      this.state.recording
    ) {
      return "stopped";
    }
    return this.state.paused ? "paused" : "playing";
  }

  /** Переносит состояние прибора в механику винила; `snap` — вход в окно. */
  private syncVinyl(snap: boolean): void {
    const mech = this.vinylMech;
    mech.powerOn = this.state.powerOn;
    mech.hasTracks = this.state.hasTracks;
    mech.setSeek(this.rewind ? this.rewind.dir : 0);
    if (snap) {
      mech.snap(this.vinylPlayback());
    }
    const dj = this.vinylDjMech;
    dj.hasTracks = this.state.hasTracks;
    if (snap) {
      dj.powerOn = this.state.powerOn;
      dj.snap();
    } else {
      // Тонарм и защёлка DJ следуют питанию мгновенно (как в Windows).
      dj.setPower(this.state.powerOn);
    }
  }

  /** Название на этикетке: как в Windows-версии, пусто пока трек не
   * загружен (без «unknown»). */
  private vinylTitle(): string {
    const track = this.tracks[this.currentIndex];
    return this.state.hasTracks && track ? track.name : "";
  }

  private refreshVinyl(): void {
    if (!this.vinylRefs) {
      return;
    }
    this.syncVinyl(false);
    this.vinylRefs.setTitle(this.vinylTitle());
    this.vinylRefs.update({
      powerOn: this.state.powerOn,
      playing: this.isPlaying(),
      hasTracks: this.state.hasTracks,
    });
    this.vinylRefs.setVolume(this.engine.volume);
    this.vinylRefs.paint(this.vinylMech);
    // У DJ-вертушки названия на этикетке нет (setTitle для неё no-op).
    this.vinylDjRefs.setTitle(this.vinylTitle());
    this.vinylDjRefs.update({
      powerOn: this.state.powerOn,
      playing: this.isPlaying(),
      hasTracks: this.state.hasTracks,
    });
    this.vinylDjRefs.setVolume(this.djVolume);
    this.vinylDjRefs.paint(this.vinylDjMech);
  }

  /** Кнопки панели «винила»: питание, перемотка и стоп — общий транспорт
   * «Ноты»; Play запрошивает старт по касанию иглы. */
  private onVinylAction(action: VinylAction): void {
    this.engine.unlock();
    // Кнопки «винила» не издают звуков нажатий деки «Ноты» (playSound=false):
    // механика клинков принадлежит «ноте», а не проигрывателю.
    switch (action) {
      case "power":
        this.onAction("power", false);
        break;
      case "prev":
        this.vinylPrev();
        break;
      case "next":
        this.vinylNext();
        break;
      case "stop":
        // Первое нажатие останавливает ленту (`stop_playback` в wp-app).
        // Второе, когда транспорт уже стоит, открывает шторку с лентой:
        // так выбор трека остаётся под рукой и на «виниле».
        if (this.vinylStopped()) {
          this.openSheet();
          return;
        }
        this.onAction("stop", false);
        break;
      case "play": {
        if (this.stemPausedDeck || this.stemProcessingActive()) {
          // Пауза ради стемов: не будим деку до готовности.
          this.onAction("play", false);
          return;
        }
        if (this.isPlaying()) {
          this.onAction("pause", false);
          return;
        }
        const ready =
          this.state.powerOn &&
          this.state.hasTracks &&
          Boolean(this.tracks[this.currentIndex]);
        if (!ready) {
          // Нет питания или пуста лента: обычная кнопка (защёлка).
          this.onAction("play", false);
          return;
        }
        if (this.vinylPendingStart || this.vinylMech.tonearmCue) {
          return; // Запуск уже запрошен — ждём касания иглы.
        }
        this.finishRewind();
        notaApply(this.state, "play");
        // Звук начнётся, только когда тонарм сядет на пластинку
        // (cue_vinyl_start в wp-app); звуков нажатия здесь нет.
        this.vinylMech.cue();
        this.vinylPendingStart = true;
        this.syncPlaybackState();
        this.refreshButtons();
        this.refreshPowerVisuals();
        this.refreshVinyl();
        this.updatePlate();
        this.showPlate();
        this.kick();
        break;
      }
    }
  }

  /** Отложенный старт: звук идёт, когда тонарм сядет на пластинку.
   * `force` — окно закрыли, стартуем сразу. */
  private pumpVinylPendingStart(force = false): void {
    if (!this.vinylPendingStart) {
      return;
    }
    if (this.state.recording) {
      // Запись с микрофона не запускает воспроизведение поверх себя.
      this.cancelVinylPendingStart();
      return;
    }
    const landed =
      force ||
      (this.activeWindow === "vinyl" && this.vinylMech.tonearmOnRecord());
    if (!landed) {
      return;
    }
    this.vinylPendingStart = false;
    this.vinylMech.cancelCue();
    this.startCurrent();
    diagLog("info", "винил: игла на пластинке — старт");
    this.refreshVinyl();
  }

  private cancelVinylPendingStart(): void {
    if (!this.vinylPendingStart) {
      return;
    }
    this.vinylPendingStart = false;
    this.vinylMech.cancelCue();
    diagLog("warn", "винил: запрошенный запуск отменён");
  }

  /** Транспорт уже стоит: Stop нечего останавливать, и нажатие может значить
   * только «выбрать трек». */
  private vinylStopped(): boolean {
    return (
      this.state.powerOn &&
      this.state.transport === "none" &&
      this.rewind === null &&
      !this.vinylPendingStart
    );
  }

  /** Общая подготовка короткого клика NEXT/PREV: снять отложенный старт и
   * недожитую перемотку, иначе новый трек заведётся дважды. */
  private settleVinylTap(): void {
    this.cancelVinylPendingStart();
    this.finishRewind();
  }

  /** Короткое нажатие NEXT на «виниле» — соседний трек (`next_track` в
   * wp-app); за последним треком лента останавливается, как в оригинале без
   * повтора. */
  private vinylNext(): void {
    if (!this.state.powerOn || this.tracks.length === 0) {
      return;
    }
    this.settleVinylTap();
    if (this.currentIndex + 1 < this.tracks.length) {
      this.select(this.currentIndex + 1, this.wantsPlayback());
      return;
    }
    this.onAction("stop", false);
  }

  /** Короткое нажатие PREV — `previous_track` в wp-app: трек, играющий
   * дольше трёх секунд, начинается заново, иначе включается предыдущий. */
  private vinylPrev(): void {
    if (!this.state.powerOn || this.tracks.length === 0) {
      return;
    }
    this.settleVinylTap();
    const restart =
      this.currentIndex === 0 ||
      vinylPrevTarget(this.engine.currentTime) === "restart";
    if (restart) {
      this.engine.seek(0);
      this.updatePlate();
      this.kick();
      return;
    }
    this.select(this.currentIndex - 1, this.wantsPlayback());
  }

  /** Удержание NEXT/PREV на «виниле»: лента едет, пока кнопка нажата
   * (`HoldRepeat`/`seek_hold` в wp-app). Если трек играл, звук не глушится —
   * позиция переставляется шагами, и слышно, как пластинка «проезжает»
   * вперёд или назад; на паузе перемотка молчаливая, как у деки «Ноты». */
  private onVinylSeekHold(action: "prev" | "next", active: boolean): void {
    this.engine.unlock();
    if (!active) {
      this.endVinylSeek();
      return;
    }
    if (
      this.rewind !== null ||
      this.vinylScratch !== null ||
      this.vinylDjScratch !== null ||
      !this.state.powerOn ||
      this.state.recording ||
      this.state.transport !== "play" ||
      this.tracks.length === 0
    ) {
      return;
    }
    this.cancelVinylPendingStart();
    // `seek_hold_to` в Windows ставит позицию в работающий декодер: пауза
    // только там, где её и так слышно не было.
    this.vinylSeekLive = this.isPlaying();
    this.vinylSeekClock = 0;
    if (!this.vinylSeekLive) {
      this.engine.setSeekBoost(1);
      this.engine.pause();
    } else {
      // Вперёд звук ускоряется вместе с диском (10× × темп строуба);
      // назад остаётся пошаговый seek — отрицательный playbackRate iOS не
      // поддерживает, и Windows тоже переставляет позицию назад шагами.
      this.engine.setSeekBoost(
        action === "next" ? VINYL_SEEK_SPEED_FACTOR : 1,
      );
    }
    this.rewind = {
      dir: action === "next" ? 1 : -1,
      position: this.timelinePosition(),
      speed: VINYL_SEEK_TIMELINE_SPEED,
      silent: true,
    };
    this.kick();
    this.refreshVinyl();
  }

  /** Конец удержания: звук продолжает с точки перемотки, если он играл. */
  private endVinylSeek(): void {
    const rewind = this.rewind;
    if (!rewind || !rewind.silent) {
      return;
    }
    const live = this.vinylSeekLive;
    const wasPlaying = this.isPlaying();
    const position = this.finishRewind();
    if (position === null) {
      return;
    }
    if (live && wasPlaying) {
      // Звук уже ехал за лентой (на границе трек мог смениться) — досылаем
      // точную позицию и продолжаем: перезагружать трек незачем.
      this.engine.seek(position);
      this.engine.play();
    } else {
      this.loadCurrent(this.urlForCurrent(), false);
      this.engine.seek(position);
      if (wasPlaying) {
        this.startCurrent();
      }
    }
    this.updatePlate();
    this.kick();
  }

  // ── Скретч «винила» («диджейский» режим) ─────────────────────────────

  /** Палец берёт пластинку за бороздки: угол диска и позиция звука следуют
   * за рукой, пока палец не отпущен. Захват возможен только на включённом
   * приборе, с надетым диском и опущенным тонармом — иначе возвращается
   * `false`, и жест остаётся у зоны. Паритет: `start_vinyl_scratch` в
   * `crates/wp-app/src/vinyl.rs`. */
  private onVinylScratchBegin(angle: number): boolean {
    if (
      this.vinylScratch !== null ||
      this.rewind !== null ||
      !this.state.powerOn ||
      !this.vinylMech.hasTracks ||
      !this.vinylMech.tonearmOnRecord()
    ) {
      return false;
    }
    const position = this.engine.currentTime;
    const now = performance.now();
    this.vinylScratch = {
      lastAngle: angle,
      accumulated: 0,
      discAngle: this.vinylMech.angle,
      basePosition: position,
      pending: position,
      lastSent: position,
      lastMove: now,
      lastSeek: now,
      stalled: false,
      // Пластинка «идёт» с обычного темпа: до первой команды скорости звук
      // входит в скретч без рывка.
      rate: clamp(
        this.engine.playbackRate,
        -VINYL_SCRATCH_RATE_MAX,
        VINYL_SCRATCH_RATE_MAX,
      ),
      lastTick: now,
      lastTickPosition: position,
    };
    this.vinylMech.scratchBegin();
    // На iOS звук скретча ведёт буферный источник переменной скоростью, а
    // seek лишь уточняет позицию (см. движок); декодирование запускается,
    // пока рука ещё берёт пластинку.
    this.engine.setVinylScratch(true, position);
    this.kick();
    return true;
  }

  /** Движение руки: угол разворачивается в накопленный поворот, пластинка
   * ставится под этим углом, позиция пересчитывается. В аудиодвижок уходит
   * не здесь, а на тике (`tickVinylScratch`) — с троттлингом: движения
   * пальца приходят чаще, чем звук успевает переключаться. Паритет:
   * `move_vinyl_scratch` в `crates/wp-app/src/vinyl.rs`. */
  private onVinylScratchMove(angle: number): void {
    const scratch = this.vinylScratch;
    if (scratch === null) {
      return;
    }
    // Развёртка угла через границу ±π: рука, обогнувшая ось, не должна
    // «перепрыгивать» на пол-оборота.
    let delta = angle - scratch.lastAngle;
    if (delta > Math.PI) {
      delta -= 2 * Math.PI;
    } else if (delta < -Math.PI) {
      delta += 2 * Math.PI;
    }
    scratch.accumulated += delta;
    scratch.lastAngle = angle;
    // Один оборот руки — одна секунда музыки, делённая на темп строуба:
    // пластинка и звук движутся вместе (паритет: `move_vinyl_scratch` в
    // wp-app). Верхняя граница — конец ленты с отступом; если длительность
    // ещё неизвестна (редко: метаданные не пришли), позиция закрепляется на
    // точке захвата, чтобы скретч не уводил её в никуда.
    const duration =
      this.tracks[this.currentIndex]?.duration || this.engine.duration;
    const limit =
      duration > VINYL_SCRATCH_END_MARGIN
        ? duration - VINYL_SCRATCH_END_MARGIN
        : scratch.basePosition;
    scratch.pending = clamp(
      scratch.basePosition +
        scratch.accumulated /
          (VINYL_DISK_SPEED * this.vinylMech.pitchFactor()),
      0,
      limit,
    );
    scratch.lastMove = performance.now();
    scratch.stalled = false;
    this.vinylMech.scratchSet(scratch.discAngle + scratch.accumulated);
    this.vinylRefs.paint(this.vinylMech);
    this.kick();
  }

  /** Отпускает пластинку: последняя позиция уходит в движок, мотор снова
   * правит вращением с накопленной скоростью. `seek` — слать ли позицию:
   * при остановке позиция уже сброшена — досылать нечего. Паритет:
   * `end_vinyl_scratch` в `crates/wp-app/src/vinyl.rs`. */
  private onVinylScratchEnd(seek: boolean): void {
    const scratch = this.vinylScratch;
    if (scratch === null) {
      return;
    }
    this.vinylScratch = null;
    this.vinylMech.scratchEnd();
    // Флаг скретча снимаем до досылки: движок «приклеит» учёт позиции к
    // ещё звучащему буферу (если рука отпустила его рядом) и вернёт обычный
    // темп без перезапуска-щелчка; далёкая позиция уйдёт штатным seek'ом.
    this.engine.setVinylScratch(false);
    if (seek) {
      this.engine.seek(scratch.pending);
    }
    this.kick();
  }

  /** Тик скретча (из кадра): оценивает скорость руки и шлёт её в движок
   * каждый кадр (на iOS звук тянется за пальцем переменной скоростью
   * буфера), досылает позицию с троттлингом, а при замершей руке закрепляет
   * её одним seek'ом (столл). Если предусловия захвата потеряны (стоп,
   * обесточивание, тонарм уехал), отпускает пластинку. Паритет позиции:
   * `tick_vinyl_scratch` в `crates/wp-app/src/vinyl.rs`, включая скорость
   * руки (`vinyl_scratch_rate_step`). */
  private tickVinylScratch(now: number): void {
    const scratch = this.vinylScratch;
    if (scratch === null) {
      return;
    }
    // Предусловия захвата: питание, надетый диск и тонарм на пластинке.
    // Стоп/пауза/обесточивание снимают иглу с диска — пластинку пора
    // отпустить.
    const healthy =
      this.state.powerOn &&
      this.vinylMech.hasTracks &&
      this.vinylMech.tonearmOnRecord();
    if (!healthy) {
      // На паузе позиция сохранена — досылаем её; при остановке позиция
      // уже сброшена, seek не нужен.
      this.onVinylScratchEnd(this.state.transport !== "none");
      return;
    }
    // Скорость руки — производная позиции звука по времени (секунд трека
    // за секунду): сглаженная, она каждый кадр уходит в движок и на iOS
    // становится playbackRate буферного источника. Замершая рука плавно
    // сводит скорость в 0 — пластинка замирает без seek'ов.
    const dt = Math.min(0.05, Math.max(0, (now - scratch.lastTick) / 1000));
    scratch.rate = vinylScratchRateStep(
      scratch.rate,
      scratch.pending,
      scratch.lastTickPosition,
      dt,
    );
    scratch.lastTick = now;
    scratch.lastTickPosition = scratch.pending;
    this.engine.setScratchRate(scratch.rate);
    // Позиция уходит в движок не чаще VINYL_SCRATCH_SEEK_MS: и при движении
    // руки (уточняет позицию буфера и работает seek'ом без буфера), и при
    // столле — но столл закрепляется одним seek'ом и скоростью 0.
    const moved = scratch.pending !== scratch.lastSent;
    const idle = now - scratch.lastMove >= VINYL_SCRATCH_STALL_MS;
    const due = now - scratch.lastSeek >= VINYL_SCRATCH_SEEK_MS;
    if (due && !scratch.stalled && (moved || idle)) {
      scratch.lastSeek = now;
      scratch.lastSent = scratch.pending;
      if (idle) {
        scratch.stalled = true;
      }
      this.engine.seek(scratch.pending);
    }
  }

  // ── DJ-вертушка: ручное вращение второго диска ─────────────────────────

  /** Палец берёт DJ-пластинку: угол диска идёт за рукой, звучит отдельный
   * голос скретча текущего трека с текущей позиции, а позиция, скорость и
   * состояние основного плеера не меняются.
   * Паритет: `start_vinyl_dj_scratch` в `crates/wp-app/src/vinyl.rs`. */
  private onVinylDjScratchBegin(angle: number): boolean {
    if (
      this.vinylDjScratch !== null ||
      !this.state.powerOn ||
      !this.vinylDjMech.hasTracks ||
      this.tracks.length === 0 ||
      !this.vinylDjMech.tonearmOnRecord()
    ) {
      return false;
    }
    if (!this.vinylDjMech.scratchBegin()) {
      return false;
    }
    const position = this.engine.currentTime;
    const now = performance.now();
    this.vinylDjScratch = {
      lastAngle: angle,
      accumulated: 0,
      discAngle: this.vinylDjMech.angle,
      rate: 0,
      lastTick: now,
      lastTickAngle: 0,
    };
    this.engine.unlock();
    this.engine.setDjScratch(true, position);
    this.kick();
    return true;
  }

  /** Движение руки на DJ-диске: накопленный поворот ставит диск под углом. */
  private onVinylDjScratchMove(angle: number): void {
    const scratch = this.vinylDjScratch;
    if (scratch === null) {
      return;
    }
    let delta = angle - scratch.lastAngle;
    if (delta > Math.PI) {
      delta -= 2 * Math.PI;
    } else if (delta < -Math.PI) {
      delta += 2 * Math.PI;
    }
    scratch.accumulated += delta;
    scratch.lastAngle = angle;
    if (this.vinylDjMech.scratchSet(scratch.discAngle + scratch.accumulated)) {
      this.vinylDjRefs.paint(this.vinylDjMech);
    }
    this.kick();
  }

  /** Отпускание DJ-пластинки: её голос коротко затухает, диск остаётся под
   * последним углом (мотора у DJ-вертушки нет). */
  private onVinylDjScratchEnd(): void {
    if (this.vinylDjScratch === null) {
      return;
    }
    this.vinylDjScratch = null;
    this.vinylDjMech.scratchEnd();
    this.engine.setDjScratch(false);
    this.kick();
  }

  /** Тик DJ-скретча (из кадра): скорость руки ведёт громкость и тон голоса
   * текущего трека; потеря питания/трека/иглы отпускает пластинку. */
  private tickVinylDjScratch(now: number): void {
    const scratch = this.vinylDjScratch;
    if (scratch === null) {
      return;
    }
    const healthy =
      this.state.powerOn &&
      this.vinylDjMech.hasTracks &&
      this.tracks.length > 0 &&
      this.vinylDjMech.tonearmOnRecord();
    if (!healthy) {
      this.onVinylDjScratchEnd();
      return;
    }
    const dt = Math.min(0.05, Math.max(0, (now - scratch.lastTick) / 1000));
    const delta = scratch.accumulated - scratch.lastTickAngle;
    scratch.lastTick = now;
    scratch.lastTickAngle = scratch.accumulated;
    scratch.rate = vinylDjRateStep(scratch.rate, delta, dt);
    this.engine.setDjScratchRate(scratch.rate);
  }

  /** Перемотка ленты защёлкой «Ноты» (prev/next — `nota_rewind`): звук
   * останавливается, слышен шум перемотки, лента едет в 16 раз быстрее. */
  private beginRewind(direction: 1 | -1): void {
    this.engine.pause();
    this.engine.stopRewind();
    this.rewind = {
      dir: direction,
      position: this.timelinePosition(),
      speed: REWIND_SPEED,
      silent: false,
    };
    this.engine.startRewind();
    this.kick();
  }

  /** Запрошенный запуск живёт, пока транспорт играет: stop, пауза,
   * выключение питания и смена трека его снимают. */
  private syncVinylPending(): void {
    if (!this.vinylPendingStart) {
      return;
    }
    if (
      this.state.transport !== "play" ||
      this.state.paused ||
      !this.state.powerOn
    ) {
      this.cancelVinylPendingStart();
    }
  }

  /** Ручка строуба: одна на обе вертушки — темп диска и звука (±8 %). */
  private onVinylPitch(level: number, live: boolean): void {
    const value = clamp(level, 0, 1);
    // Ручка строуба общая для основного и DJ-винила: соседнее окно тоже
    // поворачивает свою ручку (паритет с sync в Windows).
    this.vinylMech.pitchLevel = value;
    this.vinylDjMech.pitchLevel = value;
    const factor = this.vinylMech.pitchFactor();
    if (this.activeWindow === "vinyl") {
      this.engine.setPitch(factor);
    }
    if (!live) {
      diagLog("info", "винил: темп", { pitch: Number(factor.toFixed(3)) });
    }
    this.vinylRefs?.paint(this.vinylMech);
    this.vinylDjRefs?.paint(this.vinylDjMech);
  }

  /** Бегунок громкости основного винила: общая громкость трека и «Ноты». */
  private onVinylVolume(level: number, live: boolean): void {
    const value = clamp(level, 0, 1);
    this.engine.setVolume(value);
    this.vinylRefs?.setVolume(value);
    if (!live) {
      this.saveSettings();
    }
  }

  /** Бегунок DJ-винила: только громкость голоса DJ, независимая от трека. */
  private onVinylDjVolume(level: number, live: boolean): void {
    const value = clamp(level, 0, 1);
    this.djVolume = value;
    this.engine.setDjVolume(value);
    this.vinylDjRefs?.setVolume(value);
    if (!live) {
      this.saveSettings();
    }
  }

  private applyAudio(action: NotaAction, status: NotaStatus): void {
    this.engine.setNoiseReduction(status.noise, this.state.noiseLevel);
    this.engine.setRate(status.speed19 ? 1 : 0.5);
    this.engine.setChannelLevels(this.state.playLevels);

    switch (action) {
      case "power": {
        if (!status.powerOn) {
          this.finishRewind();
          this.stopNotaRecording();
          this.engine.pause();
        } else if (status.transport === "play" && !status.paused) {
          this.startCurrent();
        } else if (status.transport === "prev") {
          // Как `nota_on_power_up`: защёлкнутая перемотка продолжается
          // после включения сети.
          this.beginRewind(-1);
        } else if (status.transport === "next") {
          this.beginRewind(1);
        }
        break;
      }
      case "pause": {
        if (this.state.recording || status.record) {
          // Во время записи воспроизведение не запускается поверх микрофона.
          this.engine.pause();
        } else if (status.powerOn && status.transport === "play") {
          if (status.paused) {
            this.engine.pause();
          } else {
            this.startCurrent();
          }
        }
        break;
      }
      case "record": {
        if (status.powerOn && status.record) {
          this.startNotaRecording();
        } else {
          this.stopNotaRecording();
        }
        break;
      }
      case "play":
      case "prev":
      case "next":
      case "stop": {
        this.applyTransport(status);
        break;
      }
      case "speed9":
      case "speed19": {
        this.saveSettings();
        break;
      }
      case "noise": {
        this.engine.setNoiseReduction(status.noise, this.state.noiseLevel);
        break;
      }
    }
    // Отложенный запуск «винила» живёт, пока транспорт играет.
    this.syncVinylPending();
  }

  private applyTransport(status: NotaStatus): void {
    if (!status.powerOn) {
      this.finishRewind();
      this.stopNotaRecording();
      this.engine.pause();
      return;
    }
    if (!status.record) {
      // Защёлку REC сняли (Stop или другая клавиша): запись пора дописать.
      this.stopNotaRecording();
    }
    switch (status.transport) {
      case "play": {
        const position = this.finishRewind();
        if (status.record) {
          // Во время записи воспроизведение не запускается поверх микрофона.
          this.engine.pause();
          break;
        }
        if (position !== null) {
          this.loadCurrent(this.urlForCurrent(), false);
          this.engine.seek(position);
        }
        if (status.paused) {
          this.engine.pause();
        } else {
          this.startCurrent();
        }
        break;
      }
      case "prev": {
        if (status.record) {
          this.finishRewind();
          this.engine.pause();
          break;
        }
        this.beginRewind(-1);
        break;
      }
      case "next": {
        if (status.record) {
          this.finishRewind();
          this.engine.pause();
          break;
        }
        this.beginRewind(1);
        break;
      }
      default: {
        this.finishRewind();
        this.engine.pause();
      }
    }
  }

  /** Снимает перемотку и возвращает локальную позицию на текущей ленте. */
  private finishRewind(): number | null {
    const rewind = this.rewind;
    this.rewind = null;
    // Смена трека на живой перемотке должна продолжить воспроизведение —
    // как `open_entry(index, was_playing)` в `seek_hold_change_track`.
    const live = this.vinylSeekLive;
    this.vinylSeekLive = false;
    this.vinylSeekClock = 0;
    // Ускорение живой перемотки снимаем до возможного select(): следующий
    // трек должен заиграть в обычном темпе.
    this.engine.setSeekBoost(1);
    if (rewind && !rewind.silent) {
      this.engine.stopRewind();
    }
    if (!rewind) {
      return null;
    }
    const [index, local] = this.splitPosition(rewind.position);
    if (index !== this.currentIndex) {
      this.select(index, live);
    }
    // Как `cancel_nota_rewind`: снятая перемотка оставляет деку на позиции
    // ленты, чтобы Stop → Play продолжил с того же места.
    this.engine.seek(local);
    return local;
  }

  private tickRewind(dt: number): void {
    const rewind = this.rewind;
    if (!rewind) {
      return;
    }
    const total = this.totalDuration();
    if (total <= 0) {
      return;
    }
    // Темп ленты на живой перемотке «винила» повторяет обороты диска:
    // диск крутится 10× × темп строуба, и лента/звук едут с той же скоростью.
    const speed = rewind.silent
      ? rewind.speed * this.vinylMech.pitchFactor()
      : rewind.speed;
    rewind.position = clamp(
      rewind.position + rewind.dir * speed * dt,
      0,
      total,
    );
    const [index, local] = this.splitPosition(rewind.position);
    const live = rewind.silent && this.vinylSeekLive;
    if (index !== this.currentIndex) {
      // На границе трека перемотка не останавливается (`seek_hold` в
      // playback.rs): NEXT открывает следующий трек и продолжает движение
      // от его начала, PREV — предыдущий и продолжает от его конца.
      this.select(index, live);
      if (live) {
        this.vinylSeekClock = 0;
        this.engine.seek(local);
      }
    }
    if (!live) {
      // Перемотка защёлкой «Ноты»: аудиоэлемент НЕ перематываем. На iOS Safari
      // пачка seek-команд ставится в очередь и рвёт запуск: после Play трек на
      // мгновение играл бы со старой (доремоточной) позиции, пока очередь не
      // доедет — то самое «остаточное воспроизведение». Позиция ленты живёт в
      // rewind.position (её читают таймлайн и катушки), а в звук конечная
      // точка применяется одним заходом в finishRewind() — как в Windows, где
      // трек во время перемотки не переоткрывается и не перематывается.
      return;
    }
    if (rewind.dir > 0) {
      // Вперёд звук уже ускорен через playbackRate (см. onVinylSeekHold) и
      // идёт непрерывно, без частых seek-ов, которые рвут звук на iOS.
      // Позицию синхронизируем на границе трека и в finishRewind().
      return;
    }
    // Назад: как `seek_hold_to` в Windows — шаг позиции раз в 100 мс,
    // звук при этом не останавливается и «проезжает» назад.
    this.vinylSeekClock += dt;
    if (this.vinylSeekClock * 1000 < VINYL_SEEK_HOLD_REPEAT_MS) {
      return;
    }
    this.vinylSeekClock = 0;
    this.engine.seek(local);
  }

  // ── Лента ──────────────────────────────────────────────────────────────

  private async loadLibrary(): Promise<void> {
    // Библиотека перечитана: счётчики самолечения прежних треков не нужны.
    this.healing.clear();
    try {
      this.tracks = await listTracks();
    } catch (error) {
      console.warn("library", error);
      this.showToast("Не удалось открыть память приложения");
      this.tracks = [];
    }
    if (this.tracks.length > 0) {
      const saved = localStorage.getItem(CURRENT_KEY);
      const index = this.tracks.findIndex((track) => track.id === saved);
      this.currentIndex = index >= 0 ? index : 0;
      this.state.hasTracks = true;
      let track = this.tracks[this.currentIndex];
      // Проверяем не только размер, но и первые байты: «мёртвый» blob из
      // IndexedDB может сохранять прежний size. Без этого Safari сообщила бы
      // «формат не поддерживается» о файле, который просто потерялся.
      let health = await inspectAudioBlob(track.blob);
      if (!health.ok) {
        const { result: recovered } = await this.recoverTrack(track);
        if (recovered) {
          // Свежее чтение вернуло рабочие байты: данные целы, играем
          // восстановленным треком и пользователя не пугаем.
          track = this.tracks[this.currentIndex];
          health = { ok: true, reason: "", header: "" };
        }
      }
      if (health.ok) {
        this.loadTrack(track, this.urlFor(track), false);
      } else {
        diagLog("error", "лента: трек потерян", {
          track: track.name,
          id: track.id,
          reason: health.reason,
          header: health.header,
        });
        this.showToast(
          `Трек «${track.name}» не читается даже после повторного чтения — перезапустите плеер`,
        );
      }
    } else {
      this.currentIndex = 0;
      this.state.hasTracks = false;
    }
    this.renderTracks();
    this.updateStorage();
  }

  private async importFiles(): Promise<void> {
    const files = [...(this.importInput.files ?? [])];
    this.importInput.value = "";
    if (files.length === 0) {
      return;
    }
    this.showToast(`Читаю файлы… 0 из ${files.length}`);
    const had = this.tracks.length;
    try {
      // Каждый трек сохраняется сразу, поэтому прогресс честный: если iOS
      // оборвёт приложение, уже добавленные файлы останутся в памяти.
      const result = await addFiles(files, ({ done, total, name }) => {
        const suffix = total > 1 ? ` · ${name}` : "";
        this.showToast(`Читаю файлы… ${done} из ${total}${suffix}`);
      });
      await this.reloadLibrary(had);
      if (result.rejected.length > 0) {
        const first = result.rejected[0];
        const more =
          result.rejected.length > 1
            ? ` (и ещё ${result.rejected.length - 1})`
            : "";
        this.showToast(
          `Не открыт: ${first.name} — ${first.reason}${more}. Подробности в консоли.`,
        );
      } else if (result.added.some((track) => track.duration === 0)) {
        this.showToast(
          "Добавлено. Длительность части треков уточнится при воспроизведении",
        );
      } else {
        this.showToast(`Добавлено треков: ${result.added.length}`);
      }
    } catch (error) {
      // Часть пачки уже могла сохраниться — подхватываем её, а не теряем.
      diagLog("error", "импорт: прерван", {
        reason: error instanceof Error ? error.message : String(error),
      });
      await this.reloadLibrary(had);
      this.showToast(
        "Импорт прерван — уже добавленные треки сохранены, повторите остальные",
      );
    }
  }

  /** Подхватывает ленту после импорта/восстановления и обновляет деку. */
  private async reloadLibrary(had: number): Promise<void> {
    this.tracks = await listTracks();
    this.state.hasTracks = this.tracks.length > 0;
    if (this.tracks.length > 0 && had === 0) {
      // Как `stop_nota_transport` в wp-app: на пустой ленте защёлка
      // транспорта могла остаться нажатой, а с появлением ленты её нужно
      // отщёлкнуть, иначе прибор «играет» молча.
      if (this.state.transport !== "none" || this.state.recording) {
        const press = notaApply(this.state, "stop");
        this.playPressSounds(press);
        this.applyAudio("stop", press.status);
      }
      this.select(0, false);
    }
    this.renderTracks();
    this.refreshButtons();
    this.refreshPowerVisuals();
    this.updatePlate();
    this.updateStorage();
  }

  private async saveBackup(): Promise<void> {
    // Второй клик — уже готовой копией: на iOS «Поделиться» требует
    // свежего касания, а сборка zip может занять несколько секунд.
    if (this.pendingBackup) {
      await this.deliverBackup(this.pendingBackup);
      return;
    }
    if (this.tracks.length === 0) {
      this.showToast("Лента пуста — сохранять нечего");
      return;
    }
    this.showToast("Собираю копию…");
    try {
      const blob = await exportLibrary();
      const name = `nota203-${new Date().toISOString().slice(0, 10)}.zip`;
      this.pendingBackup = { blob, name };
      this.backupButton.textContent = "Сохранить в «Файлы»";
      await this.deliverBackup(this.pendingBackup);
    } catch (error) {
      console.warn("backup", error);
      this.showToast("Не удалось собрать копию");
    }
  }

  private async deliverBackup(backup: {
    blob: Blob;
    name: string;
  }): Promise<void> {
    const file = new File([backup.blob], backup.name, {
      type: "application/zip",
    });
    try {
      if (navigator.share && navigator.canShare?.({ files: [file] })) {
        await navigator.share({
          files: [file],
          title: "Нота-203: копия ленты",
        });
      } else {
        this.downloadBackup(backup);
      }
      this.pendingBackup = null;
      this.backupButton.textContent = "Сохранить копию";
      this.showToast("Копия сохранена");
    } catch (error) {
      if (error instanceof DOMException && error.name === "AbortError") {
        // Лист «Поделиться» закрыли — копия остаётся готовой.
        return;
      }
      console.warn("share backup", error);
      if (
        error instanceof DOMException &&
        error.name === "NotAllowedError"
      ) {
        this.showToast("Копия готова — нажмите «Сохранить в „Файлы“» ещё раз");
        return;
      }
      this.downloadBackup(backup);
      this.pendingBackup = null;
      this.backupButton.textContent = "Сохранить копию";
      this.showToast("Копия скачана");
    }
  }

  private downloadBackup(backup: { blob: Blob; name: string }): void {
    const url = URL.createObjectURL(backup.blob);
    const link = document.createElement("a");
    link.href = url;
    link.download = backup.name;
    link.rel = "noopener";
    // iOS Safari надёжнее скачивает ссылку, которая есть в документе.
    document.body.append(link);
    link.click();
    link.remove();
    window.setTimeout(() => URL.revokeObjectURL(url), 60_000);
  }

  private async restoreBackup(): Promise<void> {
    const file = this.restoreInput.files?.[0];
    this.restoreInput.value = "";
    if (!file) {
      return;
    }
    this.showToast("Восстанавливаю копию…");
    try {
      const had = this.tracks.length;
      const result = await importLibrary(file);
      await this.reloadLibrary(had);
      const skipped =
        result.skipped > 0 ? `, пропущено: ${result.skipped}` : "";
      this.showToast(`Восстановлено: ${result.added}${skipped}`);
    } catch (error) {
      console.warn("restore", error);
      this.showToast(
        error instanceof Error
          ? error.message
          : "Не удалось восстановить копию",
      );
    }
  }

  /** Дописывает реальную длительность трека, которую iOS сообщила при игре. */
  private async fixDuration(): Promise<void> {
    const track = this.tracks[this.currentIndex];
    if (!track) {
      return;
    }
    const duration = this.engine.duration;
    if (duration <= 0 || Math.abs(track.duration - duration) < 0.5) {
      return;
    }
    track.duration = duration;
    try {
      await updateDuration(track.id, duration);
    } catch (error) {
      console.warn("fix duration", error);
    }
    this.renderTracks();
    this.updatePlate();
  }

  private async clearLibrary(): Promise<void> {
    if (!this.clearArmed) {
      this.clearArmed = true;
      this.clearButton.textContent = "Точно удалить?";
      window.clearTimeout(this.clearTimer);
      this.clearTimer = window.setTimeout(() => {
        this.clearArmed = false;
        this.clearButton.textContent = "Очистить";
      }, 3500);
      return;
    }
    this.clearArmed = false;
    window.clearTimeout(this.clearTimer);
    this.clearButton.textContent = "Очистить";
    this.cancelVinylPendingStart();
    this.resetStemState();
    this.engine.pause();
    this.engine.stopRewind();
    this.rewind = null;
    this.state.transport = "none";
    this.state.paused = false;
    await clearTracks();
    for (const url of this.urls.values()) {
      URL.revokeObjectURL(url);
    }
    this.urls.clear();
    this.trackBytes.clear();
    this.readingBytes.clear();
    this.tracks = [];
    this.currentIndex = 0;
    this.state.hasTracks = false;
    this.pendingBackup = null;
    this.backupButton.textContent = "Сохранить копию";
    this.engine.load("", false);
    this.renderTracks();
    this.refreshAll();
    this.updateStorage();
  }

  private async deleteTrack(track: TrackRecord): Promise<void> {
    this.cancelVinylPendingStart();
    await removeTrack(track.id);
    const url = this.urls.get(track.id);
    if (url) {
      URL.revokeObjectURL(url);
      this.urls.delete(track.id);
    }
    this.trackBytes.delete(track.id);
    this.readingBytes.delete(track.id);
    const removedIndex = this.tracks.findIndex((item) => item.id === track.id);
    const wasCurrent = removedIndex === this.currentIndex;
    if (wasCurrent || this.tracks.length <= 1) {
      this.resetStemState();
    }
    this.tracks = await listTracks();
    this.state.hasTracks = this.tracks.length > 0;
    if (this.tracks.length === 0) {
      this.resetStemState();
      this.currentIndex = 0;
      this.state.transport = "none";
      this.state.paused = false;
      this.engine.pause();
      this.engine.load("", false);
    } else {
      if (removedIndex < this.currentIndex) {
        this.currentIndex -= 1;
      } else if (wasCurrent) {
        this.currentIndex = Math.min(this.currentIndex, this.tracks.length - 1);
      }
      // Если удалили играющий трек, новый открываем по свежей ссылке: его
      // прежний blob-адрес WebKit уже мог «забыть».
      const current = this.tracks[this.currentIndex];
      const url = wasCurrent ? this.freshUrl(current) : this.urlForCurrent();
      this.loadTrack(current, url, this.isPlaying());
    }
    this.renderTracks();
    this.refreshAll();
    this.updateStorage();
  }

  private select(index: number, autoplay: boolean): void {
    if (this.tracks.length === 0) {
      return;
    }
    // Смена трека снимает запрошенный запуск «винила»: новый трек уже
    // грузится с нужным автозапуском, а игла едет к пластинке по состоянию.
    this.cancelVinylPendingStart();
    const length = this.tracks.length;
    const next = ((index % length) + length) % length;
    this.currentIndex = next;
    // Как `open_entry` в wp-app: смена трека сбрасывает защёлки стемов,
    // отменяет разделение и отпускает прежние blob-ссылки стемов.
    this.resetStemState();
    this.refreshButtons();
    // Новый выбор трека — новая попытка самолечения, если элемент снова залип.
    this.healing.delete(this.tracks[next].id);
    try {
      localStorage.setItem(CURRENT_KEY, this.tracks[next].id);
    } catch {
      // необязательно
    }
    const track = this.tracks[next];
    // Каждый выбор трека — новая blob-ссылка: WebKit на iOS не открывает
    // прежний адрес второй раз после смены src.
    const url = this.freshUrl(track);
    if (url === "") {
      this.showToast(
        "Файл пуст — перезапустите плеер: данные могут вернуться из памяти",
      );
    }
    this.loadTrack(track, url, autoplay);
    this.updateMediaSession();
    this.syncPlaybackState();
    this.updatePlate();
    this.renderTracks();
  }

  private startCurrent(): void {
    if (this.state.recording) {
      // Во время записи с микрофона воспроизведение не запускается.
      return;
    }
    if (!this.state.hasTracks || !this.tracks[this.currentIndex]) {
      return;
    }
    // Дека на паузе ради разделения стемов: не запускаем микс поверх
    // обработки — готовый стем сам продолжит с сохранённой позиции.
    if (this.stemPausedDeck || this.stemProcessingActive()) {
      return;
    }
    const url = this.urlForCurrent();
    if (url === "") {
      this.showToast(
        "Файл пуст — перезапустите плеер или импортируйте трек заново",
      );
      return;
    }
    // Нажатие Play — новая попытка самолечения, если трек до этого не открылся.
    this.healing.delete(this.tracks[this.currentIndex].id);
    this.loadCurrent(url, true);
    this.updateMediaSession();
    this.updatePlate();
  }

  private onTrackEnded(): void {
    // Как `handle_track_end` в wp-app: во время перемотки дека стоит на
    // паузе, и конец старого файла не должен переключать плейлист.
    if (this.rewind) {
      return;
    }
    // Во время скретча «винила» пластинка в руке: конец файла не должен
    // переключать плейлист — рука может держать её у самого конца дорожки
    // (позиция ограничена с запасом), а автопереход случится после
    // отпускания пластинки.
    if (this.vinylScratch !== null) {
      return;
    }
    // Стемы на конце трека: как `handle_track_end` в wp-app — возвращаем
    // микс, отжимаем защёлки «1-4»/«3-2» и жмём Stop (со щелчком), затем
    // обычная логика перехода. Стем на следующий трек не переносится.
    const hadStem = this.state.stem !== "mix" || this.stemSource !== "mix";
    if (hadStem) {
      this.resetStemState();
      this.refreshButtons();
      this.refreshPowerVisuals();
      if (this.currentIndex + 1 < this.tracks.length) {
        // Автопереход идёт через select() — он освободит старый кэш стемов.
        this.engine.playEffect("stop");
        this.select(this.currentIndex + 1, true);
        this.updatePlate();
        this.kick();
        return;
      }
    }
    if (this.currentIndex + 1 < this.tracks.length) {
      this.select(this.currentIndex + 1, true);
      return;
    }
    // Конец ленты: прибор останавливается, клавиша Play отжимается —
    // как у настоящей деки, с щелчком stop.mp3.
    this.engine.playEffect("stop");
    this.state.transport = "none";
    this.state.paused = false;
    this.syncVinylPending();
    this.syncPlaybackState();
    this.refreshButtons();
    this.refreshPowerVisuals();
    this.updatePlate();
    this.kick();
  }

  private totalDuration(): number {
    return this.tracks.reduce((sum, track) => sum + Math.max(0, track.duration), 0);
  }

  private timelinePosition(): number {
    if (this.rewind) {
      return this.rewind.position;
    }
    if (this.tracks.length === 0) {
      return 0;
    }
    let before = 0;
    for (let index = 0; index < this.currentIndex; index += 1) {
      before += Math.max(0, this.tracks[index].duration);
    }
    const duration = Math.max(0, this.tracks[this.currentIndex]?.duration ?? 0);
    const within = Math.min(this.engine.currentTime, duration);
    return before + Math.max(0, within);
  }

  private splitPosition(position: number): [number, number] {
    if (this.tracks.length === 0) {
      return [0, 0];
    }
    let before = 0;
    for (let index = 0; index < this.tracks.length; index += 1) {
      const duration = Math.max(0, this.tracks[index].duration);
      if (position < before + duration || index === this.tracks.length - 1) {
        const local = clamp(
          position - before,
          0,
          Math.max(0, duration - 0.05),
        );
        return [index, local];
      }
      before += duration;
    }
    const last = this.tracks.length - 1;
    return [last, Math.max(0, this.tracks[last].duration)];
  }

  private urlFor(track: TrackRecord): string {
    const bytes = this.trackBytes.get(track.id);
    // После убийства приложения iOS в фоне blob в IndexedDB может вернуться
    // пустым (известный баг WebKit). Такой файл не проиграется: лучше
    // сказать прямо, чем рапортовать «формат не поддерживается».
    if (!bytes && track.blob.size === 0) {
      diagLog("error", "лента: файл пуст", { track: track.name, id: track.id });
      return "";
    }
    const cached = this.urls.get(track.id);
    if (cached) {
      return cached;
    }
    // Blob из памяти: не зависит от того, отдаёт ли WebKit файл из IndexedDB.
    const blob = bytes ? new Blob([bytes], { type: track.blob.type }) : track.blob;
    const url = URL.createObjectURL(blob);
    this.urls.set(track.id, url);
    return url;
  }

  /**
   * Свежая blob-ссылка на трек: старый адрес отзывается, новый собирается из
   * байтов в памяти, если они уже прочитаны. WebKit на iOS открывает один и
   * тот же blob-адрес в медиаэлементе только один раз — повторная загрузка
   * после смены трека даёт MediaError 4 и «Load failed» у `fetch`.
   */
  private freshUrl(track: TrackRecord): string {
    const previous = this.urls.get(track.id);
    if (previous) {
      URL.revokeObjectURL(previous);
      this.urls.delete(track.id);
    }
    return this.urlFor(track);
  }

  private freshUrlForCurrent(): string {
    const track = this.tracks[this.currentIndex];
    if (!track) {
      return "";
    }
    // Самолечение должно вернуть свежий адрес того источника, который сейчас
    // в движке: если играет стем, пересоздаём его blob-ссылку, а не микса.
    if (this.stemSource !== "mix") {
      const stemUrl = this.freshStemUrl(this.stemSource);
      if (stemUrl !== "") {
        return stemUrl;
      }
    }
    return this.freshUrl(track);
  }

  private urlForCurrent(): string {
    const track = this.tracks[this.currentIndex];
    if (!track) {
      return "";
    }
    // Выбран стем и уже готов — держим его и при повторном Play/Stop/Play;
    // пока разделение идёт, звучит исходный микс.
    if (this.state.stem !== "mix") {
      const stemUrl = this.stemUrlFor(this.state.stem);
      if (stemUrl !== "") {
        return stemUrl;
      }
    }
    return this.urlFor(track);
  }

  private isStemUrl(url: string): boolean {
    const cache = this.stemCache;
    return (
      cache !== null &&
      (cache.vocalsUrl === url || cache.instrumentalUrl === url)
    );
  }

  /** Загружает трек в движок: байты из памяти (если уже прочитаны) уходят
   * декодеру, а остальные подтягиваются в фоне. Стемы — большие WAV,
   * поэтому их не декодируем заранее и не подменяем байтами оригинала. */
  private loadTrack(track: TrackRecord, url: string, autoplay: boolean): void {
    if (this.isStemUrl(url)) {
      this.engine.load(url, autoplay, track.name, false, null, false, false);
      return;
    }
    this.engine.load(
      url,
      autoplay,
      track.name,
      false,
      this.trackBytes.get(track.id) ?? null,
    );
    this.prepareTrack(track);
  }

  private loadCurrent(url: string, autoplay: boolean): void {
    const track = this.tracks[this.currentIndex];
    if (!track) {
      this.engine.load(url, autoplay);
      return;
    }
    this.loadTrack(track, url, autoplay);
  }

  /**
   * Читает байты трека в память и отдаёт их декодеру, если трек выбран
   * сейчас. Ошибка чтения не фатальна: трек играет с blob-ссылки IndexedDB,
   * а при сбое сработает обычное лечение.
   */
  private prepareTrack(track: TrackRecord): void {
    const cached = this.trackBytes.get(track.id);
    if (cached) {
      this.deliverTrackBytes(track, cached);
      return;
    }
    void this.rememberTrackBytes(track).then((data) => {
      if (data) {
        this.deliverTrackBytes(track, data);
      }
    });
  }

  /** Читает байты трека один раз; параллельные вызовы делят одно чтение. */
  private rememberTrackBytes(track: TrackRecord): Promise<ArrayBuffer | null> {
    const cached = this.trackBytes.get(track.id);
    if (cached) {
      return Promise.resolve(cached);
    }
    const running = this.readingBytes.get(track.id);
    if (running) {
      return running;
    }
    const pending = readTrackBytes(track)
      .then((data) => {
        if (data) {
          this.cacheTrackBytes(track.id, data);
        }
        return data;
      })
      .finally(() => {
        if (this.readingBytes.get(track.id) === pending) {
          this.readingBytes.delete(track.id);
        }
      });
    this.readingBytes.set(track.id, pending);
    return pending;
  }

  private cacheTrackBytes(id: string, data: ArrayBuffer): void {
    this.trackBytes.delete(id);
    this.trackBytes.set(id, data);
    const currentId = this.tracks[this.currentIndex]?.id;
    for (const key of [...this.trackBytes.keys()]) {
      if (this.trackBytes.size <= TRACK_BYTES_LIMIT) {
        break;
      }
      if (key === id || key === currentId) {
        continue;
      }
      this.trackBytes.delete(key);
    }
  }

  private deliverTrackBytes(track: TrackRecord, data: ArrayBuffer): void {
    const current = this.tracks[this.currentIndex];
    if (current && current.id === track.id) {
      this.engine.setTrackBytes(data);
    }
  }

  private isPlaying(): boolean {
    return (
      this.state.powerOn &&
      this.state.transport === "play" &&
      !this.state.paused &&
      !this.state.recording
    );
  }

  // ── Отрисовка ──────────────────────────────────────────────────────────

  private kick(): void {
    if (this.raf !== 0) {
      return;
    }
    this.lastFrame = 0;
    this.raf = requestAnimationFrame(this.frame);
  }

  private frame = (time: number): void => {
    const dt =
      this.lastFrame === 0
        ? 1 / 60
        : Math.min(0.05, (time - this.lastFrame) / 1000);
    this.lastFrame = time;

    const reelsMoving = notaAdvanceReels(this.state, dt);
    if (reelsMoving) {
      this.paintReels();
      this.paintCounter();
    }
    this.tickRewind(dt);
    // Скретч «винила»: досылка позиции в аудиодвижок, столл и проверка
    // предусловий захвата (см. `tickVinylScratch`).
    this.tickVinylScratch(time);
    this.tickVinylDjScratch(time);

    // Винил: пластинка и тонарм живут, пока открыто их окно; запрошенный
    // запуск стартует с касания иглы.
    let vinylMoving = false;
    if (this.activeWindow === "vinyl") {
      this.vinylMech.setSeek(this.rewind ? this.rewind.dir : 0);
      vinylMoving = this.vinylMech.advance(dt, this.vinylPlayback());
      this.vinylRefs.paint(this.vinylMech);
      // DJ-вертушка: мотор её диск не крутит (только рука), а тонарм и
      // защёлка следуют питанию мгновенно.
      this.vinylDjMech.advance();
      this.vinylDjRefs.paint(this.vinylDjMech);
      this.pumpVinylPendingStart();
    }

    const recording = this.state.powerOn && this.state.recording;
    const hearing =
      this.state.powerOn &&
      this.state.transport === "play" &&
      !this.state.paused &&
      this.engine.playing;
    // Во время записи стрелки показывают вход микрофона после регуляторов
    // «ЗАПИСЬ», а не стоящий на паузе плейбек.
    const [peakLeft, peakRight] = recording
      ? this.engine.recordVu()
      : this.engine.vu();
    let settling = false;
    for (const [channel, peak] of [
      [0, peakLeft],
      [1, peakRight],
    ] as const) {
      const previous = this.needle[channel];
      const target = hearing || recording ? vuLevel(peak) : 0;
      const next = this.state.powerOn ? smoothVuDt(previous, target, dt) : 0;
      this.needle[channel] = next;
      if (Math.abs(next) > 0.0015) {
        settling = true;
      }
    }
    this.paintNeedles();

    if (
      this.rewind ||
      recording ||
      (this.state.transport === "play" && !this.state.paused)
    ) {
      this.updateProgress();
    }

    if (
      reelsMoving ||
      settling ||
      recording ||
      this.rewind ||
      vinylMoving ||
      this.vinylPendingStart ||
      // Скретч: кадр нужен тику досылки позиции, даже когда диск в руке и
      // механика ничего не двигается.
      this.vinylScratch !== null ||
      this.vinylDjScratch !== null
    ) {
      this.raf = requestAnimationFrame(this.frame);
    } else {
      this.raf = 0;
      this.lastFrame = 0;
      this.needle[0] = 0;
      this.needle[1] = 0;
      this.paintNeedles();
    }
  };

  private paintReels(): void {
    const { reelLeft, reelRight, spoolAxisLeft, spoolAxisRight } = this.refs;
    reelLeft.style.transform = `rotate(${this.state.angleLeft}rad)`;
    reelRight.style.transform = `rotate(${this.state.angleRight}rad)`;
    spoolAxisLeft.style.transform = `rotate(${this.state.angleLeft}rad)`;
    spoolAxisRight.style.transform = `rotate(${this.state.angleRight}rad)`;
  }

  private paintCounter(): void {
    for (const strip of this.refs.counterStrips) {
      const position = this.state.counter / 10 ** strip.place;
      const offset = notaCounterOffset(position);
      strip.image.style.transform = `translateY(${
        (offset + strip.shift) * this.scale
      }px)`;
    }
  }

  private paintKnobs(): void {
    for (const [index, knob] of this.refs.knobs.entries()) {
      const level = this.state.knobLevel(index);
      knob.element.dataset.level = String(level);
      knob.image.style.transform = `rotate(${notaKnobAngle(level)}rad)`;
    }
  }

  private paintNeedles(): void {
    this.refs.needleLeft.style.transform = `rotate(${
      this.needle[0] * VU_SWEEP
    }rad)`;
    this.refs.needleRight.style.transform = `rotate(${
      this.needle[1] * VU_SWEEP
    }rad)`;
  }

  private refreshAll(): void {
    this.refreshPowerVisuals();
    this.refreshButtons();
    this.updatePlate();
    this.updateProgress();
    this.paintKnobs();
  }

  private refreshPowerVisuals(): void {
    const powered = this.state.powerOn;
    const mechanism = notaMechanismLifted(this.state);
    const sprite = notaPanelSprite(powered, mechanism);
    // Слои PSD: переключается видимость, src не подменяется.
    for (const [name, image] of Object.entries(this.refs.panels)) {
      image.style.display = name === sprite ? "" : "none";
    }
    this.refs.light.style.display = powered ? "" : "none";
    this.refs.vuDialLeft.style.display = powered ? "" : "none";
    this.refs.vuDialRight.style.display = powered ? "" : "none";
    // REC на пустом плейлисте сразу заправляет ленту: катушки появляются
    // в том же кадре, что и нажатие «ЗАПИСЬ».
    const taped = notaHasTape(this.state) ? "" : "none";
    this.refs.tapeLeft.style.display = taped;
    this.refs.tapeRight.style.display = taped;
    this.refs.reelLeft.style.display = taped;
    this.refs.reelRight.style.display = taped;
  }

  private refreshButtons(): void {
    for (const button of this.refs.buttons) {
      const action = button.spec.action as NotaAction;
      let sprite = button.spec.normal;
      if (button.element.classList.contains("held")) {
        sprite = button.spec.pressed;
      } else if (this.isLatched(action)) {
        sprite = button.spec.hover;
      }
      this.setButtonSprite(button, sprite);
    }
  }

  /** Состояние клавиши: как слои PSD — включается нужный заранее созданный
   * слой. Подмена `src` дала бы зазор декодирования WebKit: старая картинка
   * на несколько кадров показывается в новой коробке — клавиша «пляшет». */
  private setButtonSprite(button: ButtonRef, name: string): void {
    for (const [spriteName, image] of Object.entries(button.images)) {
      image.style.display = spriteName === name ? "" : "none";
    }
  }

  private isLatched(action: NotaAction): boolean {
    switch (action) {
      case "power":
        return this.state.powerOn;
      case "record":
        return this.state.recording;
      case "prev":
      case "play":
      case "next":
        return this.state.transport === action;
      case "pause":
        return this.state.paused;
      case "speed9":
        return !this.state.speed19;
      case "speed19":
        return this.state.speed19;
      case "noise":
        return this.state.noiseOn;
      case "key:oneFour":
        return this.state.stem === "vocals";
      case "key:threeTwo":
        return this.state.stem === "instrumental";
      default:
        return false;
    }
  }

  /** Табличка ленты всплывает при управлении декой и уплывает вниз через
   * пару секунд — когда трек уже назван или пошло воспроизведение. Исключение
   * — перемотка: во неё карточка не уплывает, чтобы было видно название и
   * позицию и понятно, когда останавливать. */
  private showPlate(): void {
    this.plate.classList.remove("plate--hidden");
    if (this.plateTimer !== 0) {
      window.clearTimeout(this.plateTimer);
      this.plateTimer = 0;
    }
    // Во время перемотки таймер на скрытие не ставим: пользователь смотрит
    // на карточку, чтобы понять, где остановить. Как только перемотка снята
    // (следующее нажатие), showPlate() отработает уже с пустым rewind и
    // вернёт обычное скрытие через 2,6 секунды.
    if (this.rewind) {
      return;
    }
    this.plateTimer = window.setTimeout(() => {
      this.plateTimer = 0;
      this.plate.classList.add("plate--hidden");
    }, 2600);
  }

  private hidePlate(): void {
    if (this.plateTimer !== 0) {
      window.clearTimeout(this.plateTimer);
      this.plateTimer = 0;
    }
    this.plate.classList.add("plate--hidden");
  }

  private updatePlate(): void {
    const track = this.tracks[this.currentIndex];
    this.plateTitle.textContent = track ? track.name : "Лента не заправлена";
    this.plateMeta.textContent = this.plateHint();
    this.plateBar.style.width = "0%";
    this.updateProgress();
    // Табличка и этикетка винила показывают одно и то же название трека.
    this.refreshVinyl();
  }

  private plateHint(): string {
    if (this.state.powerOn && this.state.recording) {
      return "Идёт запись";
    }
    if (!this.state.hasTracks) {
      return "НОТА → добавить музыку";
    }
    if (this.stemTask) {
      if (this.stemTask.stage === "model") {
        const percent = Math.round(this.stemTask.stageFraction * 100);
        return `Загрузка модели… ${percent}%`;
      }
      if (this.stemTask.stage === "init") {
        return "Подготовка нейросети…";
      }
      const percent = Math.round(this.stemTask.progress * 100);
      return `Обработка… ${percent}%`;
    }
    if (!this.state.powerOn) {
      return "Включите СЕТЬ";
    }
    if (this.state.transport === "prev" || this.state.transport === "next") {
      return "Перемотка";
    }
    if (this.state.transport === "play") {
      if (this.state.paused) {
        return "Пауза";
      }
      const speed = this.state.speed19 ? "19,05" : "9,53";
      const stem =
        this.state.stem === "vocals"
          ? " · только вокал"
          : this.state.stem === "instrumental"
            ? " · только инструментал"
            : "";
      return `Играет · ${speed} см/с${stem}`;
    }
    return "Нажмите Play";
  }

  private updateProgress(): void {
    if (this.state.recording) {
      this.plateBar.style.width = "0%";
      this.plateMeta.textContent = this.plateHint();
      return;
    }
    if (this.stemTask) {
      const percent = Math.round(this.stemTask.progress * 100);
      this.plateBar.style.width = `${Math.min(100, percent)}%`;
      this.plateMeta.textContent = this.plateHint();
      return;
    }
    const track = this.tracks[this.currentIndex];
    const duration = track?.duration ?? 0;
    if (duration <= 0) {
      this.plateBar.style.width = "0%";
      this.plateMeta.textContent = this.plateHint();
      return;
    }
    // Во время перемотки позиция живёт в `rewind`, а не в аудиоэлементе.
    const position = this.rewind
      ? this.splitPosition(this.rewind.position)[1]
      : this.engine.currentTime;
    this.plateBar.style.width = `${Math.min(100, (position / duration) * 100)}%`;
    this.plateMeta.textContent = `${this.plateHint()} · ${formatTime(
      position,
    )} / ${formatTime(duration)}`;
  }

  /** iOS держит звук в фоне, только пока сессия считается активной.
   * playbackState сообщает системе правду: «playing» удерживает сессию в
   * фоне и показывает пульт на блокировке. Без него Safari глушит вкладку
   * как обычный сайт при сворачивании. */
  private syncPlaybackState(): void {
    if (!("mediaSession" in navigator)) {
      return;
    }
    navigator.mediaSession.playbackState = this.isPlaying()
      ? "playing"
      : this.state.transport === "none"
        ? "none"
        : "paused";
  }

  /** Прогресс и длительность для системного пульта (Пункт управления,
   * экран блокировки). Обновляется на timeupdate; iOS изредка отклоняет
   * недостоверные значения — глотаем, это не критично. */
  private syncPositionState(): void {
    if (!("mediaSession" in navigator)) {
      return;
    }
    const duration = this.engine.duration;
    if (!Number.isFinite(duration) || duration <= 0) {
      return;
    }
    try {
      navigator.mediaSession.setPositionState({
        duration,
        playbackRate: this.engine.playbackRate,
        position: this.engine.currentTime,
      });
    } catch {
      // На пульте просто не будет бегунка — не страшно.
    }
  }

  private updateMediaSession(): void {
    if (!("mediaSession" in navigator) || !("MediaMetadata" in window)) {
      return;
    }
    const track = this.tracks[this.currentIndex];
    if (!track) {
      navigator.mediaSession.metadata = null;
      return;
    }
    navigator.mediaSession.metadata = new MediaMetadata({
      title: track.name,
      artist: "Нота-203",
      album: "WINPLAYER",
      artwork: [
        {
          src: "./icons/icon-180.png?v=3",
          sizes: "180x180",
          type: "image/png",
        },
        {
          src: "./icons/icon-512.png?v=3",
          sizes: "512x512",
          type: "image/png",
        },
      ],
    });
  }

  private resize(): void {
    this.scale = this.deck.clientWidth / layout.design[0];
    this.paintCounter();
    this.vinylRefs?.resize();
    this.vinylDjRefs?.resize();
    // Лента окон держит сдвиг в пикселях: после поворота экрана или ресайза
    // старый сдвиг показывал половину соседнего окна — как будто окно
    // сменилось само.
    this.carousel?.layout();
  }

  private async preloadSprites(): Promise<void> {
    const sources = [
      ...deckImageSources(this.refs),
      ...vinylImageSources(this.vinylRefs),
      ...vinylImageSources(this.vinylDjRefs),
    ];
    await Promise.race([
      Promise.all(
        sources.map(
          (src) =>
            new Promise<void>((resolve) => {
              const image = new Image();
              image.onload = () => resolve();
              image.onerror = () => resolve();
              image.src = src;
            }),
        ),
      ),
      new Promise<void>((resolve) => window.setTimeout(resolve, 8000)),
    ]);
  }

  // ── Плейлист (шторка) ──────────────────────────────────────────────────

  private openSheet(): void {
    this.hidePlate();
    this.sheet.hidden = false;
    this.backdrop.hidden = false;
    requestAnimationFrame(() => {
      this.sheet.classList.add("open");
      this.backdrop.classList.add("open");
    });
    this.renderTracks();
    this.updateStorage();
  }

  private closeSheet(): void {
    this.sheet.classList.remove("open");
    this.backdrop.classList.remove("open");
    window.setTimeout(() => {
      if (!this.sheet.classList.contains("open")) {
        this.sheet.hidden = true;
        this.backdrop.hidden = true;
      }
    }, 260);
  }

  private toggleSheet(): void {
    if (this.sheet.hidden) {
      this.openSheet();
    } else {
      this.closeSheet();
    }
  }

  private renderTracks(): void {
    this.trackList.replaceChildren();
    if (this.tracks.length === 0) {
      const empty = document.createElement("li");
      empty.className = "empty";
      empty.textContent =
        "Лента пуста. Добавьте MP3, M4A, FLAC или WAV — файлы останутся в памяти приложения.";
      this.trackList.append(empty);
      return;
    }
    for (const [index, track] of this.tracks.entries()) {
      const row = document.createElement("li");
      row.className = "row";
      if (index === this.currentIndex) {
        row.classList.add("current");
      }
      const play = document.createElement("button");
      play.type = "button";
      play.className = "row-play";
      const number = document.createElement("span");
      number.className = "row-index";
      number.textContent = String(index + 1).padStart(2, "0");
      const name = document.createElement("span");
      name.className = "row-name";
      name.textContent = track.name;
      const time = document.createElement("span");
      time.className = "row-time";
      time.textContent = formatTime(track.duration);
      play.append(number, name, time);
      play.addEventListener("click", () => {
        const autoplay = this.wantsPlayback();
        this.select(index, autoplay);
      });
      const save = track.recorded
        ? document.createElement("button")
        : null;
      if (save) {
        save.type = "button";
        save.className = "row-save";
        save.setAttribute("aria-label", `Сохранить ${track.name} в «Файлы»`);
        save.title = "Сохранить в «Файлы»";
        save.textContent = "↓";
        save.addEventListener("click", () => void this.saveRecordedTrack(track));
      }
      const remove = document.createElement("button");
      remove.type = "button";
      remove.className = "row-remove";
      remove.setAttribute("aria-label", `Убрать ${track.name}`);
      remove.textContent = "×";
      remove.addEventListener("click", () => void this.deleteTrack(track));
      if (save) {
        row.append(play, save, remove);
      } else {
        row.append(play, remove);
      }
      this.trackList.append(row);
    }
  }

  private async updateStorage(): Promise<void> {
    if (this.tracks.length === 0) {
      this.storage.textContent = "Память приложения: пусто";
      return;
    }
    try {
      const { used, quota, persisted } = await storageUsage();
      const usedText = `${(used / 1_048_576).toFixed(1)} МБ`;
      const quotaText = quota > 0 ? ` из ~${(quota / 1_048_576).toFixed(0)} МБ` : "";
      const safe = persisted ? " · постоянная" : "";
      const low =
        quota > 0 && used / quota > 0.9 ? " · мало места" : "";
      this.storage.textContent = `Память приложения: ${usedText}${quotaText}${safe}${low}`;
    } catch {
      this.storage.textContent = `Треков: ${this.tracks.length}`;
    }
  }

  private maybeFirstRun(): void {
    if (this.tracks.length > 0 || localStorage.getItem(VISITED_KEY)) {
      return;
    }
    try {
      localStorage.setItem(VISITED_KEY, "1");
    } catch {
      // необязательно
    }
    window.setTimeout(() => this.openSheet(), 700);
  }

  // ── Журнал диагностики ────────────────────────────────────────────────

  private openDiag(): void {
    this.renderDiag();
    must("diag-overlay").hidden = false;
  }

  private closeDiag(): void {
    must("diag-overlay").hidden = true;
  }

  private renderDiag(): void {
    const log = diagFormat();
    must<HTMLElement>("diag-log").textContent = log || "Журнал пуст";
  }

  /** Копирует журнал в буфер обмена, чтобы отправить на анализ. */
  private async copyDiag(): Promise<void> {
    const text = diagFormat();
    try {
      await navigator.clipboard.writeText(text);
      this.showToast("Журнал скопирован");
    } catch {
      // Safari изредка отказывает в буфере обмена: запасной вариант —
      // временный textarea и выделение.
      const area = document.createElement("textarea");
      area.value = text;
      area.style.position = "fixed";
      area.style.opacity = "0";
      document.body.append(area);
      area.focus();
      area.select();
      area.setSelectionRange(0, text.length);
      const copied = document.execCommand("copy");
      area.remove();
      this.showToast(
        copied ? "Журнал скопирован" : "Не удалось скопировать — сфотографируйте журнал",
      );
    }
  }

  private showToast(text: string): void {
    this.toast.textContent = text;
    this.toast.classList.add("show");
    window.clearTimeout((this.toast as HTMLElement & { timer?: number }).timer);
    (this.toast as HTMLElement & { timer?: number }).timer = window.setTimeout(
      () => this.toast.classList.remove("show"),
      3200,
    );
  }
}

function must<T extends HTMLElement = HTMLElement>(id: string): T {
  const element = document.getElementById(id);
  if (!element) {
    throw new Error(`в разметке нет #${id}`);
  }
  return element as T;
}

function clamp(value: number, min: number, max: number): number {
  return Math.min(max, Math.max(min, value));
}

function formatTime(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds <= 0) {
    return "0:00";
  }
  const total = Math.floor(seconds);
  const minutes = Math.floor(total / 60);
  const rest = total % 60;
  return `${minutes}:${String(rest).padStart(2, "0")}`;
}

/** Имя файла записи — как `Запись_YYYY-MM-DD_HH-MM-SS` в Windows-версии. */
function recordingName(): string {
  const now = new Date();
  const pad = (value: number) => String(value).padStart(2, "0");
  return (
    `Запись_${now.getFullYear()}-${pad(now.getMonth() + 1)}-${pad(now.getDate())}` +
    `_${pad(now.getHours())}-${pad(now.getMinutes())}-${pad(now.getSeconds())}`
  );
}

/** Понятная причина отказа микрофона для тоста. */
function recordingErrorMessage(error: unknown): string {
  if (error instanceof DOMException) {
    if (error.name === "NotAllowedError") {
      return "нет доступа к микрофону — разрешите его в настройках Safari";
    }
    if (error.name === "NotFoundError") {
      return "микрофон не найден";
    }
    if (error.name === "NotReadableError") {
      return "микрофон занят другим приложением";
    }
  }
  return error instanceof Error ? error.message : "неизвестная ошибка";
}


