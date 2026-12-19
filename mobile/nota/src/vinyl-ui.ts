//! DOM-окно «винил»: раскладка из `vinyl-layout.json`, слои как в PSD.
//!
//! Тот же принцип, что у деки «Ноты» (`deck.ts`): спрайты — обычные `<img>`,
//! повороты — CSS transform (120 Гц на ProMotion), состояния кнопок — заранее
//! созданные слои с переключением видимости. Порядок слоёв повторяет
//! `paint/sprites.rs` из Windows-версии: опорный диск, лампа регулятора
//! скорости поверх опорного диска, пластинка с бликом и этикеткой, шпиндель,
//! база тонарма, открытая защёлка под тонармом, сам тонарм, пластина под
//! тонармом, закрытая защёлка поверх тонарма, ручка строуба с бликом,
//! бегунок громкости и кнопки с лампочками подсветки.

import layoutJson from "./generated/vinyl-layout.json";
import {
  VINYL_HOLD_DELAY_MS,
  VINYL_SCRATCH_R_OUTER,
  vinylButtonLit,
  vinylPitchAngle,
  vinylPitchDragLevel,
  vinylScratchAngle,
  vinylScratchHit,
  vinylVolumeLevel,
  vinylVolumeThumbRect,
  type VinylMechanics,
} from "./vinyl";

/** Действия кнопок панели «винила» (как VINYL_BUTTONS в vinyl.rs). */
export type VinylAction = "power" | "prev" | "play" | "next" | "stop";

interface SpriteGeometry {
  src: string;
  x: number;
  y: number;
  w: number;
  h: number;
  canvas: [number, number];
}

interface ButtonSpec {
  rect: [number, number, number, number];
  normal: string;
  pressed: string;
  action: string;
  label: string;
}

type Rect = [number, number, number, number];

interface VinylLayout {
  design: [number, number];
  sprites: Record<string, SpriteGeometry>;
  buttons: ButtonSpec[];
  pivots: {
    disk: [number, number];
    tonarm: [number, number];
    strobe: [number, number];
  };
  rects: Record<string, Rect>;
  backlightSize: number;
  volumeTrack: { top: number; bottom: number };
}

export const vinylLayout = layoutJson as unknown as VinylLayout;

const W = vinylLayout.design[0];
const H = vinylLayout.design[1];

/** Увеличение хода пальца для ручки строуба: полный ход — 400 design-единиц,
 * на экране это около 60 px, поэтому движение растягивается (как у регуляторов
 * «Ноты», KNOB_TOUCH_GAIN). */
const PITCH_TOUCH_GAIN = 0.35;

export interface VinylButtonRef {
  spec: ButtonSpec;
  element: HTMLButtonElement;
  images: Record<string, HTMLImageElement>;
  lamp: HTMLImageElement;
  held: boolean;
}

export interface VinylState {
  powerOn: boolean;
  playing: boolean;
  hasTracks: boolean;
}

export interface VinylRefs {
  root: HTMLDivElement;
  window: HTMLDivElement;
  buttons: VinylButtonRef[];
  /** Название на этикетке: пусто, пока трек не загружен (без «unknown»). */
  setTitle: (text: string) => void;
  /** Видимые состояния: лампы, регулятор скорости, наличие диска. */
  update: (state: VinylState) => void;
  /** Повороты диска, тонарма и ручки строуба + защёлка. */
  paint: (mechanics: VinylMechanics) => void;
  setVolume: (volume: number) => void;
  resize: () => void;
}

export interface VinylCallbacks {
  onAction: (action: VinylAction) => void;
  /** Щелчок кнопки панели «винила» при нажатии (`vinyl_btn.mp3`, как в
   * Windows-версии). */
  onButtonSound: () => void;
  /** Удержание NEXT/PREV: перемотка ленты, пока кнопка нажата (`active`
   * включается после `VINYL_HOLD_DELAY_MS` и снимается на отпускании). */
  onSeekHold: (action: "prev" | "next", active: boolean) => void;
  onPitch: (level: number, live: boolean) => void;
  onVolume: (level: number, live: boolean) => void;
  /** Текущее положение ручки строуба: от него идёт отсчёт перетаскивания. */
  getPitchLevel: () => number;
  /** Палец берёт пластинку за бороздки («диджейский» скретч): угол курсора
   * относительно оси в момент захвата. Возвращает `true`, если захват
   * состоялся — только тогда зона забирает жест у пальца. */
  onScratchBegin: (angle: number) => boolean;
  /** Движение руки: угол курсора относительно оси пластинки (рад). */
  onScratchMove: (angle: number) => void;
  /** Пластинка отпущена: мотор снова правит вращением. */
  onScratchEnd: () => void;
}

function pxX(value: number): string {
  return `${(value / W) * 100}%`;
}

function pxY(value: number): string {
  return `${(value / H) * 100}%`;
}

function spriteGeometry(name: string): SpriteGeometry {
  const geometry = vinylLayout.sprites[name];
  if (!geometry) {
    throw new Error(`в раскладке винила нет спрайта ${name}`);
  }
  return geometry;
}

/** Спрайт на полотне окна: координаты уже design-единицы полотна. */
function canvasSprite(
  name: string,
  pivot?: [number, number],
): HTMLImageElement {
  const geometry = spriteGeometry(name);
  const image = new Image();
  image.src = geometry.src;
  image.alt = "";
  image.draggable = false;
  image.decoding = "async";
  image.className = "sprite";
  image.style.left = pxX(geometry.x);
  image.style.top = pxY(geometry.y);
  image.style.width = pxX(geometry.w);
  image.style.height = pxY(geometry.h);
  if (pivot) {
    const originX = ((pivot[0] - geometry.x) / geometry.w) * 100;
    const originY = ((pivot[1] - geometry.y) / geometry.h) * 100;
    image.style.transformOrigin = `${originX}% ${originY}%`;
  }
  return image;
}

/** Доля спрайта внутри полотна слоя (как `innerPlacement` в deck.ts):
 * видимая часть ставится в `rect + alpha-bbox`. */
function innerPlacement(
  geometry: SpriteGeometry,
  rect: Rect,
): { left: string; top: string; width: string; height: string } {
  return {
    left: `${(geometry.x / rect[2]) * 100}%`,
    top: `${(geometry.y / rect[3]) * 100}%`,
    width: `${(geometry.w / rect[2]) * 100}%`,
    height: `${(geometry.h / rect[3]) * 100}%`,
  };
}

/** Прозрачная зона захвата (ручка строуба, шкала громкости). */
function hitZone(rect: Rect, label: string): HTMLDivElement {
  const element = document.createElement("div");
  element.className = "hit vinyl-zone";
  // Свайп окон здесь не начинается: это вертикальные регуляторы.
  element.dataset.noswipe = "1";
  element.setAttribute("role", "slider");
  element.setAttribute("aria-label", label);
  element.style.left = pxX(rect[0]);
  element.style.top = pxY(rect[1]);
  element.style.width = pxX(rect[2]);
  element.style.height = pxY(rect[3]);
  return element;
}

export function buildVinyl(
  container: HTMLElement,
  callbacks: VinylCallbacks,
): VinylRefs {
  const window_ = document.createElement("div");
  window_.className = "vinyl-window";
  const root = document.createElement("div");
  root.className = "vinyl-inner";
  window_.append(root);
  container.append(window_);

  const { rects, pivots } = vinylLayout;

  // ── Слои по порядку рисования (paint/sprites.rs) ────────────────────────
  const background = canvasSprite("vinyl_background");
  root.append(background);

  // Опорный диск виден и без пластинки: это вертушка проигрывателя. Крутится
  // вместе с пластинкой (та же ось шпинделя).
  const platter = canvasSprite("vinyl_platter", pivots.disk);
  root.append(platter);

  // Регулятор скорости (OFF/33/45): лампа погашена и подсвечена. Рисуется
  // поверх опорного диска, но под пластинкой: край пластинки перекрывает
  // часть свечения, как в PSD.
  const speedOff = canvasSprite("speed_control_light_off");
  const speedOn = canvasSprite("speed_control_light_on");
  speedOn.style.display = "none";
  root.append(speedOff, speedOn);

  // Пластинка лежит на опорном диске и крутится вокруг шпинделя; без диска
  // в ленте её нет вовсе. Блик НЕ вращается (отражение света).
  const disk = canvasSprite("vinyl_disk", pivots.disk);
  const diskGlint = canvasSprite("vinyl_disk_glint");
  // Площадка названия и текст — часть этикетки: крутятся вместе с диском.
  const titlePlate = canvasSprite("vinyl_track_title", pivots.disk);
  const titleText = document.createElement("div");
  titleText.className = "vinyl-title";
  {
    const rect = rects.titleText;
    titleText.style.left = pxX(rect[0]);
    titleText.style.top = pxY(rect[1]);
    titleText.style.width = pxX(rect[2]);
    titleText.style.height = pxY(rect[3]);
    const originX = ((pivots.disk[0] - rect[0]) / rect[2]) * 100;
    const originY = ((pivots.disk[1] - rect[1]) / rect[3]) * 100;
    titleText.style.transformOrigin = `${originX}% ${originY}%`;
  }
  const diskGroup = [disk, diskGlint, titlePlate, titleText];
  for (const element of diskGroup) {
    element.style.display = "none";
    root.append(element);
  }

  // Подбор названия: на айфоне площадка занимает всего ~45 px, поэтому
  // длинный заголовок уменьшается и переносится на две строки — текст
  // «напечатан» на этикетке и не обрезается (как и в Windows-версии,
  // только там шрифт просто ужимается в одну строку).
  const measureCtx = document.createElement("canvas").getContext("2d");
  function titleWidth(text: string, px: number): number {
    if (!measureCtx || text.length === 0) {
      return 0;
    }
    const cs = getComputedStyle(titleText);
    measureCtx.font = `${cs.fontWeight} ${px}px ${cs.fontFamily}`;
    // letter-spacing 0.04em (CSS) в measureText не входит — добавляем вручную.
    return measureCtx.measureText(text).width + 0.04 * px * text.length;
  }
  function fitTitle(): void {
    const text = titleText.textContent ?? "";
    const scale = window_.clientWidth / W;
    const base = Math.max(7, rects.titleText[3] * 0.62 * scale);
    const availW = (rects.titleText[2] / W) * window_.clientWidth;
    const availH = (rects.titleText[3] / H) * window_.clientHeight;
    const full = titleWidth(text, base);
    let px = base;
    if (full > availW && availW > 0) {
      // Две строки: по ширине места вдвое больше, по высоте — ровно две
      // межстрок (line-height 1.08). Шрифт ужимается до меньшего из
      // двух пределов (как в Windows — пропорционально ширине).
      const byWidth = (base * 2 * availW) / full;
      const byHeight = availH / 2.16;
      px = Math.max(4.5, Math.min(byWidth, byHeight));
    }
    titleText.style.fontSize = `${px.toFixed(1)}px`;
  }

  // Шпиндель держит пластинку, поэтому лежит поверх диска.
  const spindle = canvasSprite("vinyl_spindle");
  root.append(spindle);

  // База тонарма, открытая защёлка ПОД тонармом, сам тонарм, пластина под
  // ним и закрытая защёлка ПОВЕРХ тонарма: пока защёлка закрыта, она
  // накрывает руку у стойки; как только открывается, рука рисуется поверх.
  const mechanism = canvasSprite("vinyl_mechanism");
  // Защёлка тонарма: открыта, пока рука ушла с штатного места, защёлкнута
  // — в покое и на обесточенном приборе.
  const fixatorClosed = canvasSprite("vinyl_fixator_closed", undefined);
  const fixatorOpen = canvasSprite("vinyl_fixator_open");
  fixatorOpen.style.display = "none";
  const tonarm = canvasSprite("vinyl_tonarm", pivots.tonarm);
  const underTonarm = canvasSprite("vinyl_under_tonarm");
  root.append(
    mechanism,
    fixatorOpen,
    tonarm,
    underTonarm,
    fixatorClosed,
  );

  // Ручка строуба (pitch): крутится вокруг своего центра; блик поверх и не
  // вращается.
  const strobe = canvasSprite("vinyl_strobe_knob", pivots.strobe);
  const strobeGlint = canvasSprite("vinyl_strobe_knob_glint");
  root.append(strobe, strobeGlint);

  // Бегунок громкости едет по шкале VOLUME от текущего уровня.
  const thumbBox = document.createElement("div");
  thumbBox.className = "sprite vinyl-thumb-box";
  const thumbImage = new Image();
  thumbImage.src = spriteGeometry("vinyl_volume_thumb").src;
  thumbImage.alt = "";
  thumbImage.draggable = false;
  thumbImage.decoding = "async";
  thumbImage.className = "thumb-sprite";
  Object.assign(thumbImage.style, innerPlacement(spriteGeometry("vinyl_volume_thumb"), rects.volumeThumb));
  thumbBox.append(thumbImage);
  root.append(thumbBox);

  // ── Кнопки и лампочки подсветки ─────────────────────────────────────────
  const buttons: VinylButtonRef[] = [];
  // Состояние для ламп: обновляется в `update` и читается при нажатии.
  const lampState: VinylState = {
    powerOn: false,
    playing: false,
    hasTracks: false,
  };
  const refreshLampsNow = (): void => refreshLamps(buttons, lampState);
  for (const spec of vinylLayout.buttons) {
    // «Лампочка» подсветки лежит ПОД кнопкой: свечение видно через отверстие
    // в её центре (BACKLIGHT_SIZE по центру rect кнопки).
    const lamp = new Image();
    lamp.src = spriteGeometry("backlighting_on").src;
    lamp.alt = "";
    lamp.draggable = false;
    lamp.decoding = "async";
    lamp.className = "sprite vinyl-lamp";
    const lampBox: Rect = [
      spec.rect[0] + (spec.rect[2] - vinylLayout.backlightSize) * 0.5,
      spec.rect[1] + (spec.rect[3] - vinylLayout.backlightSize) * 0.5,
      vinylLayout.backlightSize,
      vinylLayout.backlightSize,
    ];
    lamp.style.left = pxX(lampBox[0]);
    lamp.style.top = pxY(lampBox[1]);
    lamp.style.width = pxX(lampBox[2]);
    lamp.style.height = pxY(lampBox[3]);
    lamp.style.display = "none";
    root.append(lamp);

    const element = document.createElement("button");
    element.type = "button";
    element.className = "hit button vinyl-button";
    element.dataset.action = spec.action;
    element.setAttribute("aria-label", spec.label);
    element.style.left = pxX(spec.rect[0]);
    element.style.top = pxY(spec.rect[1]);
    element.style.width = pxX(spec.rect[2]);
    // Высота — через pxY (доля от ВЫСОТЫ полотна). pxX делил бы на ширину
    // (2338 вместо 1940), и кнопки выходили сплюснутыми — не как в PSD.
    element.style.height = pxY(spec.rect[3]);
    // Слои всех состояний сразу: hover у винила совпадает с normal, поэтому
    // обычно получается два слоя.
    const images: Record<string, HTMLImageElement> = {};
    for (const name of [spec.normal, spec.pressed]) {
      if (images[name]) {
        continue;
      }
      const geometry = spriteGeometry(name);
      const image = new Image();
      image.alt = "";
      image.draggable = false;
      image.decoding = "async";
      image.className = "button-sprite";
      image.src = geometry.src;
      Object.assign(image.style, innerPlacement(geometry, spec.rect));
      image.style.display = name === spec.normal ? "" : "none";
      element.append(image);
      images[name] = image;
    }
    root.append(element);

    const ref: VinylButtonRef = { spec, element, images, lamp, held: false };
    buttons.push(ref);
    attachVinylButton(ref, callbacks, refreshLampsNow);
  }

  // ── Зоны захвата регуляторов ────────────────────────────────────────────
  const strobeZone = hitZone(rects.strobeKnob, "Темп (строуб)");
  root.append(strobeZone);
  attachPitch(strobeZone, root, callbacks);

  const volumeZone = hitZone(rects.volumeZone, "Громкость");
  root.append(volumeZone);
  attachVolume(volumeZone, root, callbacks);

  // ── Скретч «винила» («диджейский» режим) ─────────────────────────────
  // Зона накрывает весь прямоугольник кольца бороздок, но жест берётся
  // только внутри самого кольца (`vinylScratchHit`): этикетка и пространство
  // за пластинкой жесту не мешают. Радиусы и ось — те же, что в Windows
  // (`VINYL_SCRATCH_R_*`, `pivots.disk`).
  const scratchZone = document.createElement("div");
  scratchZone.className = "hit vinyl-zone";
  // Свайп окон и панорама здесь не начинаются: пластинка в руке.
  scratchZone.dataset.noswipe = "1";
  scratchZone.setAttribute("role", "slider");
  scratchZone.setAttribute("aria-label", "Скретч (пластинка)");
  const scratchRect: Rect = [
    pivots.disk[0] - VINYL_SCRATCH_R_OUTER,
    pivots.disk[1] - VINYL_SCRATCH_R_OUTER,
    VINYL_SCRATCH_R_OUTER * 2,
    VINYL_SCRATCH_R_OUTER * 2,
  ];
  scratchZone.style.left = pxX(scratchRect[0]);
  scratchZone.style.top = pxY(scratchRect[1]);
  scratchZone.style.width = pxX(scratchRect[2]);
  scratchZone.style.height = pxY(scratchRect[3]);
  root.append(scratchZone);
  attachScratch(scratchZone, root, callbacks);

  // ── Ссылки и обновления ─────────────────────────────────────────────────
  const refs: VinylRefs = {
    root,
    window: window_,
    buttons,
    setTitle(text: string): void {
      titleText.textContent = text;
      fitTitle();
    },
    update(state: VinylState): void {
      Object.assign(lampState, state);
      speedOn.style.display = state.powerOn ? "" : "none";
      speedOff.style.display = state.powerOn ? "none" : "";
      const taped = state.hasTracks ? "" : "none";
      for (const element of diskGroup) {
        element.style.display = taped;
      }
      refreshLampsNow();
    },
    paint(mechanics: VinylMechanics): void {
      const angle = `rotate(${mechanics.angle}rad)`;
      platter.style.transform = angle;
      disk.style.transform = angle;
      titlePlate.style.transform = angle;
      titleText.style.transform = angle;
      tonarm.style.transform = `rotate(${mechanics.armAngle}rad)`;
      strobe.style.transform = `rotate(${vinylPitchAngle(mechanics.pitchLevel)}rad)`;
      // Защёлка открыта с начала хода тонарма и до его возврата на место.
      fixatorOpen.style.display = mechanics.fixatorOpen ? "" : "none";
      fixatorClosed.style.display = mechanics.fixatorOpen ? "none" : "";
    },
    setVolume(volume: number): void {
      const rect = vinylVolumeThumbRect(volume);
      thumbBox.style.left = pxX(rect[0]);
      thumbBox.style.top = pxY(rect[1]);
      thumbBox.style.width = pxX(rect[2]);
      thumbBox.style.height = pxY(rect[3]);
      Object.assign(
        thumbImage.style,
        innerPlacement(spriteGeometry("vinyl_volume_thumb"), rect),
      );
    },
    resize(): void {
      // Надпись на этикетке масштабируется с окном и подгоняется под
      // площадку: целиком, в одну или две строки.
      fitTitle();
    },
  };

  refs.setVolume(1);
  refs.resize();
  refs.update(lampState);
  return refs;
}

/** Лампочки подсветки: правило `button_lit` из Windows-версии (см.
 * `vinylButtonLit`). На выключенном приборе индикация обесточена, поэтому
 * раньше всех гаснет лампа PLAY, а кнопка питания светится только под пальцем. */
function refreshLamps(
  buttons: VinylButtonRef[],
  state: VinylState,
): void {
  for (const button of buttons) {
    const lit = vinylButtonLit(button.spec.action, state, button.held);
    button.lamp.style.display = lit ? "" : "none";
  }
}

function attachVinylButton(
  ref: VinylButtonRef,
  callbacks: VinylCallbacks,
  refreshLamps: () => void,
): void {
  // Удержание NEXT/PREV (`HoldRepeat` в wp-app): короткое нажатие — соседний
  // трек на отпускании, удержание дольше HOLD_DELAY — перемотка, пока палец
  // на кнопке. Автоповтор идёт не здесь, а часами приложения (tickRewind):
  // так перемотка не зависит от частоты таймеров и не рвёт звук на iOS.
  let holdTimer = 0;
  let holding = false;
  const seekAction = (): "prev" | "next" | null => {
    const action = ref.spec.action;
    return action === "prev" || action === "next" ? action : null;
  };
  const clearHold = (): void => {
    if (holdTimer !== 0) {
      window.clearTimeout(holdTimer);
      holdTimer = 0;
    }
  };
  /** Отпускание без действия: конец перемотки, если она шла. */
  const release = (): void => {
    if (!ref.held) {
      return;
    }
    ref.held = false;
    ref.element.classList.remove("held");
    setButtonLayer(ref, ref.spec.normal);
    clearHold();
    if (holding) {
      holding = false;
      callbacks.onSeekHold(seekAction() ?? "next", false);
    }
    refreshLamps();
  };
  const down = (event: PointerEvent) => {
    event.preventDefault();
    if (ref.held) {
      return;
    }
    ref.held = true;
    ref.element.setPointerCapture(event.pointerId);
    ref.element.classList.add("held");
    setButtonLayer(ref, ref.spec.pressed);
    // Щелчок кнопки — сразу на нажатии, как в Windows (pointerdown).
    callbacks.onButtonSound();
    // Лампа нажатой кнопки горит сразу, не дожидаясь обновления состояния.
    refreshLamps();
    const seek = seekAction();
    if (seek) {
      holdTimer = window.setTimeout(() => {
        holdTimer = 0;
        holding = true;
        callbacks.onSeekHold(seek, true);
      }, VINYL_HOLD_DELAY_MS);
      return;
    }
    callbacks.onAction(ref.spec.action as VinylAction);
  };
  const up = (event: PointerEvent) => {
    if (!ref.held) {
      return;
    }
    const seek = seekAction();
    const wasHolding = holding;
    release();
    if (ref.element.hasPointerCapture(event.pointerId)) {
      ref.element.releasePointerCapture(event.pointerId);
    }
    // Клик считается только на настоящем отпускании: отмена жеста и уход
    // пальца с кнопки трек не переключают. Если шла перемотка, клика нет —
    // как `repeated` в event.rs.
    if (seek && !wasHolding && event.type === "pointerup") {
      callbacks.onAction(seek);
    }
  };
  const leave = (): void => release();
  ref.element.addEventListener("pointerdown", down);
  ref.element.addEventListener("pointerup", up);
  ref.element.addEventListener("pointercancel", up);
  ref.element.addEventListener("pointerleave", leave);
  ref.element.addEventListener("contextmenu", (event) =>
    event.preventDefault(),
  );
}

function setButtonLayer(ref: VinylButtonRef, name: string): void {
  for (const [spriteName, image] of Object.entries(ref.images)) {
    image.style.display = spriteName === name ? "" : "none";
  }
}

/** Ручка строуба: вертикальное перетаскивание, уровень 0..1 от точки
 * захвата (как регуляторы «Ноты», но отсчёт от граббера). */
function attachPitch(
  zone: HTMLDivElement,
  root: HTMLDivElement,
  callbacks: VinylCallbacks,
): void {
  let dragging = false;
  let startY = 0;
  let startLevel = 0.5;
  // Design-единиц на пиксель экрана: считается по трансформированному корню
  // (его `getBoundingClientRect` включает щипок-зум), поэтому при увеличении
  // деки ручка не начинает «улетать» от пальца.
  let designPerPixel = 1;

  zone.addEventListener("pointerdown", (event) => {
    event.preventDefault();
    zone.setPointerCapture(event.pointerId);
    dragging = true;
    zone.classList.add("dragging");
    startY = event.clientY;
    designPerPixel = W / Math.max(1, root.getBoundingClientRect().width);
    // Отсчёт от текущего положения ручки (её хранит приложение).
    startLevel = callbacks.getPitchLevel();
  });

  zone.addEventListener("pointermove", (event) => {
    if (!dragging) {
      return;
    }
    const dyDesign = (startY - event.clientY) * designPerPixel * PITCH_TOUCH_GAIN;
    callbacks.onPitch(vinylPitchDragLevel(startLevel, dyDesign), true);
  });

  const finish = (event: PointerEvent) => {
    if (!dragging) {
      return;
    }
    dragging = false;
    zone.classList.remove("dragging");
    if (zone.hasPointerCapture(event.pointerId)) {
      zone.releasePointerCapture(event.pointerId);
    }
    callbacks.onPitch(callbacks.getPitchLevel(), false);
  };
  zone.addEventListener("pointerup", finish);
  zone.addEventListener("pointercancel", finish);
  zone.addEventListener("contextmenu", (event) => event.preventDefault());
}

/** Пластинка в руке («диджейский» скретч): палец берёт кольцо бороздок, и
 * угол руки вокруг оси ведёт диск и позицию звука (в звук их переводит
 * приложение — как `move_vinyl_scratch` в wp-app). Зона накрывает весь
 * прямоугольник кольца, но жест берётся только внутри него: касания этикетки
 * и пространства за пластинкой зона игнорирует. */
function attachScratch(
  zone: HTMLDivElement,
  root: HTMLDivElement,
  callbacks: VinylCallbacks,
): void {
  let holding = false;
  // Точка в design-единицах полотна: верх левого угла и масштаб снимаются с
  // трансформированного корня на каждом движении (как у громкости, но с
  // пересчётом): щипок-зум может поменяться посреди жеста, и жест должен
  // оставаться привязанным к пальцу.
  const designPoint = (event: PointerEvent): [number, number] => {
    const rect = root.getBoundingClientRect();
    const scale = Math.max(1, rect.width) / W;
    return [
      (event.clientX - rect.left) / scale,
      (event.clientY - rect.top) / scale,
    ];
  };

  zone.addEventListener("pointerdown", (event) => {
    event.preventDefault();
    // Жест принадлежит зоне: карусель окон и кнопки за ней не реагируют.
    event.stopPropagation();
    if (holding) {
      return;
    }
    const point = designPoint(event);
    if (!vinylScratchHit(point, vinylLayout.pivots.disk)) {
      // Этикетка или пространство за пластинкой: пластинку не хватаем.
      return;
    }
    if (
      !callbacks.onScratchBegin(
        vinylScratchAngle(point, vinylLayout.pivots.disk),
      )
    ) {
      // Предусловия захвата не выполнены (питание, диск, тонарм) — жест
      // остаётся у зоны, но скретча не начинается.
      return;
    }
    holding = true;
    zone.setPointerCapture(event.pointerId);
    zone.classList.add("dragging");
  });

  zone.addEventListener("pointermove", (event) => {
    if (!holding) {
      return;
    }
    callbacks.onScratchMove(
      vinylScratchAngle(designPoint(event), vinylLayout.pivots.disk),
    );
  });

  const finish = (event: PointerEvent) => {
    if (!holding) {
      return;
    }
    holding = false;
    zone.classList.remove("dragging");
    if (zone.hasPointerCapture(event.pointerId)) {
      zone.releasePointerCapture(event.pointerId);
    }
    callbacks.onScratchEnd();
  };
  zone.addEventListener("pointerup", finish);
  zone.addEventListener("pointercancel", finish);
  zone.addEventListener("contextmenu", (event) => event.preventDefault());
}

/** Шкала громкости: уровень привязан к Y касания абсолютно (как
 * `vinyl_volume_to` в Windows-версии). */
function attachVolume(
  zone: HTMLDivElement,
  root: HTMLDivElement,
  callbacks: VinylCallbacks,
): void {
  let dragging = false;
  // Верх и масштаб полотна в координатах экрана: снимаются в момент захвата
  // с трансформированного корня, поэтому абсолютная привязка к Y работает и
  // на увеличенной щипком деке (иначе бегунок прыгал бы мимо пальца).
  let top = 0;
  let scale = 1;

  zone.addEventListener("pointerdown", (event) => {
    event.preventDefault();
    zone.setPointerCapture(event.pointerId);
    dragging = true;
    zone.classList.add("dragging");
    const rect = root.getBoundingClientRect();
    top = rect.top;
    scale = Math.max(1, rect.width) / W;
    move(event.clientY);
  });

  const move = (clientY: number) => {
    if (!dragging) {
      return;
    }
    const yDesign = (clientY - top) / scale;
    callbacks.onVolume(vinylVolumeLevel(yDesign), true);
  };

  zone.addEventListener("pointermove", (event) => move(event.clientY));

  const finish = (event: PointerEvent) => {
    if (!dragging) {
      return;
    }
    dragging = false;
    zone.classList.remove("dragging");
    if (zone.hasPointerCapture(event.pointerId)) {
      zone.releasePointerCapture(event.pointerId);
    }
    const yDesign = (event.clientY - top) / scale;
    callbacks.onVolume(vinylVolumeLevel(yDesign), false);
  };
  zone.addEventListener("pointerup", finish);
  zone.addEventListener("pointercancel", finish);
  zone.addEventListener("contextmenu", (event) => event.preventDefault());
}

/** Все картинки окна «винил»: ждём их до показа, чтобы не мигало полотно. */
export function vinylImageSources(refs: VinylRefs): string[] {
  const sources = new Set<string>();
  for (const geometry of Object.values(vinylLayout.sprites)) {
    sources.add(new URL(geometry.src, document.baseURI).href);
  }
  for (const button of refs.buttons) {
    for (const image of Object.values(button.images)) {
      if (image.src) {
        sources.add(image.src);
      }
    }
    sources.add(button.lamp.src);
  }
  return [...sources];
}