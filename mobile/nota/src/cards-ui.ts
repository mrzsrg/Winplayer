// Карты — интерфейс четырёх игр: «Свободная ячейка», «Косынка» по одной и
// по три карты, «Дурак» против ИИ. Логика — в cards.ts, solitaire.ts и
// durak.ts; здесь только DOM, выбор карт и сохранение партии. Панель
// встраивается в #app и при открытии ужимает деку вверх, как судоку.

import {
  cardName,
  isRed,
  rankLabel,
  SUITS,
  suitSymbol,
  type Card,
} from "./cards";
import {
  FreeCellGame,
  KlondikeGame,
  isValidFreeCellSave,
  isValidKlondikeSave,
} from "./solitaire";
import {
  DurakGame,
  isValidDurakSave,
  sortHand,
  trumpName,
} from "./durak";

const SAVE_KEY = "nota203.cards";

type GameMode = "freecell" | "klondike1" | "klondike3" | "durak";
type CardsMode = "menu" | GameMode;

interface Selection {
  game: "freecell" | "klondike";
  kind: "column" | "cell" | "waste" | "foundation";
  pile: number;
  index: number;
}

/** Источник перетаскивания: откуда взята карта и что это за куча. */
interface DragSource {
  act: string;
  pile: number;
  index: number | null;
  cardId: string | null;
}

interface DragState {
  pointerId: number;
  startX: number;
  startY: number;
  source: HTMLElement;
  src: DragSource;
  grabX: number;
  grabY: number;
  /** Смещение источника внутри его колонки — для «призрака» серии. */
  offX: number;
  offY: number;
  active: boolean;
  ghost: HTMLDivElement | null;
  targets: HTMLElement[];
}

interface CardsSave {
  version: 1;
  mode: GameMode;
  state: unknown;
}

function isGameMode(value: string | undefined): value is GameMode {
  return (
    value === "freecell" ||
    value === "klondike1" ||
    value === "klondike3" ||
    value === "durak"
  );
}

function suitIsRed(suit: Card["suit"]): boolean {
  return suit === "H" || suit === "D";
}

function face(card: Card, attrs: string, extra = "", disabled = false): string {
  const red = isRed(card) ? " ncard--red" : "";
  return `<button type="button" class="ncard${red}${extra}" ${attrs}${
    disabled ? " disabled" : ""
  } aria-label="${cardName(card)}"><span class="ncard-corner"><span class="ncard-rank">${rankLabel(
    card.rank,
  )}</span><span class="ncard-suit">${suitSymbol(card.suit)}</span></span><span class="ncard-pip">${suitSymbol(
    card.suit,
  )}</span></button>`;
}

function still(card: Card, extra = ""): string {
  const red = isRed(card) ? " ncard--red" : "";
  return `<span class="ncard ncard--static${red}${extra}" aria-label="${cardName(
    card,
  )}"><span class="ncard-corner"><span class="ncard-rank">${rankLabel(
    card.rank,
  )}</span><span class="ncard-suit">${suitSymbol(card.suit)}</span></span><span class="ncard-pip">${suitSymbol(
    card.suit,
  )}</span></span>`;
}

function back(extra = ""): string {
  return `<span class="ncard ncard--back${extra}"></span>`;
}

function slot(attrs: string, label: string, extra = "", inner = ""): string {
  return `<button type="button" class="ncard-slot${extra}" ${attrs} aria-label="${label}">${inner}</button>`;
}

export class CardsUI {
  private readonly app: HTMLElement;
  private readonly root: HTMLElement;
  private readonly titleEl: HTMLElement;
  private readonly statusEl: HTMLElement;
  private readonly bodyEl: HTMLElement;
  private readonly toolbarEl: HTMLElement;
  private readonly newBtn: HTMLButtonElement;

  private mode: CardsMode = "menu";
  private activeMode: GameMode | null = null;
  private freecell: FreeCellGame | null = null;
  private klondike1: KlondikeGame | null = null;
  private klondike3: KlondikeGame | null = null;
  private durak: DurakGame | null = null;
  private selection: Selection | null = null;
  private isOpen = false;
  private loaded = false;
  private aiTimer = 0;
  private drag: DragState | null = null;
  private dragEndedAt = 0;
  private fanTimer: number | null = null;
  private fanCol: HTMLElement | null = null;
  private suppressClickOnce = false;

  constructor(app: HTMLElement) {
    this.app = app;
    this.root = document.createElement("div");
    this.root.id = "cards";
    this.root.className = "cards";
    this.root.hidden = true;
    this.root.innerHTML = `
      <header class="cards-head">
        <button class="cards-hbtn" id="cd-menu" type="button">Меню</button>
        <span class="cards-title" id="cd-title"></span>
        <button class="cards-hbtn" id="cd-new" type="button">Новая</button>
        <button class="cards-hbtn cards-hbtn--min" id="cd-min" type="button" aria-label="Свернуть к деке" title="Свернуть к деке">−</button>
      </header>
      <div class="cards-status" id="cd-status"></div>
      <div class="cards-body" id="cd-body"></div>
      <div class="cards-toolbar" id="cd-toolbar"></div>
    `;
    app.appendChild(this.root);

    this.titleEl = this.root.querySelector("#cd-title") as HTMLElement;
    this.statusEl = this.root.querySelector("#cd-status") as HTMLElement;
    this.bodyEl = this.root.querySelector("#cd-body") as HTMLElement;
    this.toolbarEl = this.root.querySelector("#cd-toolbar") as HTMLElement;
    this.newBtn = this.root.querySelector("#cd-new") as HTMLButtonElement;

    (this.root.querySelector("#cd-menu") as HTMLButtonElement).addEventListener(
      "click",
      () => this.showMenu(),
    );
    this.newBtn.addEventListener("click", () => {
      if (this.mode !== "menu") this.startMode(this.mode, true);
    });
    (this.root.querySelector("#cd-min") as HTMLButtonElement).addEventListener(
      "click",
      () => this.minimize(),
    );

    this.bodyEl.addEventListener("click", (event) => this.onBodyClick(event));
    this.toolbarEl.addEventListener("click", (event) =>
      this.onToolbarClick(event),
    );

    // Перетаскивание карт: «нажал и повёл» — ход выполняется на отпускании,
    // если правила это разрешают.Tap без смещения остаётся выделением.
    this.bodyEl.addEventListener("pointerdown", (event) =>
      this.onDragStart(event),
    );
    window.addEventListener("pointermove", (event) => this.onDragMove(event));
    window.addEventListener("pointerup", (event) => this.onDragEnd(event));
    window.addEventListener("pointercancel", (event) =>
      this.onDragCancel(event),
    );
    // Веер закрытия не зависит от drag: нажали и подержали — посмотрели.
    window.addEventListener("pointerup", () => this.endFan());
    window.addEventListener("pointercancel", () => this.endFan());
    // Долгое нажатие на карте не должно открывать системное меню — иначе
    // на телефоне перетаскивание обрывается.
    this.bodyEl.addEventListener("contextmenu", (event) => {
      if ((event.target as Element | null)?.closest(".ncard")) {
        event.preventDefault();
      }
    });

    document.addEventListener("visibilitychange", () => {
      if (document.hidden) this.save();
    });
    window.addEventListener("pagehide", () => this.save());
  }

  // ── Открытие / закрытие ───────────────────────────────────────────────

  open(): void {
    if (!this.loaded) {
      this.loaded = true;
      this.load();
    }
    this.isOpen = true;
    this.app.classList.add("cards-open");
    this.root.hidden = false;
    this.selection = null;
    this.render();
    this.scheduleAI();
  }

  minimize(): void {
    this.save();
    this.hide();
  }

  private hide(): void {
    this.isOpen = false;
    this.clearAI();
    this.app.classList.remove("cards-open");
    this.root.hidden = true;
    this.selection = null;
    this.toolbarEl.innerHTML = "";
  }

  // ── Меню ──────────────────────────────────────────────────────────────

  private showMenu(): void {
    this.clearAI();
    this.mode = "menu";
    this.selection = null;
    this.save();
    this.render();
  }

  private renderMenu(): void {
    this.titleEl.textContent = "Карты";
    this.statusEl.textContent = "Четыре игры. Всё работает без интернета.";
    this.toolbarEl.innerHTML = "";
    this.newBtn.disabled = true;
    this.bodyEl.className = "cards-body cards-body--menu";
    const tile = (
      mode: GameMode,
      suit: string,
      title: string,
      sub: string,
    ): string => `<button type="button" class="cards-tile" data-act="start" data-mode="${mode}">
        <span class="cards-tile-suit ${
          suit === "♥" || suit === "♦" ? "cards-tile-suit--red" : ""
        }">${suit}</span>
        <span class="cards-tile-title">${title}</span>
        <span class="cards-tile-sub">${sub}</span>
      </button>`;
    this.bodyEl.innerHTML = `<div class="cards-menu">
      ${tile("freecell", "♠", "Свободная ячейка", "4 ячейки, 8 колонок, суперходы")}
      ${tile("klondike1", "♥", "Косынка · по одной", "Классическая сдача по 1 карте")}
      ${tile("klondike3", "♦", "Косынка · по три", "Сдача по 3 карты, сложнее")}
      ${tile("durak", "♣", "Дурак", "Подкидной, 36 карт, против ИИ")}
    </div>`;
  }

  // ── Запуск игры ───────────────────────────────────────────────────────

  private getGame(mode: GameMode): FreeCellGame | KlondikeGame | DurakGame | null {
    if (mode === "freecell") return this.freecell;
    if (mode === "klondike1") return this.klondike1;
    if (mode === "klondike3") return this.klondike3;
    return this.durak;
  }

  private isFinished(mode: GameMode): boolean {
    const game = this.getGame(mode);
    if (!game) return true;
    if (mode === "durak") return (game as DurakGame).over;
    return (game as FreeCellGame | KlondikeGame).won;
  }

  private deal(mode: GameMode): void {
    if (mode === "freecell") {
      this.freecell = FreeCellGame.deal();
    } else if (mode === "klondike1") {
      this.klondike1 = KlondikeGame.deal(1);
    } else if (mode === "klondike3") {
      this.klondike3 = KlondikeGame.deal(3);
    } else {
      this.durak = DurakGame.deal();
    }
  }

  private startMode(mode: GameMode, forceNew = false): void {
    this.clearAI();
    if (forceNew || !this.getGame(mode) || this.isFinished(mode)) {
      this.deal(mode);
    }
    this.mode = mode;
    this.activeMode = mode;
    this.selection = null;
    this.save();
    this.render();
    this.scheduleAI();
  }

  private newGame(): void {
    if (this.mode === "menu") return;
    this.startMode(this.mode, true);
  }

  // ── Отрисовка: общее ──────────────────────────────────────────────────

  private render(): void {
    if (!this.isOpen) return;
    if (this.mode === "menu") {
      this.renderMenu();
      return;
    }
    this.newBtn.disabled = false;
    if (this.mode === "freecell") {
      this.renderFreeCell();
    } else if (this.mode === "klondike1" || this.mode === "klondike3") {
      this.renderKlondike(this.mode === "klondike1" ? this.klondike1 : this.klondike3);
    } else {
      this.renderDurak();
    }
  }

  // ── Свободная ячейка ──────────────────────────────────────────────────

  private renderFreeCell(): void {
    const game = this.freecell;
    if (!game) return;
    this.titleEl.textContent = "Свободная ячейка";
    const freeCells = game.cells.filter((card) => card === null).length;
    this.statusEl.textContent = game.won
      ? "Победа! Все карты собраны."
      : `Ходов: ${game.moves} · свободных ячеек: ${freeCells}`;
    this.bodyEl.className = "cards-body cards-body--solitaire";

    const cells = game.cells
      .map((card, pile) => {
        const selected =
          this.selection?.game === "freecell" &&
          this.selection.kind === "cell" &&
          this.selection.pile === pile;
        if (card) {
          return face(
            card,
            `data-act="fc-cell" data-pile="${pile}"`,
            selected ? " ncard--sel" : "",
          );
        }
        return slot(
          `data-act="fc-cell" data-pile="${pile}"`,
          "Свободная ячейка",
          selected ? " ncard-slot--sel" : "",
          `<span class="ncard-cellmark">+</span>`,
        );
      })
      .join("");

    const foundations = game.foundations
      .map((pile, index) => {
        const top = pile[pile.length - 1];
        const selected =
          this.selection?.game === "freecell" &&
          this.selection.kind === "foundation" &&
          this.selection.pile === index;
        if (top) {
          return face(
            top,
            `data-act="fc-foundation" data-pile="${index}"`,
            selected ? " ncard--sel" : "",
          );
        }
        return slot(
          `data-act="fc-foundation" data-pile="${index}"`,
          "Фундамент",
          selected ? " ncard-slot--sel" : "",
          `<span class="ncard-found${
            suitIsRed(SUITS[index]) ? " ncard-found--red" : ""
          }">${suitSymbol(SUITS[index])}</span>`,
        );
      })
      .join("");

    const columns = game.columns
      .map((pile, column) => {
        if (pile.length === 0) {
          return `<div class="ncard-col">${slot(
            `data-act="fc-column" data-pile="${column}"`,
            "Пустая колонка",
          )}</div>`;
        }
        const cards = pile
          .map((card, index) => {
            const selected =
              this.selection?.game === "freecell" &&
              this.selection.kind === "column" &&
              this.selection.pile === column &&
              index >= this.selection.index;
            return face(
              card,
              `data-act="fc-column" data-pile="${column}" data-index="${index}"`,
              selected ? " ncard--sel" : "",
            );
          })
          .join("");
        return `<div class="ncard-col">${cards}</div>`;
      })
      .join("");

    this.bodyEl.innerHTML = `
      ${game.won ? `<div class="cards-win">Победа! Все карты в фундаментах.</div>` : ""}
      <div class="cards-board cards-board--freecell">
        <div class="cards-top cards-top--8">${cells}${foundations}</div>
        <div class="cards-columns cards-columns--8">${columns}</div>
      </div>`;
    this.renderSolitaireToolbar(game.canUndo);
  }

  private renderSolitaireToolbar(canUndo: boolean): void {
    this.toolbarEl.innerHTML = `
      <button type="button" class="cards-tbtn" data-act="undo" ${canUndo ? "" : "disabled"}>Отменить</button>
      <button type="button" class="cards-tbtn" data-act="auto">Авто</button>`;
  }

  // ── Косынка ───────────────────────────────────────────────────────────

  private renderKlondike(game: KlondikeGame | null): void {
    if (!game) return;
    this.titleEl.textContent =
      game.drawCount === 1 ? "Косынка · по одной" : "Косынка · по три";
    this.statusEl.textContent = game.won
      ? "Победа! Все карты собраны."
      : `Ходов: ${game.moves} · в колоде: ${game.stock.length}`;
    this.bodyEl.className = "cards-body cards-body--solitaire";

    const stock =
      game.stock.length > 0
        ? `<button type="button" class="ncard ncard--back ncard--stock" data-act="kl-stock" aria-label="Взять из колоды"><span class="ncard-count">${game.stock.length}</span></button>`
        : slot(
            `data-act="kl-stock"`,
            "Пересдать сброс",
            "ncard-slot--stock",
            `<span class="ncard-recycle">↻</span>`,
          );

    const wasteTop = game.wasteTop;
    const wasteSelected =
      this.selection?.game === "klondike" && this.selection.kind === "waste";
    const waste = wasteTop
      ? face(
          wasteTop,
          `data-act="kl-waste"`,
          wasteSelected ? " ncard--sel" : "",
        )
      : slot(`data-act="kl-waste"`, "Сброс");

    const foundations = game.foundations
      .map((pile, index) => {
        const top = pile[pile.length - 1];
        const selected =
          this.selection?.game === "klondike" &&
          this.selection.kind === "foundation" &&
          this.selection.pile === index;
        if (top) {
          return face(
            top,
            `data-act="kl-foundation" data-pile="${index}"`,
            selected ? " ncard--sel" : "",
          );
        }
        return slot(
          `data-act="kl-foundation" data-pile="${index}"`,
          "Фундамент",
          selected ? " ncard-slot--sel" : "",
          `<span class="ncard-found${
            suitIsRed(SUITS[index]) ? " ncard-found--red" : ""
          }">${suitSymbol(SUITS[index])}</span>`,
        );
      })
      .join("");

    const columns = game.columns
      .map((pile, column) => {
        const down = pile.down.map(() => back(" ncard--down")).join("");
        const up = pile.up
          .map((card, index) => {
            const selected =
              this.selection?.game === "klondike" &&
              this.selection.kind === "column" &&
              this.selection.pile === column &&
              index >= this.selection.index;
            return face(
              card,
              `data-act="kl-column" data-pile="${column}" data-index="${index}"`,
              selected ? " ncard--sel" : "",
            );
          })
          .join("");
        const empty =
          pile.up.length === 0
            ? slot(`data-act="kl-drop" data-pile="${column}"`, "Пустая колонка")
            : "";
        return `<div class="ncard-col ncard-col--klondike">${down}${up}${empty}</div>`;
      })
      .join("");

    this.bodyEl.innerHTML = `
      ${game.won ? `<div class="cards-win">Победа! Все карты в фундаментах.</div>` : ""}
      <div class="cards-board cards-board--klondike">
        <div class="cards-top cards-top--6">${stock}${waste}${foundations}</div>
        <div class="cards-columns cards-columns--7">${columns}</div>
      </div>`;
    this.renderSolitaireToolbar(game.canUndo);
  }

  // ── Дурак ─────────────────────────────────────────────────────────────

  private renderDurak(): void {
    const game = this.durak;
    if (!game) return;
    this.titleEl.textContent = "Дурак";
    const trumpClass = suitIsRed(game.trump) ? " cards-trump--red" : "";
    this.statusEl.innerHTML = `${game.message} <span class="cards-trump${trumpClass}">Козырь ${suitSymbol(
      game.trump,
    )}</span>`;
    this.bodyEl.className = "cards-body cards-body--durak";

    const opponent = Array.from(
      { length: Math.min(8, game.hands[1].length) },
      () => back(),
    ).join("");

    const trumpCard = game.trumpCard;
    const trumpBlock = trumpCard
      ? still(trumpCard, " ncard--trump")
      : `<span class="cards-trump-big${trumpClass}">${suitSymbol(game.trump)}</span>`;

    const pairs = game.table
      .map(
        (pair) => `<div class="durak-pair">${still(pair.attack)}${
          pair.defense
            ? still(pair.defense, " ncard--defense")
            : `<span class="ncard-slot ncard-slot--defense" aria-hidden="true"></span>`
        }</div>`,
      )
      .join("");

    const hand = sortHand(game.hands[0], game.trump)
      .map((card) => {
        let canPlay = false;
        if (!game.over && game.attacker === 0) {
          canPlay = game.phase === "attack" && game.canAttack(card, 0);
        } else if (!game.over && game.attacker === 1) {
          canPlay = game.phase === "defend" && game.canDefendWith(card, 0);
        }
        return face(
          card,
          `data-act="durak-hand" data-card="${card.id}"`,
          game.phase === "defend" && game.canDefendWith(card, 0)
            ? " ncard--beat"
            : "",
          !canPlay,
        );
      })
      .join("");

    const result = game.over
      ? `<div class="cards-win">${
          game.winner === 0
            ? "Победа! Соперник остался в дураках."
            : game.winner === "draw"
              ? "Ничья: оба остались без карт."
              : "Вы проиграли: остались в дураках."
        }</div>`
      : "";

    this.bodyEl.innerHTML = `
      <div class="durak">
        ${result}
        <div class="durak-opp">
          <span class="durak-label">Соперник · ${game.hands[1].length}</span>
          <div class="durak-hand durak-hand--opp">${opponent}</div>
        </div>
        <div class="durak-middle">
          <div class="durak-deck">
            <div class="durak-stock">
              ${back(" ncard--stock")}<span class="durak-stock-n">${game.stock.length}</span>
            </div>
            <div class="durak-trump"><span class="durak-label">${trumpName(
              game.trump,
            )}</span>${trumpBlock}</div>
          </div>
          <div class="durak-table">${pairs || `<span class="durak-empty">Стол пуст</span>`}</div>
        </div>
        <div class="durak-me">
          <div class="durak-hand">${hand || `<span class="durak-empty">Карт нет</span>`}</div>
          <span class="durak-label">Вы · ${game.hands[0].length}</span>
        </div>
      </div>`;
    this.renderDurakToolbar(game);
  }

  private renderDurakToolbar(game: DurakGame): void {
    if (game.over) {
      this.toolbarEl.innerHTML = `<button type="button" class="cards-tbtn cards-tbtn--main" data-act="new-game">Новая игра</button>`;
      return;
    }
    const buttons: string[] = [];
    if (game.attacker === 1 && game.phase === "defend") {
      buttons.push(
        `<button type="button" class="cards-tbtn cards-tbtn--main" data-act="durak-take">Взять</button>`,
      );
    }
    if (
      game.attacker === 0 &&
      game.phase === "attack" &&
      game.table.length > 0 &&
      game.table.every((pair) => pair.defense)
    ) {
      buttons.push(
        `<button type="button" class="cards-tbtn cards-tbtn--main" data-act="durak-bito">Бито</button>`,
      );
    }
    this.toolbarEl.innerHTML = buttons.join("");
  }

  // ── Клики ─────────────────────────────────────────────────────────────

  private onBodyClick(event: Event): void {
    // Клик самого жеста веера — проглотить один раз, следующий тап живой.
    if (this.suppressClickOnce) {
      this.suppressClickOnce = false;
      return;
    }
    // Клик сразу после перетаскивания — остаток жеста, а не выбор карты.
    if (performance.now() - this.dragEndedAt < 350) return;
    const target = (event.target as Element | null)?.closest<HTMLElement>(
      "[data-act]",
    );
    if (!target) return;
    const act = target.dataset.act;
    if (!act) return;
    if (act === "start") {
      const mode = target.dataset.mode;
      if (isGameMode(mode)) this.startMode(mode);
      return;
    }
    if (act === "durak-hand") {
      const card = target.dataset.card;
      if (card) this.onDurakCard(card);
      return;
    }
    if (act === "durak-take") {
      this.onDurakTake();
      return;
    }
    if (act === "durak-bito") {
      this.onDurakBito();
      return;
    }
    if (act === "new-game") {
      this.newGame();
      return;
    }

    const pile = Number(target.dataset.pile ?? "-1");
    const index =
      target.dataset.index === undefined ? null : Number(target.dataset.index);

    // Тап по карте без выделения: автоход в единственное допустимое место
    // (фундамент — прежде всего). Если мест несколько — остаётся выбор
    // картой, как раньше.
    if (
      !this.selection &&
      (act === "fc-column" ||
        act === "fc-cell" ||
        act === "kl-column" ||
        act === "kl-waste") &&
      this.autoMove(act, pile, index)
    ) {
      this.afterMove();
      return;
    }

    switch (act) {
      case "fc-column":
        this.onFreeColumn(pile, index);
        break;
      case "fc-cell":
        this.onFreeCell(pile);
        break;
      case "fc-foundation":
        this.onFreeFoundation(pile);
        break;
      case "kl-stock":
        this.onKlondikeStock();
        break;
      case "kl-waste":
        this.onKlondikeWaste();
        break;
      case "kl-column":
      case "kl-drop":
        this.onKlondikeColumn(pile, index);
        break;
      case "kl-foundation":
        this.onKlondikeFoundation(pile);
        break;
      default:
        break;
    }
  }

  private onToolbarClick(event: Event): void {
    const target = (event.target as Element | null)?.closest<HTMLElement>(
      "[data-act]",
    );
    if (!target) return;
    if (target.dataset.act === "undo") this.undo();
    else if (target.dataset.act === "auto") this.auto();
    // Остальные кнопки панели (в дураке — «Взять», «Бито», «Новая игра»)
    // разбирает общий диспетчер, повешенный на тело панели.
    else this.onBodyClick(event);
  }

  /** Автоход по тапу: фундамент, иначе единственная допустимая колонка. */
  private autoMove(act: string, pile: number, index: number | null): boolean {
    if (act === "fc-column") {
      const game = this.freecell;
      if (!game || index === null) return false;
      const column = game.columns[pile];
      const card = column[index];
      if (index === column.length - 1 && game.canPlaceOnFoundation(card)) {
        return game.moveToFoundation({ kind: "column", index: pile });
      }
      const targets: number[] = [];
      for (let p = 0; p < 8; p++) {
        if (game.canMoveRun(pile, index, p)) targets.push(p);
      }
      if (targets.length === 1) {
        return game.moveRun(pile, index, targets[0]);
      }
      return false;
    }
    if (act === "fc-cell") {
      const game = this.freecell;
      const card = game?.cells[pile];
      if (!game || !card) return false;
      if (game.canPlaceOnFoundation(card)) {
        return game.moveToFoundation({ kind: "cell", index: pile });
      }
      const targets: number[] = [];
      for (let p = 0; p < 8; p++) {
        if (game.canPlaceOnColumn(card, p)) targets.push(p);
      }
      if (targets.length === 1) return game.moveCell(pile, targets[0]);
      return false;
    }
    if (act === "kl-column") {
      const game = this.klondike();
      if (!game || index === null) return false;
      const column = game.columns[pile];
      const card = column.up[index];
      if (index === column.up.length - 1 && game.canPlaceOnFoundation(card)) {
        return game.moveToFoundation({ kind: "tableau", index: pile });
      }
      const targets: number[] = [];
      for (let p = 0; p < 7; p++) {
        if (game.canMoveTableau(pile, index, p)) targets.push(p);
      }
      if (targets.length === 1) {
        return game.moveTableau(pile, index, targets[0]);
      }
      return false;
    }
    if (act === "kl-waste") {
      const game = this.klondike();
      const card = game?.wasteTop;
      if (!game || !card) return false;
      if (game.canPlaceOnFoundation(card)) {
        return game.moveToFoundation({ kind: "waste" });
      }
      const targets: number[] = [];
      for (let p = 0; p < 7; p++) {
        if (game.canMoveWaste(p)) targets.push(p);
      }
      if (targets.length === 1) return game.moveWaste(targets[0]);
      return false;
    }
    return false;
  }

  // ── Перетаскивание карт ──────────────────────────────────────────────

  private onDragStart(event: PointerEvent): void {
    if (this.drag) return;
    if (performance.now() - this.dragEndedAt < 350) return;
    this.suppressClickOnce = false;
    if (event.pointerType === "mouse" && event.button !== 0) return;
    const target = (event.target as Element | null)?.closest<HTMLElement>(
      "[data-act]",
    );
    if (!target || !this.bodyEl.contains(target)) return;
    // Долгое нажатие на карту раскрывает колонку веером: видны все карты,
    // в том числе те, что сейчас закрыты или недоступны для хода.
    const fanCol = target.closest<HTMLElement>(".ncard-col");
    if (fanCol) this.armFan(fanCol);
    const src = this.dragSource(target);
    if (!src) return;
    const rect = target.getBoundingClientRect();
    this.drag = {
      pointerId: event.pointerId,
      startX: event.clientX,
      startY: event.clientY,
      source: target,
      src,
      grabX: event.clientX - rect.left,
      grabY: event.clientY - rect.top,
      offX: 0,
      offY: 0,
      active: false,
      ghost: null,
      targets: [],
    };
  }

  /** Допустим ли источник перетаскивания по правилам текущей партии. */
  private dragSource(target: HTMLElement): DragSource | null {
    const act = target.dataset.act ?? "";
    const pile = Number(target.dataset.pile ?? "-1");
    const index =
      target.dataset.index === undefined ? null : Number(target.dataset.index);
    switch (act) {
      case "fc-column": {
        const game = this.freecell;
        if (!game || index === null || pile < 0) return null;
        return game.runFrom(pile, index)
          ? { act, pile, index, cardId: null }
          : null;
      }
      case "fc-cell": {
        const game = this.freecell;
        if (!game || pile < 0 || !game.cells[pile]) return null;
        return { act, pile, index: null, cardId: null };
      }
      case "fc-foundation": {
        const game = this.freecell;
        if (!game || pile < 0 || !game.foundations[pile]?.length) return null;
        return { act, pile, index: null, cardId: null };
      }
      case "kl-column": {
        const game = this.klondike();
        if (!game || index === null || !game.columns[pile]?.up[index]) {
          return null;
        }
        return { act, pile, index, cardId: null };
      }
      case "kl-waste": {
        const game = this.klondike();
        if (!game?.wasteTop) return null;
        return { act, pile: 0, index: null, cardId: null };
      }
      case "kl-foundation": {
        const game = this.klondike();
        if (!game || pile < 0 || !game.foundations[pile]?.length) return null;
        return { act, pile, index: null, cardId: null };
      }
      case "durak-hand": {
        const game = this.durak;
        const cardId = target.dataset.card;
        if (!game || !cardId || game.over || !this.isHumanTurn(game)) {
          return null;
        }
        const card = game.hands[0].find((item) => item.id === cardId);
        if (!card) return null;
        const playable =
          game.attacker === 0
            ? game.canAttack(card, 0)
            : game.canDefendWith(card, 0);
        return playable ? { act, pile: 0, index: null, cardId } : null;
      }
      default:
        return null;
    }
  }

  private onDragMove(event: PointerEvent): void {
    const drag = this.drag;
    if (!drag || event.pointerId !== drag.pointerId) return;
    if (!drag.active) {
      const dist = Math.hypot(
        event.clientX - drag.startX,
        event.clientY - drag.startY,
      );
      if (dist < 6) return;
      this.endFan();
      this.beginDragVisuals(drag, event);
    }
    if (drag.ghost) {
      // Карта держится строго под пальцем: точка захвата не смещается.
      drag.ghost.style.left = `${event.clientX - drag.grabX - drag.offX}px`;
      drag.ghost.style.top = `${event.clientY - drag.grabY - drag.offY}px`;
    }
  }

  /** Призрак тащимой серии + подсветка допустимых куч по правилам. */
  private beginDragVisuals(drag: DragState, event: PointerEvent): void {
    drag.active = true;
    const source = drag.source;
    const col = source.closest<HTMLElement>(".ncard-col");
    const sourceRect = source.getBoundingClientRect();
    const base = col?.getBoundingClientRect() ?? sourceRect;
    drag.offX = sourceRect.left - base.left;
    drag.offY = sourceRect.top - base.top;

    const ghost = document.createElement("div");
    ghost.className = "cards-ghost";
    ghost.style.width = `${base.width}px`;
    ghost.style.height = `${base.height}px`;
    ghost.style.left = `${event.clientX - drag.grabX - drag.offX}px`;
    ghost.style.top = `${event.clientY - drag.grabY - drag.offY}px`;

    const cards = [source];
    const isColumnDrag =
      drag.src.index !== null &&
      (drag.src.act === "fc-column" || drag.src.act === "kl-column");
    if (col && isColumnDrag) {
      for (const el of col.querySelectorAll<HTMLElement>("[data-act]")) {
        if (
          el !== source &&
          el.dataset.act === drag.src.act &&
          el.dataset.pile === source.dataset.pile &&
          el.dataset.index !== undefined &&
          Number(el.dataset.index) > Number(drag.src.index)
        ) {
          cards.push(el);
        }
      }
    }
    for (const card of cards) {
      const rect = card.getBoundingClientRect();
      const clone = card.cloneNode(true) as HTMLElement;
      clone.style.position = "absolute";
      clone.style.left = `${rect.left - base.left}px`;
      clone.style.top = `${rect.top - base.top}px`;
      clone.style.margin = "0";
      card.classList.add("ncard--drag-src");
      ghost.appendChild(clone);
    }
    this.bodyEl.appendChild(ghost);
    drag.ghost = ghost;
    drag.targets = this.highlightTargets(drag);
  }

  /** Подсветить кучи, куда ход по правилам разрешён. */
  private highlightTargets(drag: DragState): HTMLElement[] {
    const { src } = drag;
    const found: HTMLElement[] = [];
    const pick = (selector: string): void => {
      found.push(
        ...Array.from(this.bodyEl.querySelectorAll(selector)) as HTMLElement[],
      );
    };
    const foundationOf = (game: { canPlaceOnFoundation(card: Card): boolean }, card: Card): string | null =>
      game.canPlaceOnFoundation(card) ? `[data-act="fc-foundation"][data-pile="${SUITS.indexOf(card.suit)}"]` : null;

    if (src.act === "fc-column" && this.freecell && src.index !== null) {
      const game = this.freecell;
      for (let p = 0; p < 8; p++) {
        if (game.canMoveRun(src.pile, src.index, p)) {
          pick(`[data-act="fc-column"][data-pile="${p}"]`);
        }
      }
      if (src.index === game.columns[src.pile].length - 1) {
        const card = game.columns[src.pile][src.index];
        const f = foundationOf(game, card);
        if (f) pick(f);
        for (let c = 0; c < 4; c++) {
          if (!game.cells[c]) pick(`[data-act="fc-cell"][data-pile="${c}"]`);
        }
      }
    } else if (src.act === "fc-cell" && this.freecell) {
      const game = this.freecell;
      const card = game.cells[src.pile];
      if (card) {
        for (let p = 0; p < 8; p++) {
          if (game.canPlaceOnColumn(card, p)) {
            pick(`[data-act="fc-column"][data-pile="${p}"]`);
          }
        }
        for (let c = 0; c < 4; c++) {
          if (c !== src.pile && !game.cells[c]) {
            pick(`[data-act="fc-cell"][data-pile="${c}"]`);
          }
        }
        const f = foundationOf(game, card);
        if (f) pick(f);
      }
    } else if (src.act === "fc-foundation" && this.freecell) {
      const game = this.freecell;
      const pile = game.foundations[src.pile];
      const card = pile[pile.length - 1];
      for (let p = 0; p < 8; p++) {
        if (game.canPlaceOnColumn(card, p)) {
          pick(`[data-act="fc-column"][data-pile="${p}"]`);
        }
      }
      for (let c = 0; c < 4; c++) {
        if (!game.cells[c]) pick(`[data-act="fc-cell"][data-pile="${c}"]`);
      }
    } else if (this.klondike()) {
      const game = this.klondike()!;
      if (src.act === "kl-column" && src.index !== null) {
        for (let p = 0; p < 7; p++) {
          if (game.canMoveTableau(src.pile, src.index, p)) {
            pick(`[data-act="kl-column"][data-pile="${p}"], [data-act="kl-drop"][data-pile="${p}"]`);
          }
        }
        if (src.index === game.columns[src.pile].up.length - 1) {
          const card = game.columns[src.pile].up[src.index];
          if (game.canPlaceOnFoundation(card)) {
            pick(`[data-act="kl-foundation"][data-pile="${SUITS.indexOf(card.suit)}"]`);
          }
        }
      } else if (src.act === "kl-waste") {
        for (let p = 0; p < 7; p++) {
          if (game.canMoveWaste(p)) {
            pick(`[data-act="kl-column"][data-pile="${p}"], [data-act="kl-drop"][data-pile="${p}"]`);
          }
        }
        const card = game.wasteTop;
        if (card && game.canPlaceOnFoundation(card)) {
          pick(`[data-act="kl-foundation"][data-pile="${SUITS.indexOf(card.suit)}"]`);
        }
      } else if (src.act === "kl-foundation") {
        const pile = game.foundations[src.pile];
        const card = pile[pile.length - 1];
        for (let p = 0; p < 7; p++) {
          if (game.canPlaceOnTableau(card, p)) {
            pick(`[data-act="kl-column"][data-pile="${p}"], [data-act="kl-drop"][data-pile="${p}"]`);
          }
        }
      }
    } else if (src.act === "durak-hand") {
      const table = this.bodyEl.querySelector(".durak-table");
      if (table) found.push(table as HTMLElement);
    }
    for (const el of found) el.classList.add("ncard-drop-ok");
    return found;
  }

  private onDragEnd(event: PointerEvent): void {
    const drag = this.drag;
    if (!drag || event.pointerId !== drag.pointerId) return;
    this.drag = null;
    if (!drag.active) return; // тап: выбором занимается обычный клик
    this.dragEndedAt = performance.now();
    const under = document.elementFromPoint(event.clientX, event.clientY);
    const dropEl =
      under?.closest<HTMLElement>("[data-act]") ??
      under?.closest<HTMLElement>(".durak-table");
    const moved = dropEl ? this.applyDragDrop(drag.src, dropEl) : false;
    this.clearDrag(drag);
    // В дураке onDurakCard сам сохранил, перерисовал и позвал ИИ.
    if (drag.src.act === "durak-hand") return;
    if (moved) {
      this.selection = null;
      this.afterMove();
    }
  }

  private onDragCancel(event: PointerEvent): void {
    const drag = this.drag;
    if (!drag || event.pointerId !== drag.pointerId) return;
    this.drag = null;
    this.clearDrag(drag);
  }

  /** Таймер веера: сработает, если палец задержан на карте без движения. */
  private armFan(col: HTMLElement): void {
    window.clearTimeout(this.fanTimer ?? undefined);
    this.fanTimer = window.setTimeout(() => {
      this.fanTimer = null;
      this.fanCol?.classList.remove("ncard-col--fan");
      this.fanCol = col;
      col.classList.add("ncard-col--fan");
    }, 260);
  }

  /** Сложить колонку; тап после веера не должен ходить картой. */
  private endFan(): void {
    window.clearTimeout(this.fanTimer ?? undefined);
    this.fanTimer = null;
    if (!this.fanCol) return;
    this.fanCol.classList.remove("ncard-col--fan");
    this.fanCol = null;
    // Хвостовой клик жеста веера не должен ходить картой; если это было
    // перетаскивание, хвост глушит dragEndedAt.
    if (!this.drag) this.suppressClickOnce = true;
  }

  /** Ход по отпусканию: правила проверяет движок, интерфейс лишь зовёт его. */
  private applyDragDrop(src: DragSource, dropEl: HTMLElement): boolean {
    const dropAct = dropEl.classList.contains("durak-table")
      ? "durak-table"
      : (dropEl.dataset.act ?? "");
    const pile = Number(dropEl.dataset.pile ?? "-1");

    if (dropAct === "durak-table") {
      if (src.act === "durak-hand" && src.cardId) {
        this.onDurakCard(src.cardId);
        return true;
      }
      return false;
    }

    switch (src.act) {
      case "fc-column": {
        const game = this.freecell;
        if (!game || src.index === null) return false;
        const top = game.columns[src.pile].length - 1;
        if (dropAct === "fc-column") {
          return game.moveRun(src.pile, src.index, pile);
        }
        if (dropAct === "fc-cell" && src.index === top) {
          return game.moveColumnToCell(src.pile, pile);
        }
        if (dropAct === "fc-foundation" && src.index === top) {
          return game.moveToFoundation({ kind: "column", index: src.pile });
        }
        return false;
      }
      case "fc-cell": {
        const game = this.freecell;
        if (!game) return false;
        if (dropAct === "fc-column") return game.moveCell(src.pile, pile);
        if (dropAct === "fc-cell") return game.moveCellToCell(src.pile, pile);
        if (dropAct === "fc-foundation") {
          return game.moveToFoundation({ kind: "cell", index: src.pile });
        }
        return false;
      }
      case "fc-foundation": {
        const game = this.freecell;
        if (!game) return false;
        if (dropAct === "fc-column") {
          return game.moveFoundationToColumn(src.pile, pile);
        }
        if (dropAct === "fc-cell") return game.moveFoundationToCell(src.pile, pile);
        return false;
      }
      case "kl-column": {
        const game = this.klondike();
        if (!game || src.index === null) return false;
        if (dropAct === "kl-column" || dropAct === "kl-drop") {
          return game.moveTableau(src.pile, src.index, pile);
        }
        if (
          dropAct === "kl-foundation" &&
          src.index === game.columns[src.pile].up.length - 1
        ) {
          return game.moveToFoundation({ kind: "tableau", index: src.pile });
        }
        return false;
      }
      case "kl-waste": {
        const game = this.klondike();
        if (!game) return false;
        if (dropAct === "kl-column" || dropAct === "kl-drop") {
          return game.moveWaste(pile);
        }
        if (dropAct === "kl-foundation") {
          return game.moveToFoundation({ kind: "waste" });
        }
        return false;
      }
      case "kl-foundation": {
        const game = this.klondike();
        if (!game) return false;
        if (dropAct === "kl-column" || dropAct === "kl-drop") {
          return game.moveFoundationToTableau(src.pile, pile);
        }
        return false;
      }
      default:
        return false;
    }
  }

  private clearDrag(drag: DragState): void {
    drag.ghost?.remove();
    for (const el of this.bodyEl.querySelectorAll(".ncard-drop-ok")) {
      el.classList.remove("ncard-drop-ok");
    }
    for (const el of this.bodyEl.querySelectorAll(".ncard--drag-src")) {
      el.classList.remove("ncard--drag-src");
    }
  }

  // ── Ходы: Свободная ячейка ────────────────────────────────────────────

  private onFreeColumn(pile: number, index: number | null): void {
    const game = this.freecell;
    if (!game) return;
    const selection = this.selection;
    if (selection?.game === "freecell") {
      if (selection.kind === "column" && selection.pile === pile) {
        if (index === null || index === selection.index) {
          this.selection = null;
        } else if (game.runFrom(pile, index)) {
          this.selection = { game: "freecell", kind: "column", pile, index };
        }
        this.render();
        return;
      }
      let moved = false;
      if (selection.kind === "column") {
        moved = game.moveRun(selection.pile, selection.index, pile);
      } else if (selection.kind === "cell") {
        moved = game.moveCell(selection.pile, pile);
      } else if (selection.kind === "foundation") {
        moved = game.moveFoundationToColumn(selection.pile, pile);
      }
      if (moved) {
        this.selection = null;
        this.afterMove();
        return;
      }
      if (index !== null && game.runFrom(pile, index)) {
        this.selection = { game: "freecell", kind: "column", pile, index };
        this.render();
      }
      return;
    }
    if (index === null) return;
    if (game.runFrom(pile, index)) {
      this.selection = { game: "freecell", kind: "column", pile, index };
      this.render();
    }
  }

  private onFreeCell(cell: number): void {
    const game = this.freecell;
    if (!game) return;
    const selection = this.selection;
    if (selection?.game === "freecell") {
      if (selection.kind === "cell" && selection.pile === cell) {
        this.selection = null;
        this.render();
        return;
      }
      let moved = false;
      if (selection.kind === "cell") {
        moved = game.moveCellToCell(selection.pile, cell);
      } else if (selection.kind === "column") {
        moved = game.moveColumnToCell(selection.pile, cell);
      } else if (selection.kind === "foundation") {
        moved = game.moveFoundationToCell(selection.pile, cell);
      }
      if (moved) {
        this.selection = null;
        this.afterMove();
        return;
      }
      if (game.cells[cell]) {
        this.selection = { game: "freecell", kind: "cell", pile: cell, index: 0 };
        this.render();
      }
      return;
    }
    if (game.cells[cell]) {
      this.selection = { game: "freecell", kind: "cell", pile: cell, index: 0 };
      this.render();
    }
  }

  private onFreeFoundation(index: number): void {
    const game = this.freecell;
    if (!game) return;
    const selection = this.selection;
    if (selection?.game === "freecell") {
      if (selection.kind === "foundation") {
        this.selection =
          selection.pile === index
            ? null
            : { game: "freecell", kind: "foundation", pile: index, index: 0 };
        this.render();
        return;
      }
      let moved = false;
      if (selection.kind === "column") {
        const top = game.columns[selection.pile].length - 1;
        if (selection.index === top) {
          moved = game.moveToFoundation({
            kind: "column",
            index: selection.pile,
          });
        }
      } else if (selection.kind === "cell") {
        moved = game.moveToFoundation({ kind: "cell", index: selection.pile });
      }
      if (moved) {
        this.selection = null;
        this.afterMove();
      }
      return;
    }
    if (game.foundations[index].length > 0) {
      this.selection = {
        game: "freecell",
        kind: "foundation",
        pile: index,
        index: 0,
      };
      this.render();
    }
  }

  // ── Ходы: Косынка ─────────────────────────────────────────────────────

  private klondike(): KlondikeGame | null {
    if (this.mode === "klondike1") return this.klondike1;
    if (this.mode === "klondike3") return this.klondike3;
    return null;
  }

  private onKlondikeStock(): void {
    const game = this.klondike();
    if (!game) return;
    this.selection = null;
    if (game.draw()) this.afterMove();
    else this.render();
  }

  private onKlondikeWaste(): void {
    const game = this.klondike();
    if (!game || !game.wasteTop) return;
    if (
      this.selection?.game === "klondike" &&
      this.selection.kind === "waste"
    ) {
      this.selection = null;
    } else {
      this.selection = { game: "klondike", kind: "waste", pile: 0, index: 0 };
    }
    this.render();
  }

  private onKlondikeColumn(pile: number, index: number | null): void {
    const game = this.klondike();
    if (!game) return;
    const selection = this.selection;
    if (selection?.game === "klondike") {
      if (selection.kind === "column" && selection.pile === pile) {
        if (index === null || index === selection.index) {
          this.selection = null;
        } else {
          this.selection = { game: "klondike", kind: "column", pile, index };
        }
        this.render();
        return;
      }
      let moved = false;
      if (selection.kind === "waste") {
        moved = game.moveWaste(pile);
      } else if (selection.kind === "column") {
        moved = game.moveTableau(selection.pile, selection.index, pile);
      } else if (selection.kind === "foundation") {
        moved = game.moveFoundationToTableau(selection.pile, pile);
      }
      if (moved) {
        this.selection = null;
        this.afterMove();
        return;
      }
      if (index !== null) {
        this.selection = { game: "klondike", kind: "column", pile, index };
        this.render();
      }
      return;
    }
    if (index === null) return;
    this.selection = { game: "klondike", kind: "column", pile, index };
    this.render();
  }

  private onKlondikeFoundation(index: number): void {
    const game = this.klondike();
    if (!game) return;
    const selection = this.selection;
    if (selection?.game === "klondike") {
      if (selection.kind === "foundation") {
        this.selection =
          selection.pile === index
            ? null
            : { game: "klondike", kind: "foundation", pile: index, index: 0 };
        this.render();
        return;
      }
      let moved = false;
      if (selection.kind === "waste") {
        moved = game.moveToFoundation({ kind: "waste" });
      } else if (selection.kind === "column") {
        const top = game.columns[selection.pile].up.length - 1;
        if (selection.index === top) {
          moved = game.moveToFoundation({
            kind: "tableau",
            index: selection.pile,
          });
        }
      }
      if (moved) {
        this.selection = null;
        this.afterMove();
      }
      return;
    }
    if (game.foundations[index].length > 0) {
      this.selection = {
        game: "klondike",
        kind: "foundation",
        pile: index,
        index: 0,
      };
      this.render();
    }
  }

  // ── Ходы: Дурак ───────────────────────────────────────────────────────

  private onDurakCard(cardId: string): void {
    const game = this.durak;
    if (!game || game.over) return;
    let moved = false;
    if (game.attacker === 0 && game.phase === "attack") {
      moved = game.attack(cardId);
    } else if (game.attacker === 1 && game.phase === "defend") {
      moved = game.defend(cardId);
    }
    if (moved) {
      this.save();
      this.render();
      this.scheduleAI();
    }
  }

  private onDurakTake(): void {
    const game = this.durak;
    if (!game) return;
    if (game.take()) {
      this.save();
      this.render();
      this.scheduleAI();
    }
  }

  private onDurakBito(): void {
    const game = this.durak;
    if (!game) return;
    if (game.bito()) {
      this.save();
      this.render();
      this.scheduleAI();
    }
  }

  private isHumanTurn(game: DurakGame): boolean {
    if (game.over) return false;
    return game.attacker === 0
      ? game.phase === "attack"
      : game.phase === "defend";
  }

  private scheduleAI(): void {
    this.clearAI();
    const game = this.durak;
    if (
      !this.isOpen ||
      this.mode !== "durak" ||
      !game ||
      game.over ||
      this.isHumanTurn(game)
    ) {
      return;
    }
    this.aiTimer = window.setTimeout(() => {
      const current = this.durak;
      if (
        !this.isOpen ||
        this.mode !== "durak" ||
        !current ||
        current.over
      ) {
        return;
      }
      const acted = current.aiStep();
      this.save();
      this.render();
      if (acted) this.scheduleAI();
    }, 620);
  }

  private clearAI(): void {
    if (this.aiTimer) {
      window.clearTimeout(this.aiTimer);
      this.aiTimer = 0;
    }
  }

  // ── Общие действия ────────────────────────────────────────────────────

  private afterMove(): void {
    this.save();
    this.render();
  }

  private undo(): void {
    const game = this.klondike() ?? this.freecell;
    if (!game) return;
    if (game.undo()) {
      this.selection = null;
      this.afterMove();
    }
  }

  private auto(): void {
    const game = this.klondike() ?? this.freecell;
    if (!game) return;
    const moved = game.autoFoundation();
    if (moved > 0) {
      this.selection = null;
      this.afterMove();
    }
  }

  // ── Хранилище ─────────────────────────────────────────────────────────

  private save(): void {
    if (!this.isOpen && !this.loaded) return;
    const mode = this.activeMode ?? (this.mode === "menu" ? null : this.mode);
    if (!mode) return;
    const game = this.getGame(mode);
    if (!game) return;
    const state =
      mode === "durak"
        ? (game as DurakGame).toJSON()
        : (game as FreeCellGame | KlondikeGame).snapshot();
    try {
      const payload: CardsSave = { version: 1, mode, state };
      localStorage.setItem(SAVE_KEY, JSON.stringify(payload));
    } catch {
      // приватный режим / переполнение — переживём
    }
  }

  private load(): void {
    try {
      const raw = localStorage.getItem(SAVE_KEY);
      if (!raw) return;
      const parsed = JSON.parse(raw) as Partial<CardsSave>;
      if (parsed.version !== 1 || !isGameMode(parsed.mode)) return;
      if (parsed.mode === "freecell" && isValidFreeCellSave(parsed.state)) {
        this.freecell = new FreeCellGame(parsed.state);
      } else if (
        parsed.mode === "klondike1" &&
        isValidKlondikeSave(parsed.state)
      ) {
        this.klondike1 = new KlondikeGame(parsed.state);
      } else if (
        parsed.mode === "klondike3" &&
        isValidKlondikeSave(parsed.state)
      ) {
        this.klondike3 = new KlondikeGame(parsed.state);
      } else if (parsed.mode === "durak" && isValidDurakSave(parsed.state)) {
        this.durak = new DurakGame(parsed.state);
      } else {
        return;
      }
      this.activeMode = parsed.mode;
      this.mode = parsed.mode;
    } catch {
      // битое сохранение — начнём с меню
    }
  }
}
