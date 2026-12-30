//! Зум и панорама деки: два пальца — масштаб, один — сдвиг.
//!
//! В Safari щипок масштабирует саму страницу, но приложение, установленное
//! на экран Домой, запускается в standalone-WKWebView — системный щипок там
//! недоступен. Поэтому жест считаем сами: расстояние между пальцами задаёт
//! масштаб, движение их середины — сдвиг, а `#deck` получает
//! `translate(...) scale(...)`. Один палец на увеличенной деке ведёт
//! панораму — в обеих ориентациях, размеры окна читаются на каждом шаге.
//! Страница при этом не зумится: `touch-action` у деки и органов управления
//! выставлен в `none`, у `#app` — `pan-x pan-y`.

export interface Point {
  x: number;
  y: number;
}

export interface ZoomState {
  scale: number;
  x: number;
  y: number;
}

export const ZOOM_MIN = 1;
export const ZOOM_MAX = 4;

function clamp(value: number, min: number, max: number): number {
  return Math.min(max, Math.max(min, value));
}

function touchPoint(touch: Touch): Point {
  // `Touch.x/y` в Safari относительны самой цели, поэтому берём клиентские.
  return { x: touch.clientX, y: touch.clientY };
}

function midpoint(a: Point, b: Point): Point {
  return { x: (a.x + b.x) / 2, y: (a.y + b.y) / 2 };
}

function distance(a: Point, b: Point): number {
  return Math.hypot(a.x - b.x, a.y - b.y);
}

/**
 * Новое состояние зума: точка деки под серединой пальцев остаётся под ней же.
 *
 * `origin` — левый верхний угол недеки в координатах окна (без transform),
 * `start` — состояние на начало жеста, `ratio` — во сколько раз изменилось
 * расстояние между пальцами.
 */
export function pinchState(
  start: ZoomState,
  origin: Point,
  startMid: Point,
  mid: Point,
  ratio: number,
  min = ZOOM_MIN,
  max = ZOOM_MAX,
): ZoomState {
  const scale = clamp(start.scale * ratio, min, max);
  // Координаты деки под стартовой серединой пальцев.
  const worldX = (startMid.x - origin.x - start.x) / start.scale;
  const worldY = (startMid.y - origin.y - start.y) / start.scale;
  return {
    scale,
    x: mid.x - origin.x - worldX * scale,
    y: mid.y - origin.y - worldY * scale,
  };
}

/**
 * Не даёт утащить деку за пределы экрана.
 *
 * Одно правило на любой масштаб: дека либо целиком лежит в окне (она меньше
 * окна), либо закрывает его без пустоты по краям (она больше окна). Границы
 * `-origin` и `viewport - origin - size` одни и те же, а при размере ровно
 * в окно совпадают — поэтому поза непрерывна по масштабу и при пересечении
 * порога дека не прыгает. Заодно на масштабе 1:1 нулевая поза попадает
 * в допуск, и transform не пишется вовсе.
 */
export function clampZoomToViewport(
  state: ZoomState,
  origin: Point,
  size: { width: number; height: number },
  viewport: { width: number; height: number },
): ZoomState {
  return {
    scale: state.scale,
    x: clampAxis(state.x, origin.x, size.width * state.scale, viewport.width),
    y: clampAxis(state.y, origin.y, size.height * state.scale, viewport.height),
  };
}

function clampAxis(
  value: number,
  origin: number,
  size: number,
  viewport: number,
): number {
  // Левая граница деки: origin + x; её край не должен уходить за окно.
  const near = -origin;
  const far = viewport - origin - size;
  // `+ 0` снимает «минус ноль»: при `origin === 0` граница `-origin` даёт
  // `-0`, и `Math.max(-0, x)` возвращает `-0` вместо `0`.
  return clamp(value, Math.min(near, far), Math.max(near, far)) + 0;
}

/**
 * Пределы панорамы одним пальцем.
 *
 * Внутри допуска дека ведёт себя как раньше: если она меньше окна — лежит
 * в нём целиком, если больше — закрывает без пустоты. Но щипок теперь не
 * прижимает картинку к краям (иначе точка под пальцами уезжала и поза
 * дёргалась на пороге «дека стала выше окна»), поэтому после щипка дека
 * может оказаться за этим допуском. Из-за его границы панорама выпускает
 * только обратно, внутрь: первый же сдвиг пальцем не делает рывка к
 * старому допуску.
 */
export function clampPanToViewport(
  start: ZoomState,
  next: ZoomState,
  origin: Point,
  size: { width: number; height: number },
  viewport: { width: number; height: number },
): ZoomState {
  return {
    scale: next.scale,
    x: clampAxisFrom(
      start.x,
      next.x,
      origin.x,
      size.width * next.scale,
      viewport.width,
    ),
    y: clampAxisFrom(
      start.y,
      next.y,
      origin.y,
      size.height * next.scale,
      viewport.height,
    ),
  };
}

function clampAxisFrom(
  start: number,
  value: number,
  origin: number,
  size: number,
  viewport: number,
): number {
  const near = -origin;
  const far = viewport - origin - size;
  const low = Math.min(near, far);
  const high = Math.max(near, far);
  // Старт вне допуска (щипок оставил деку у края): не даём уйти ещё дальше,
  // но и не тянем назад — двигаться можно только в сторону допуска.
  const min = start < low ? start : low;
  const max = start > high ? start : high;
  return clamp(value, min, max) + 0;
}

export interface PinchZoom {
  readonly scale: number;
  reset(): void;
  destroy(): void;
}

export interface PinchZoomOptions {
  /** Жест можно временно выключить (например, когда открыто судоку). */
  enabled?: () => boolean;
  /** Касание относится к этому плееру. Нужен, когда на одном `host` живут
   * несколько независимых зон зума (основной и DJ-винил): каждый экземпляр
   * реагирует только на пальцы в своей зоне. */
  match?: (target: EventTarget | null) => boolean;
  /** Окно вошло в режим увеличения или вышло из него: приложение вешает на
   * своё окно класс `is-zoomed`, чтобы поверх соседнего плеера рисовалось
   * именно увеличенное окно. */
  onActive?: (active: boolean) => void;
}

/** Порог, с которого касание одним пальцем считается панорамой (px).
 * Короче — это нажатие: увеличенная дека не должна съедать клики по кнопкам. */
export const PAN_THRESHOLD = 4;

/** Сдвиг деки пальцем: `delta` — смещение пальца по экрану. */
export function panState(start: ZoomState, delta: Point): ZoomState {
  return { scale: start.scale, x: start.x + delta.x, y: start.y + delta.y };
}

/**
 * Жест в работе: либо два пальца (масштаб), либо один (панорама).
 *
 * Пара пальцев запоминается по `identifier`: `TouchList` перенумеровывается
 * при каждом касании, и «первые два» после поднятия одного пальца могли
 * оказаться совсем другими пальцами — поза прыгала.
 */
type Gesture =
  | {
      kind: "pinch";
      ids: [number, number];
      start: ZoomState;
      startMid: Point;
      distance: number;
    }
  | {
      kind: "pan";
      id: number;
      start: ZoomState;
      startPoint: Point;
      moved: boolean;
    };

function findTouch(touches: TouchList, id: number): Touch | null {
  for (let index = 0; index < touches.length; index += 1) {
    const touch = touches[index];
    if (touch.identifier === id) {
      return touch;
    }
  }
  return null;
}

/**
 * Размер окна для границ зума.
 *
 * `documentElement.clientHeight`, а не `window.innerHeight`: в альбомной
 * ориентации iOS отдаёт в `innerHeight` высоту вместе с областями под
 * панелями, и нижняя граница уезжала — панорама «прыгала» вниз.
 */
function viewportBox(): { width: number; height: number } {
  return {
    width: document.documentElement.clientWidth,
    height: document.documentElement.clientHeight,
  };
}

/**
 * Включает щипок и панораму на `host` и трансформирует `target`.
 *
 * Слушатели висят на `host`, а не на `target`: после увеличения дека
 * выходит за свою раскладку, и жест должен работать по всей видимой области.
 * Два пальца задают масштаб, один палец на увеличенной деке — панораму
 * (в обеих ориентациях: размеры окна читаются на каждом шаге).
 */
export function attachPinchZoom(
  host: HTMLElement,
  target: HTMLElement,
  options: PinchZoomOptions = {},
): PinchZoom {
  let state: ZoomState = { scale: 1, x: 0, y: 0 };
  let origin: Point = { x: 0, y: 0 };
  let size = { width: 0, height: 0 };
  let gesture: Gesture | null = null;
  /** Поза, реально записанная в style: rAF может отставать от state. */
  let applied: ZoomState = { scale: 1, x: 0, y: 0 };

  // Трансформ пишем не чаще кадра: на iPhone touchmove приходит быстрее,
  // и лишние записи в style вместе с пересчётом layout дают рывки.
  let frame = 0;
  let active = false;

  // Плавный возврат к 1:1 после отпускания пальцев у нижней границы зума.
  let settleFrame = 0;
  let settleStart = 0;
  let settleFrom: ZoomState = { scale: 1, x: 0, y: 0 };
  const SETTLE_MS = 170;

  const enabled = () => options.enabled?.() ?? true;
  const matches = (target: EventTarget | null): boolean =>
    options.match ? options.match(target) : true;
  /** Какие касания могут завести жест этого плеера: при щипке — оба пальца
   * в его зоне, при панораме — единственный палец в его зоне. */
  const touchesMatch = (touches: TouchList): boolean => {
    if (!options.match) {
      return true;
    }
    if (touches.length === 0) {
      return false;
    }
    const limit = touches.length >= 2 ? 2 : 1;
    for (let index = 0; index < limit; index += 1) {
      const touch = touches[index];
      if (!touch || !matches(touch.target)) {
        return false;
      }
    }
    return true;
  };

  const cancelSettle = (): void => {
    if (settleFrame) {
      cancelAnimationFrame(settleFrame);
      settleFrame = 0;
    }
  };

  const apply = (): void => {
    const transformed =
      state.scale > 1.0001 ||
      Math.abs(state.x) > 0.01 ||
      Math.abs(state.y) > 0.01;
    if (frame) {
      cancelAnimationFrame(frame);
      frame = 0;
    }
    applied = transformed ? { ...state } : { scale: 1, x: 0, y: 0 };
    target.style.transform = transformed
      ? `translate(${state.x}px, ${state.y}px) scale(${state.scale})`
      : "";
    if (transformed !== active) {
      active = transformed;
      host.classList.toggle("deck-zoomed", transformed);
      // Пока дека увеличена, страница не должна прокручиваться: панорамируем
      // её двумя пальцами, а не документом.
      document.documentElement.classList.toggle("deck-zoomed", transformed);
      options.onActive?.(transformed);
    }
  };

  const scheduleApply = (): void => {
    if (frame) {
      return;
    }
    frame = requestAnimationFrame(() => {
      frame = 0;
      apply();
    });
  };

  /** Досрочно применяет отложенный кадр, чтобы style совпал с state. */
  const flush = (): void => {
    if (frame) {
      apply();
    }
  };

  const refreshBox = (): void => {
    // Сначала догоняем отложенный кадр: `getBoundingClientRect` отражает
    // реально записанный трансформ, а не state, который может быть на кадр
    // впереди. Раньше вычитали именно state — и origin уезжал на разницу,
    // отчего поза прыгала при смене числа пальцев.
    flush();
    const rect = target.getBoundingClientRect();
    origin = { x: rect.left - applied.x, y: rect.top - applied.y };
    // Ширина/высота из rect уже умножены на scale, а clientWidth округляет
    // дробные пиксели — делим обратно, чтобы размер был точным.
    const scale = applied.scale || 1;
    size = { width: rect.width / scale, height: rect.height / scale };
  };

  /** Мгновенно завершает плавный возврат (новый жест важнее анимации). */
  const finishSettle = (): void => {
    if (!settleFrame) {
      return;
    }
    cancelSettle();
    state = { scale: 1, x: 0, y: 0 };
    apply();
  };

  /** Плавно возвращает деку к 1:1. */
  const settleToRest = (): void => {
    cancelSettle();
    flush();
    const from = { ...state };
    if (
      Math.abs(from.scale - 1) < 0.0001 &&
      Math.abs(from.x) < 0.01 &&
      Math.abs(from.y) < 0.01
    ) {
      state = { scale: 1, x: 0, y: 0 };
      apply();
      return;
    }
    settleFrom = from;
    settleStart = performance.now();
    const step = (now: number): void => {
      const t = clamp((now - settleStart) / SETTLE_MS, 0, 1);
      const ease = 1 - (1 - t) * (1 - t) * (1 - t);
      state = {
        scale: settleFrom.scale + (1 - settleFrom.scale) * ease,
        x: settleFrom.x * (1 - ease),
        y: settleFrom.y * (1 - ease),
      };
      if (t >= 1) {
        settleFrame = 0;
        state = { scale: 1, x: 0, y: 0 };
        apply();
        return;
      }
      apply();
      settleFrame = requestAnimationFrame(step);
    };
    settleFrame = requestAnimationFrame(step);
  };

  /**
   * Собирает жест заново по текущему набору пальцев.
   *
   * Вызывается при каждом касании и отпускании: старт берётся от текущей позы,
   * поэтому поза не скачет, а вид жеста меняется по числу пальцев — щипок
   * становится панорамой (и наоборот), когда палец снимают или добавляют.
   */
  const arrange = (touches: TouchList): void => {
    finishSettle();
    gesture = null;
    if (!enabled()) {
      return;
    }
    if (touches.length >= 2) {
      const first = touches[0];
      const second = touches[1];
      if (!first || !second) {
        return;
      }
      if (
        options.match &&
        (!matches(first.target) || !matches(second.target))
      ) {
        return;
      }
      refreshBox();
      const firstPoint = touchPoint(first);
      const secondPoint = touchPoint(second);
      gesture = {
        kind: "pinch",
        ids: [first.identifier, second.identifier],
        start: { ...state },
        startMid: midpoint(firstPoint, secondPoint),
        distance: Math.max(1, distance(firstPoint, secondPoint)),
      };
      return;
    }
    // Один палец ведёт панораму только на увеличенном окне: на 1:1 касание
    // остаётся нажатием по кнопке или свайпом карусели.
    if (touches.length === 1 && state.scale > 1.0001) {
      const touch = touches[0];
      if (!touch) {
        return;
      }
      // Регуляторы (ручки «Ноты», строуб, громкость) тянутся сами: панорама
      // с них не начинается, иначе один палец крутил бы ручку и вёл деку.
      const from = touch.target;
      if (options.match && !matches(from)) {
        return;
      }
      if (from instanceof Element && from.closest("[data-noswipe]")) {
        return;
      }
      refreshBox();
      gesture = {
        kind: "pan",
        id: touch.identifier,
        start: { ...state },
        startPoint: touchPoint(touch),
        moved: false,
      };
    }
  };

  const reset = (): void => {
    cancelSettle();
    gesture = null;
    state = { scale: 1, x: 0, y: 0 };
    apply();
    refreshBox();
  };

  const updatePinch = (first: Touch, second: Touch): void => {
    if (!gesture || gesture.kind !== "pinch") {
      return;
    }
    const firstPoint = touchPoint(first);
    const secondPoint = touchPoint(second);
    const ratio = distance(firstPoint, secondPoint) / gesture.distance;
    const next = pinchState(
      gesture.start,
      origin,
      gesture.startMid,
      midpoint(firstPoint, secondPoint),
      ratio,
    );
    // На 1:1 щипок ничего не двигает: иначе сведённые пальцы, съехавшие
    // в сторону, таскали бы деку по экрану, а при отпускании она прыгала
    // обратно. Из увеличенного состояния возврат к 1 продолжает держать
    // точку под пальцами до самого отпускания — анимированный возврат
    // в settleToRest() уже после.
    if (
      next.scale <= ZOOM_MIN + 1e-6 &&
      gesture.start.scale <= ZOOM_MIN + 1e-6
    ) {
      state = { scale: 1, x: 0, y: 0 };
    } else {
      // Щипок намеренно не клампится к краям окна: жёсткий кламп тянул
      // картинку из-под пальцев, а на пороге «дека выше окна» менял, к
      // какому краю её прижимать, — из-за этого изображение дёргалось.
      // Пока пальцы на экране, точка под их серединой остаётся на месте;
      // границы применяются только к панораме одним пальцем.
      state = next;
    }
    scheduleApply();
  };

  /** Сдвиг деки одним пальцем. `false` — палец ещё не сдвинулся на порог. */
  const updatePan = (touch: Touch): boolean => {
    if (!gesture || gesture.kind !== "pan") {
      return false;
    }
    const point = touchPoint(touch);
    const delta = {
      x: point.x - gesture.startPoint.x,
      y: point.y - gesture.startPoint.y,
    };
    // Мелкое дрожание пальца — ещё нажатие: клик по кнопке не отбираем.
    if (!gesture.moved && Math.hypot(delta.x, delta.y) < PAN_THRESHOLD) {
      return false;
    }
    gesture.moved = true;
    state = clampPanToViewport(
      gesture.start,
      panState(gesture.start, delta),
      origin,
      size,
      viewportBox(),
    );
    scheduleApply();
    return true;
  };

  const finish = (): void => {
    if (!gesture) {
      return;
    }
    gesture = null;
    // У нижней границы зума возвращаемся к 1:1 плавно, а не рывком.
    if (state.scale < 1.02) {
      settleToRest();
      return;
    }
    apply();
  };

  const onTouchStart = (event: TouchEvent): void => {
    if (!enabled()) {
      return;
    }
    // Касание в чужой зоне (соседний плеер) не должно сбивать плавный
    // возврат и начинать жест этого экземпляра.
    if (options.match && !touchesMatch(event.touches)) {
      return;
    }
    finishSettle();
    // Один палец — только если окно уже увеличено; два пальца — всегда.
    if (event.touches.length >= 2 || state.scale > 1.0001) {
      arrange(event.touches);
    }
  };

  const onTouchMove = (event: TouchEvent): void => {
    if (!gesture) {
      arrange(event.touches);
    }
    const current = gesture;
    if (!current) {
      return;
    }
    if (current.kind === "pinch") {
      const first = findTouch(event.touches, current.ids[0]);
      const second = findTouch(event.touches, current.ids[1]);
      if (!first || !second) {
        // Один из двух пальцев ушёл — жест пересобирается по остатку.
        arrange(event.touches);
        return;
      }
      // Держим жест себе: без этого Safari может увести страницу в свой зум.
      event.preventDefault();
      updatePinch(first, second);
      return;
    }
    const touch = findTouch(event.touches, current.id);
    if (!touch) {
      arrange(event.touches);
      return;
    }
    if (updatePan(touch)) {
      event.preventDefault();
    }
  };

  const onTouchEnd = (event: TouchEvent): void => {
    if (event.touches.length === 0) {
      finish();
      return;
    }
    // Палец снят, остальные на месте: продолжаем с новой точки отсчёта —
    // щипок становится панорамой, не меняя позу.
    arrange(event.touches);
  };

  const onGesture = (event: Event): void => {
    if (enabled() && (!options.match || matches(event.target))) {
      event.preventDefault();
    }
  };

  const onResize = (): void => {
    // Координаты жеста относятся к прежним размерам окна — начинаем заново.
    // Но если палец на экране (iOS шлёт resize при смене панелей браузера),
    // не клампим и не дёргаем позу посреди жеста: только обновляем геометрию,
    // следующий touchmove пересоберёт жест от текущей позы.
    const gesturing = gesture !== null;
    gesture = null;
    refreshBox();
    if (state.scale <= 1.0001 || gesturing) {
      return;
    }
    // Увеличенное окно остаётся увеличенным и после поворота: только
    // подтягиваем его в границы нового экрана вместо сброса в 1:1 —
    // сброс посреди работы выглядел как рывок.
    state = clampZoomToViewport(state, origin, size, viewportBox());
    apply();
  };

  const onOrientation = (): void => {
    // Safari обновляет размеры окна уже после события, а анимация поворота
    // длится дольше: замер откладываем, иначе кламп считается по старым
    // размерам и дека прыгает.
    window.setTimeout(onResize, 150);
  };

  host.addEventListener("touchstart", onTouchStart, { passive: true });
  host.addEventListener("touchmove", onTouchMove, { passive: false });
  host.addEventListener("touchend", onTouchEnd, { passive: true });
  host.addEventListener("touchcancel", onTouchEnd, { passive: true });
  // Safari на iPhone шлёт gesture* для системного щипка страницы: гасим все
  // три фазы, иначе вместе с нашей декой масштабируется и сам документ.
  host.addEventListener("gesturestart", onGesture);
  host.addEventListener("gesturechange", onGesture);
  host.addEventListener("gestureend", onGesture);
  window.addEventListener("resize", onResize);
  window.addEventListener("orientationchange", onOrientation);
  reset();

  return {
    get scale(): number {
      return state.scale;
    },
    reset,
    destroy(): void {
      cancelSettle();
      host.removeEventListener("touchstart", onTouchStart);
      host.removeEventListener("touchmove", onTouchMove);
      host.removeEventListener("touchend", onTouchEnd);
      host.removeEventListener("touchcancel", onTouchEnd);
      host.removeEventListener("gesturestart", onGesture);
      host.removeEventListener("gesturechange", onGesture);
      host.removeEventListener("gestureend", onGesture);
      window.removeEventListener("resize", onResize);
      window.removeEventListener("orientationchange", onOrientation);
      reset();
    },
  };
}
