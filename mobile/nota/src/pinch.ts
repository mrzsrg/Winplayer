//! Двухпальцевый зум деки.
//!
//! В Safari щипок масштабирует саму страницу, но приложение, установленное
//! на экран Домой, запускается в standalone-WKWebView — системный щипок там
//! недоступен. Поэтому жест считаем сами: расстояние между пальцами задаёт
//! масштаб, движение их середины — сдвиг, а `#deck` получает
//! `translate(...) scale(...)`. Страница при этом не зумится: `touch-action`
//! у деки и органов управления выставлен в `none`, у `#app` — `pan-x pan-y`.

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

export interface PinchZoom {
  readonly scale: number;
  reset(): void;
  destroy(): void;
}

export interface PinchZoomOptions {
  /** Жест можно временно выключить (например, когда открыто судоку). */
  enabled?: () => boolean;
}

/**
 * Включает щипок на `host` и трансформирует `target`.
 *
 * Слушатели висят на `host`, а не на `target`: после увеличения дека
 * выходит за свою раскладку, и жест должен работать по всей видимой области.
 */
export function attachPinchZoom(
  host: HTMLElement,
  target: HTMLElement,
  options: PinchZoomOptions = {},
): PinchZoom {
  let state: ZoomState = { scale: 1, x: 0, y: 0 };
  let origin: Point = { x: 0, y: 0 };
  let size = { width: 0, height: 0 };
  let pinch: {
    start: ZoomState;
    startMid: Point;
    distance: number;
    viewport: { width: number; height: number };
  } | null = null;

  // Трансформ пишем не чаще кадра: на iPhone touchmove приходит быстрее,
  // и лишние записи в style вместе с пересчётом layout дают рывки.
  let frame = 0;
  let active = false;

  const enabled = () => options.enabled?.() ?? true;

  const apply = (): void => {
    const next = state.scale > 1.0001;
    if (frame) {
      cancelAnimationFrame(frame);
      frame = 0;
    }
    target.style.transform = next
      ? `translate(${state.x}px, ${state.y}px) scale(${state.scale})`
      : "";
    if (next !== active) {
      active = next;
      host.classList.toggle("deck-zoomed", next);
      // Пока дека увеличена, страница не должна прокручиваться: панорамируем
      // её двумя пальцами, а не документом.
      document.documentElement.classList.toggle("deck-zoomed", next);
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

  const refreshBox = (): void => {
    // `getBoundingClientRect` уже включает сдвиг: вычитаем его, чтобы получить
    // место деки в раскладке. Масштаб на левый верхний угол не влияет —
    // `transform-origin` в CSS выставлен в 0 0.
    const rect = target.getBoundingClientRect();
    origin = { x: rect.left - state.x, y: rect.top - state.y };
    size = { width: target.clientWidth, height: target.clientHeight };
  };

  const reset = (): void => {
    pinch = null;
    state = { scale: 1, x: 0, y: 0 };
    apply();
    refreshBox();
  };

  const begin = (touches: TouchList): void => {
    if (!enabled() || touches.length < 2) {
      return;
    }
    refreshBox();
    const first = touchPoint(touches[0]);
    const second = touchPoint(touches[1]);
    pinch = {
      start: { ...state },
      startMid: midpoint(first, second),
      distance: Math.max(1, distance(first, second)),
      // Размер окна не меняется во время жеста — читаем один раз, чтобы
      // не дёргать layout на каждом touchmove.
      viewport: {
        width: document.documentElement.clientWidth,
        height: window.innerHeight,
      },
    };
  };

  const update = (touches: TouchList): void => {
    if (!pinch || touches.length < 2) {
      return;
    }
    const first = touchPoint(touches[0]);
    const second = touchPoint(touches[1]);
    const mid = midpoint(first, second);
    const ratio = distance(first, second) / pinch.distance;
    state = pinchState(pinch.start, origin, pinch.startMid, mid, ratio);
    state = clampZoomToViewport(state, origin, size, pinch.viewport);
    scheduleApply();
  };

  const finish = (): void => {
    if (!pinch) {
      return;
    }
    pinch = null;
    if (state.scale < 1.02) {
      reset();
      return;
    }
    apply();
  };

  const onTouchStart = (event: TouchEvent): void => {
    if (event.touches.length === 2) {
      begin(event.touches);
    }
  };

  const onTouchMove = (event: TouchEvent): void => {
    if (!pinch) {
      return;
    }
    if (event.touches.length < 2) {
      finish();
      return;
    }
    // Держим жест себе: без этого Safari может увести страницу в свой зум.
    event.preventDefault();
    update(event.touches);
  };

  const onTouchEnd = (event: TouchEvent): void => {
    if (pinch && event.touches.length < 2) {
      finish();
    }
  };

  const onGestureStart = (event: Event): void => {
    if (enabled()) {
      event.preventDefault();
    }
  };

  const onResize = (): void => {
    if (pinch) {
      return;
    }
    if (state.scale <= 1.0001) {
      refreshBox();
      return;
    }
    refreshBox();
    state = clampZoomToViewport(state, origin, size, {
      width: document.documentElement.clientWidth,
      height: window.innerHeight,
    });
    apply();
  };

  host.addEventListener("touchstart", onTouchStart, { passive: true });
  host.addEventListener("touchmove", onTouchMove, { passive: false });
  host.addEventListener("touchend", onTouchEnd, { passive: true });
  host.addEventListener("touchcancel", onTouchEnd, { passive: true });
  host.addEventListener("gesturestart", onGestureStart);
  window.addEventListener("resize", onResize);
  window.addEventListener("orientationchange", reset);
  reset();

  return {
    get scale(): number {
      return state.scale;
    },
    reset,
    destroy(): void {
      host.removeEventListener("touchstart", onTouchStart);
      host.removeEventListener("touchmove", onTouchMove);
      host.removeEventListener("touchend", onTouchEnd);
      host.removeEventListener("touchcancel", onTouchEnd);
      host.removeEventListener("gesturestart", onGestureStart);
      window.removeEventListener("resize", onResize);
      window.removeEventListener("orientationchange", reset);
      reset();
    },
  };
}
