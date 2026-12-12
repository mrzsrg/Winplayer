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
