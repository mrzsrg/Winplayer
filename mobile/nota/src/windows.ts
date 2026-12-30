//! Карусель окон плеера: «нота» ↔ «винил» свайпом, точками или программно.
//!
//! На десктопе окна открываются правым кликом (event.rs), на телефоне их
//! два и переключение — свайп по сцене. Свайп работает и в игровом режиме:
//! дек в это время маленький, но его кнопки, ручки и вертушки продолжают
//! работать — их жесты перехватывают `.hit`, `.knob` и `.vinyl-zone`, а
//! свободные места сцены ловит карусель. Вертикальные жесты остаются
//! браузеру: в игровом режиме страница прокручивается, а карусель трогает
//! только горизонтальное движение.

export type WindowIndex = 0 | 1;

/** Источник переключения: свайп, точки под сценой или код приложения. */
export type SwitchSource = "swipe" | "dots" | "program";

export interface CarouselOptions {
  onChange?: (index: WindowIndex, source: SwitchSource) => void;
  /** Окно увеличено щипком: свайп отключён, пока зум не сброшен. Иначе
   * палец, ведущий увеличенную деку, утаскивал бы за собой всю ленту окон. */
  locked?: () => boolean;
}

/** Решение карусели по прогрессу перетаскивания и скорости жеста.
 *
 * `progress` — положение ленты в «страницах» (0 — «нота», 1 — «винил»,
 * за границы выходит только при растяжении-резинке). `velocity` — скорость
 * в px/ms: отрицательная — свайп влево (к «винилу»). Резкий жест выигрывает
 * у половины пути: флик доводит окно до конца. */
export function swipeTarget(
  progress: number,
  velocity: number,
): WindowIndex | null {
  const flick = velocity <= -0.45 ? 1 : velocity >= 0.45 ? 0 : null;
  if (flick !== null) {
    return flick;
  }
  if (progress > 0.5) {
    return 1;
  }
  if (progress < 0.5) {
    return 0;
  }
  return null;
}

export class WindowCarousel {
  private current: WindowIndex = 0;
  private dragging = false;
  private moved = false;
  private pointerId: number | null = null;
  /** Пальцы, лежащие на сцене: два пальца — это щипок, а не свайп. */
  private readonly pointers = new Set<number>();
  private startX = 0;
  private startY = 0;
  private lastX = 0;
  private lastT = 0;
  private velocity = 0;
  private suppressClickUntil = 0;
  private disposers: Array<() => void> = [];

  constructor(
    private readonly stage: HTMLElement,
    private readonly track: HTMLElement,
    private readonly pages: HTMLElement[],
    private readonly options: CarouselOptions = {},
  ) {
    this.apply(0, false);
    this.setInert(0);
    const down = (event: PointerEvent) => this.onDown(event);
    const move = (event: PointerEvent) => this.onMove(event);
    const up = (event: PointerEvent) => this.onUp(event);
    const click = (event: Event) => this.onClick(event);
    stage.addEventListener("pointerdown", down);
    stage.addEventListener("pointermove", move);
    stage.addEventListener("pointerup", up);
    stage.addEventListener("pointercancel", up);
    // Клик после свайпа — артефакт жеста, а не нажатие на кнопку деки.
    stage.addEventListener("click", click, true);
    this.disposers.push(() => {
      stage.removeEventListener("pointerdown", down);
      stage.removeEventListener("pointermove", move);
      stage.removeEventListener("pointerup", up);
      stage.removeEventListener("pointercancel", up);
      stage.removeEventListener("click", click, true);
    });
  }

  get index(): WindowIndex {
    return this.current;
  }

  /** Показать окно: `source` уходит в журнал, `animate` — плавный переезд. */
  show(index: WindowIndex, source: SwitchSource = "program"): void {
    if (index === this.current) {
      return;
    }
    this.current = index;
    this.apply(index, true);
    this.setInert(index);
    this.options.onChange?.(index, source);
  }

  /** Сброс в первое окно (используется при сбросе зума и очистке). */
  reset(): void {
    this.show(0, "program");
  }

  /** Переставить ленту под новый размер сцены: поворот экрана меняет ширину
   * окна, а сдвиг ленты хранится в пикселях. Без этого после поворота
   * открывалось «половина винила и половина ноты» — как будто окно сменилось
   * само. */
  layout(): void {
    if (this.dragging) {
      return;
    }
    this.apply(this.current, false);
  }

  dispose(): void {
    for (const dispose of this.disposers) {
      dispose();
    }
    this.disposers = [];
  }

  private onDown(event: PointerEvent): void {
    this.pointers.add(event.pointerId);
    if (this.pointers.size === 1) {
      // Прошлый жест мог закончиться вне сцены: его pointerup не приходил,
      // и «залипший» идентификатор навсегда запретил бы свайп.
      this.pointers.clear();
      this.pointers.add(event.pointerId);
    }
    if (this.pointers.size > 1 || !event.isPrimary) {
      // Второй палец — это пинч-зум: свайп окон отменяется. Раньше здесь
      // сбрасывался только указатель перетаскивания, а сама карусель
      // продолжала слушать первый палец: щипок уезжал вместе с окнами и
      // «переключал» их, хотя палец просто масштабировал деку. Возвращаем
      // ленту мгновенно, без CSS-анимации: иначе она продолжала бы ехать
      // под пальцами уже во время щипка — картинка деки «прыгала».
      this.abortDrag(false);
      return;
    }
    if (this.options.locked?.()) {
      // Увеличенную деку водят пальцем, чтобы рассмотреть деталь, а не
      // переключить окно.
      this.abortDrag();
      return;
    }
    // Регуляторы «винила» (строуб, громкость) и кнопки дека ловят жест сами.
    const target = event.target as HTMLElement | null;
    if (target?.closest("[data-noswipe], .hit")) {
      return;
    }
    this.pointerId = event.pointerId;
    this.startX = event.clientX;
    this.startY = event.clientY;
    this.lastX = event.clientX;
    this.lastT = performance.now();
    this.velocity = 0;
    this.dragging = false;
    this.moved = false;
  }

  private onMove(event: PointerEvent): void {
    if (this.pointers.size > 1 || this.options.locked?.()) {
      // Два пальца — жест принадлежит зуму, окна не двигаются.
      if (this.dragging) {
        this.abortDrag(false);
      }
      return;
    }
    if (this.pointerId === null || event.pointerId !== this.pointerId) {
      return;
    }
    const dx = event.clientX - this.startX;
    const dy = event.clientY - this.startY;
    if (!this.dragging) {
      // Горизонтальное доминирование: вертикальный жест — прокрутка страницы.
      if (Math.abs(dx) < 8 || Math.abs(dx) <= Math.abs(dy)) {
        return;
      }
      this.dragging = true;
      this.track.classList.remove("animated");
    }
    const now = performance.now();
    const dt = now - this.lastT;
    if (dt > 0) {
      // Сглаженная скорость: один дёрганый кадр не должен решать за свайп.
      const instant = (event.clientX - this.lastX) / dt;
      this.velocity = this.velocity * 0.6 + instant * 0.4;
    }
    this.lastX = event.clientX;
    this.lastT = now;
    this.moved = true;
    this.apply(this.current - dx / this.stageWidth(), false);
  }

  private onUp(event: PointerEvent): void {
    this.pointers.delete(event.pointerId);
    if (this.pointerId === null || event.pointerId !== this.pointerId) {
      return;
    }
    this.pointerId = null;
    if (!this.dragging) {
      return;
    }
    this.dragging = false;
    const width = this.stageWidth();
    const progress = this.current - (event.clientX - this.startX) / width;
    const target = swipeTarget(progress, this.velocity);
    if (target !== null && target !== this.current) {
      this.show(target, "swipe");
    } else {
      // Жест не доехал — лента возвращается на место.
      this.apply(this.current, true);
    }
    if (this.moved) {
      this.suppressClickUntil = performance.now() + 350;
    }
  }

  private abortDrag(animate = true): void {
    const wasDragging = this.dragging;
    this.dragging = false;
    this.pointerId = null;
    if (wasDragging) {
      // Жест прерван (второй палец, отмена): лента возвращается на место.
      this.apply(this.current, animate);
    }
  }

  private onClick(event: Event): void {
    if (performance.now() < this.suppressClickUntil) {
      event.preventDefault();
      event.stopPropagation();
    }
  }

  private stageWidth(): number {
    return this.stage.clientWidth || 1;
  }

  /** Позиция ленты: `progress` в страницах; за границами — резинка 0.3. */
  private apply(progress: number, animate: boolean): void {
    let value = progress;
    if (value < 0) {
      value *= 0.3;
    } else if (value > 1) {
      value = 1 + (value - 1) * 0.3;
    }
    this.track.classList.toggle("animated", animate);
    this.track.style.transform = `translateX(${(-value * this.stageWidth()).toFixed(2)}px)`;
  }

  /** Скрытая страница не ловит тапы и не попадает в фокус с клавиатуры. */
  private setInert(index: WindowIndex): void {
    this.pages.forEach((page, i) => {
      if (i === index) {
        page.removeAttribute("inert");
      } else {
        page.setAttribute("inert", "");
      }
    });
  }
}