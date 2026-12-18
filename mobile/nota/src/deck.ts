//! DOM-дека «Нота-203»: раскладка из `nota-layout.json`, нажатия и повороты.
//!
//! Никакой отрисовки на canvas: спрайты — обычные `<img>`, повороты — CSS
//! transform. Это даёт 120 Гц на ProMotion без ручной синхронизации: браузер
//! сам композитит слои на GPU.

import layoutJson from "./generated/nota-layout.json";
import { NOTA_KNOB_DRAG_SPAN, type NotaAction } from "./nota";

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
  hover: string;
  pressed: string;
  action: string;
}

interface KnobSpec {
  rect: [number, number, number, number];
  /** Положение слоя блика света на диске (design-единицы): рисуется
   * поверх ручки и не вращается вместе с ней. */
  glare: [number, number, number, number];
  sprite: string;
  target: { kind: string; channel?: number };
}

interface CounterStrip {
  sprite: string;
  rect: [number, number, number, number];
  place: number;
}

interface Layout {
  design: [number, number];
  sweeps: { knob: number; vu: number };
  sprites: Record<string, SpriteGeometry>;
  buttons: ButtonSpec[];
  knobs: KnobSpec[];
  counter: {
    frame: [number, number, number, number];
    strips: CounterStrip[];
    loop: number;
    digitY: number[];
  };
  reels: {
    left: { pivot: [number, number] };
    right: { pivot: [number, number] };
    speed19: number;
    speed9: number;
    windFactor: number;
  };
  spoolAxis: {
    left: { pivot: [number, number] };
    right: { pivot: [number, number] };
  };
  needles: {
    left: { pivot: [number, number] };
    right: { pivot: [number, number] };
  };
  logo: [number, number, number, number];
}

export const layout = layoutJson as unknown as Layout;
export const DESIGN: [number, number] = layout.design;

export interface ButtonRef {
  spec: ButtonSpec;
  element: HTMLButtonElement;
  /** Слои как в PSD: все состояния кнопки (normal/hover/pressed) созданы
   * заранее, переключается только видимость. Подмена `src` не делается:
   * WebKit лениво декодирует битмап, и пока оно не декодировано, в новой
   * коробке показывается старая картинка — клавиши «плясали». */
  images: Record<string, HTMLImageElement>;
}

export interface KnobRef {
  spec: KnobSpec;
  element: HTMLDivElement;
  image: HTMLImageElement;
}

export interface DeckRefs {
  root: HTMLDivElement;
  background: HTMLImageElement;
  /** Панели питания: nota_on_effect / _mechanism / nota_on_mechanism —
   * переключается видимость, как слои PSD. */
  panels: Record<string, HTMLImageElement>;
  light: HTMLImageElement;
  vuDialLeft: HTMLImageElement;
  vuDialRight: HTMLImageElement;
  needleLeft: HTMLImageElement;
  needleRight: HTMLImageElement;
  mechanismLeft: HTMLImageElement;
  mechanismRight: HTMLImageElement;
  reelLeft: HTMLImageElement;
  reelRight: HTMLImageElement;
  spoolLeft: HTMLImageElement;
  spoolRight: HTMLImageElement;
  spoolAxisLeft: HTMLImageElement;
  spoolAxisRight: HTMLImageElement;
  tapeLeft: HTMLImageElement;
  tapeRight: HTMLImageElement;
  counterFrame: HTMLImageElement;
  counterStrips: { image: HTMLImageElement; place: number; shift: number }[];
  knobs: KnobRef[];
  buttons: ButtonRef[];
  logo: HTMLButtonElement;
}

export interface DeckCallbacks {
  onAction: (action: NotaAction) => void;
  onKnob: (index: number, level: number, live: boolean) => void;
  onLogo: () => void;
}

const W = DESIGN[0];
const H = DESIGN[1];

/** Подписи для VoiceOver: у спрайтовых клавиш нет видимого текста. */
const ACTION_LABELS: Record<string, string> = {
  record: "Запись",
  prev: "Перемотка назад",
  play: "Воспроизведение",
  next: "Перемотка вперёд",
  pause: "Пауза",
  speed9: "Скорость 9,53",
  speed19: "Скорость 19,05",
  noise: "СШП",
  stop: "Стоп",
  power: "Сеть",
  counterReset: "Сброс счётчика",
  "key:oneFour": "Клавиша 1:4",
  "key:threeTwo": "Клавиша 3:2",
  "key:zeroZero": "Клавиша 0:0",
  "key:one": "Клавиша 1",
  "key:two": "Клавиша 2",
  "key:three": "Клавиша 3",
  "key:four": "Клавиша 4",
};

function pxX(value: number): string {
  return `${(value / W) * 100}%`;
}

function pxY(value: number): string {
  return `${(value / H) * 100}%`;
}

function spriteImage(
  name: string,
  pivot?: [number, number],
  className = "sprite",
): HTMLImageElement {
  const geometry = layout.sprites[name];
  if (!geometry) {
    throw new Error(`в раскладке нет спрайта ${name}`);
  }
  const image = new Image();
  image.src = geometry.src;
  image.alt = "";
  image.draggable = false;
  image.decoding = "async";
  image.className = className;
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

/** Блик света на диске регулятора: спрайт на полотне окна, смещённый от
 * слоя ручки на прозрачное поле PNG. Поворот к нему не применяется —
 * отражение зависит только от положения корпуса. */
function glareSprite(spec: KnobSpec): HTMLImageElement {
  const geometry = layout.sprites["nota_reg_glare"];
  if (!geometry) {
    throw new Error("в раскладке нет спрайта nota_reg_glare");
  }
  const image = new Image();
  image.src = geometry.src;
  image.alt = "";
  image.draggable = false;
  image.decoding = "async";
  image.className = "sprite";
  image.style.left = pxX(spec.glare[0] + geometry.x);
  image.style.top = pxY(spec.glare[1] + geometry.y);
  image.style.width = pxX(geometry.w);
  image.style.height = pxY(geometry.h);
  return image;
}

function hitArea(
  rect: [number, number, number, number],
): HTMLDivElement {
  const element = document.createElement("div");
  element.className = "hit";
  element.style.left = pxX(rect[0]);
  element.style.top = pxY(rect[1]);
  element.style.width = pxX(rect[2]);
  element.style.height = pxY(rect[3]);
  return element;
}

/**
 * Доля спрайта внутри полотна слоя (для вложенных картинок кнопок/ручек).
 *
 * `geometry.x/y` — прозрачное поле PNG до alpha-bbox, а `rect` — полотно слоя
 * в design-единицах. Поэтому левый верхний угол видимой части — это
 * `rect + geometry.x`, а не `geometry.x` само по себе.
 */
function innerPlacement(
  geometry: SpriteGeometry,
  rect: [number, number, number, number],
): { left: string; top: string; width: string; height: string } {
  return {
    left: `${(geometry.x / rect[2]) * 100}%`,
    top: `${(geometry.y / rect[3]) * 100}%`,
    width: `${(geometry.w / rect[2]) * 100}%`,
    height: `${(geometry.h / rect[3]) * 100}%`,
  };
}

export function buildDeck(
  container: HTMLElement,
  callbacks: DeckCallbacks,
): DeckRefs {
  const root = document.createElement("div");
  root.className = "deck-inner";
  container.append(root);

  // Счётчик лежит ПОД фоном: в полотне прорезано окно, и фон сам обрезает
  // длинные ленты по кромке (как `underlay_draws` в wp-ui).
  const counterFrame = spriteImage("nota_counter_frame");
  root.append(counterFrame);
  const counterStrips: DeckRefs["counterStrips"] = [];
  for (const strip of layout.counter.strips) {
    for (const shift of [0, layout.counter.loop]) {
      const image = spriteImage(strip.sprite);
      image.dataset.place = String(strip.place);
      root.append(image);
      counterStrips.push({ image, place: strip.place, shift });
    }
  }

  const background = spriteImage("nota_background");
  root.append(background);

  const tapeLeft = spriteImage("nota_tape_left");
  const tapeRight = spriteImage("nota_tape_right");
  root.append(tapeLeft, tapeRight);

  const reelLeft = spriteImage("nota_reel_left", layout.reels.left.pivot);
  const reelRight = spriteImage("nota_reel_right", layout.reels.right.pivot);
  root.append(reelLeft, reelRight);

  const spoolLeft = spriteImage("nota_spool_left");
  const spoolRight = spriteImage("nota_spool_right");
  root.append(spoolLeft, spoolRight);

  const spoolAxisLeft = spriteImage(
    "nota_spool_axis_left",
    layout.spoolAxis.left.pivot,
  );
  const spoolAxisRight = spriteImage(
    "nota_spool_axis_right",
    layout.spoolAxis.right.pivot,
  );
  root.append(spoolAxisLeft, spoolAxisRight);

  const panelLayers = [
    "nota_on_effect",
    "nota_on_effect_mechanism",
    "nota_on_mechanism",
  ];
  const panels: Record<string, HTMLImageElement> = {};
  for (const name of panelLayers) {
    const image = spriteImage(name);
    image.style.display = "none";
    root.append(image);
    panels[name] = image;
  }

  const light = spriteImage("nota_light_on");
  root.append(light);

  const vuDialLeft = spriteImage("nota_vu_dial_left");
  const vuDialRight = spriteImage("nota_vu_dial_right");
  root.append(vuDialLeft, vuDialRight);

  const needleLeft = spriteImage("nota_needle_left", layout.needles.left.pivot);
  const needleRight = spriteImage(
    "nota_needle_right",
    layout.needles.right.pivot,
  );
  root.append(needleLeft, needleRight);

  const mechanismLeft = spriteImage("nota_mechanism_left");
  const mechanismRight = spriteImage("nota_mechanism_right");
  root.append(mechanismLeft, mechanismRight);

  const knobs: KnobRef[] = [];
  for (const [index, spec] of layout.knobs.entries()) {
    const element = hitArea(spec.rect);
    element.classList.add("knob");
    // Ось ручки — центр её полотна, а не окна: картинка потом встаёт внутрь
    // зоны через `innerPlacement`, и `transform-origin` считается в её
    // собственных координатах (alpha-bbox + прозрачное поле слоя).
    const image = spriteImage(
      spec.sprite,
      [spec.rect[2] / 2, spec.rect[3] / 2],
      "knob-sprite",
    );
    const geometry = layout.sprites[spec.sprite];
    Object.assign(image.style, innerPlacement(geometry, spec.rect));
    element.append(image);
    root.append(element);
    // Блик лежит поверх ручки отдельным слоем в том же потоке: он не
    // вращается (поворот навешен только на `image` внутри зоны ручки).
    root.append(glareSprite(spec));
    knobs.push({ spec, element, image });
    attachKnob(element, index, callbacks);
  }

  const buttons: ButtonRef[] = [];
  for (const spec of layout.buttons) {
    const element = document.createElement("button");
    element.type = "button";
    element.className = "hit button";
    element.dataset.action = spec.action;
    element.setAttribute("aria-label", ACTION_LABELS[spec.action] ?? spec.action);
    element.style.left = pxX(spec.rect[0]);
    element.style.top = pxY(spec.rect[1]);
    element.style.width = pxX(spec.rect[2]);
    element.style.height = pxY(spec.rect[3]);
    // Слои всех состояний сразу, каждый в своём bbox на холсте-слоте
    // (content_quad в wp-ui). hover и pressed совпадают во всех спецификациях,
    // поэтому обычно получается два слоя.
    const images: Record<string, HTMLImageElement> = {};
    for (const name of [spec.normal, spec.hover, spec.pressed]) {
      if (images[name]) {
        continue;
      }
      const geometry = layout.sprites[name];
      if (!geometry) {
        throw new Error(`в раскладке нет спрайта ${name}`);
      }
      const image = new Image();
      image.alt = "";
      image.draggable = false;
      image.className = "button-sprite";
      image.src = geometry.src;
      Object.assign(image.style, innerPlacement(geometry, spec.rect));
      image.style.display = name === spec.normal ? "" : "none";
      element.append(image);
      images[name] = image;
    }
    root.append(element);
    buttons.push({ spec, element, images });
    attachButton(element, spec.action as NotaAction, callbacks);
  }

  const logo = document.createElement("button");
  logo.type = "button";
  logo.className = "hit logo";
  logo.setAttribute("aria-label", "Лента и плейлист");
  logo.style.left = pxX(layout.logo[0]);
  logo.style.top = pxY(layout.logo[1]);
  logo.style.width = pxX(layout.logo[2]);
  logo.style.height = pxY(layout.logo[3]);
  logo.addEventListener("click", (event) => {
    event.preventDefault();
    callbacks.onLogo();
  });
  root.append(logo);

  return {
    root,
    background,
    panels,
    light,
    vuDialLeft,
    vuDialRight,
    needleLeft,
    needleRight,
    mechanismLeft,
    mechanismRight,
    reelLeft,
    reelRight,
    spoolLeft,
    spoolRight,
    spoolAxisLeft,
    spoolAxisRight,
    tapeLeft,
    tapeRight,
    counterFrame,
    counterStrips,
    knobs,
    buttons,
    logo,
  };
}

/** Все картинки деки: ждём их до показа, чтобы не мигало полотно. */
export function deckImageSources(refs: DeckRefs): string[] {
  const sources = new Set<string>();
  const collect = (image: HTMLImageElement) => {
    if (image.src) {
      sources.add(image.src);
    }
  };
  // Включая кнопки: их `src` подставляется только после первого обновления
  // защёлок, а прелоад идёт раньше. Проще прогреть весь манифест — 64 спрайта
  // весят меньше мегабайта и все нужны деке.
  for (const geometry of Object.values(layout.sprites)) {
    sources.add(new URL(geometry.src, document.baseURI).href);
  }
  collect(refs.background);
  collect(refs.light);
  for (const image of [
    refs.vuDialLeft,
    refs.vuDialRight,
    refs.needleLeft,
    refs.needleRight,
    refs.mechanismLeft,
    refs.mechanismRight,
    refs.reelLeft,
    refs.reelRight,
    refs.spoolLeft,
    refs.spoolRight,
    refs.spoolAxisLeft,
    refs.spoolAxisRight,
    refs.tapeLeft,
    refs.tapeRight,
    refs.counterFrame,
  ]) {
    collect(image);
  }
  for (const strip of refs.counterStrips) {
    collect(strip.image);
  }
  for (const knob of refs.knobs) {
    collect(knob.image);
  }
  return [...sources];
}

const KNOB_TOUCH_GAIN = 0.35;

function attachKnob(
  element: HTMLDivElement,
  index: number,
  callbacks: DeckCallbacks,
): void {
  let startY = 0;
  let startLevel = 0;
  let dragging = false;

  // Ручка тянется вертикально сама, и свайп окна, и панорама увеличенной
  // деки с неё не начинаются: `data-noswipe` читают windows.ts и pinch.ts.
  element.dataset.noswipe = "1";

  element.addEventListener("pointerdown", (event) => {
    event.preventDefault();
    element.setPointerCapture(event.pointerId);
    dragging = true;
    element.classList.add("dragging");
    startY = event.clientY;
    startLevel = Number(element.dataset.level ?? "1");
  });

  element.addEventListener("pointermove", (event) => {
    if (!dragging) {
      return;
    }
    const deckWidth = element.parentElement?.getBoundingClientRect().width ?? 1;
    const designPerPixel = DESIGN[0] / Math.max(1, deckWidth);
    const dyDesign =
      (startY - event.clientY) * designPerPixel * KNOB_TOUCH_GAIN;
    const level = startLevel + dyDesign / NOTA_KNOB_DRAG_SPAN;
    callbacks.onKnob(index, level, true);
  });

  const finish = (event: PointerEvent) => {
    if (!dragging) {
      return;
    }
    dragging = false;
    element.classList.remove("dragging");
    if (element.hasPointerCapture(event.pointerId)) {
      element.releasePointerCapture(event.pointerId);
    }
    callbacks.onKnob(
      index,
      Number(element.dataset.level ?? "1"),
      false,
    );
  };
  element.addEventListener("pointerup", finish);
  element.addEventListener("pointercancel", finish);
}

function attachButton(
  element: HTMLButtonElement,
  action: NotaAction,
  callbacks: DeckCallbacks,
): void {
  let held = false;
  const down = (event: PointerEvent) => {
    event.preventDefault();
    if (held) {
      return;
    }
    held = true;
    element.setPointerCapture(event.pointerId);
    element.classList.add("held");
    callbacks.onAction(action);
  };
  const up = (event: PointerEvent) => {
    held = false;
    element.classList.remove("held");
    if (element.hasPointerCapture(event.pointerId)) {
      element.releasePointerCapture(event.pointerId);
    }
  };
  element.addEventListener("pointerdown", down);
  element.addEventListener("pointerup", up);
  element.addEventListener("pointercancel", up);
  element.addEventListener("pointerleave", () => {
    if (held) {
      held = false;
      element.classList.remove("held");
    }
  });
  element.addEventListener("contextmenu", (event) => event.preventDefault());
}
