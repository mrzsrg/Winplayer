// Пасьянсы: «Свободная ячейка» (FreeCell) и «Косынка» (Klondike) в одном
// модуле без DOM. Движки хранят только состояние и правила; интерфейс
// (cards-ui.ts) рисует и шлёт ходы. Все ходы отменяемы снимком состояния.

import {
  SUITS,
  canStack,
  isCardArray,
  isRed,
  isAlternatingRun,
  makeDeck,
  mulberry32,
  shuffle,
  type Card,
  type Suit,
} from "./cards";

// ── Общие помощники ────────────────────────────────────────────────────────

function cloneFoundations(foundations: Card[][]): Card[][] {
  return foundations.map((pile) => pile.slice());
}

function isWonFoundations(foundations: Card[][]): boolean {
  return foundations.every((pile) => pile.length === 13);
}

/** Безопасно ли отправлять карту в фундамент автоматически: туз и двойка
 * всегда, дальше — когда обе противоположные масти уже дошли до rank-1. */
function safeForFoundation(foundations: Card[][], card: Card): boolean {
  if (card.rank <= 2) return true;
  const len = (suit: Suit): number =>
    foundations[SUITS.indexOf(suit)]?.length ?? 0;
  if (isRed(card)) {
    return len("S") >= card.rank - 1 && len("C") >= card.rank - 1;
  }
  return len("H") >= card.rank - 1 && len("D") >= card.rank - 1;
}

// ── Свободная ячейка ───────────────────────────────────────────────────────

export interface FreeCellSnapshot {
  columns: Card[][];
  cells: (Card | null)[];
  foundations: Card[][];
  moves: number;
}

export type FreeCellSource =
  | { kind: "column"; index: number }
  | { kind: "cell"; index: number };

export class FreeCellGame {
  columns: Card[][];
  cells: (Card | null)[];
  foundations: Card[][];
  moves: number;
  private history: FreeCellSnapshot[] = [];

  constructor(state: FreeCellSnapshot) {
    this.columns = state.columns.map((column) => column.slice());
    this.cells = state.cells.slice();
    this.foundations = cloneFoundations(state.foundations);
    this.moves = state.moves;
  }

  static deal(seed = Date.now()): FreeCellGame {
    const deck = shuffle(makeDeck(), mulberry32(seed));
    const columns: Card[][] = Array.from({ length: 8 }, () => []);
    deck.forEach((card, index) => {
      columns[index % 8].push(card);
    });
    return new FreeCellGame({
      columns,
      cells: Array.from({ length: 4 }, () => null),
      foundations: Array.from({ length: 4 }, () => []),
      moves: 0,
    });
  }

  snapshot(): FreeCellSnapshot {
    return {
      columns: this.columns.map((column) => column.slice()),
      cells: this.cells.slice(),
      foundations: cloneFoundations(this.foundations),
      moves: this.moves,
    };
  }

  private restore(state: FreeCellSnapshot): void {
    this.columns = state.columns.map((column) => column.slice());
    this.cells = state.cells.slice();
    this.foundations = cloneFoundations(state.foundations);
    this.moves = state.moves;
  }

  private remember(): void {
    this.history.push(this.snapshot());
    if (this.history.length > 400) this.history.shift();
  }

  undo(): boolean {
    const previous = this.history.pop();
    if (!previous) return false;
    this.restore(previous);
    return true;
  }

  get won(): boolean {
    return isWonFoundations(this.foundations);
  }

  get canUndo(): boolean {
    return this.history.length > 0;
  }

  foundation(card: Card): Card[] {
    return this.foundations[SUITS.indexOf(card.suit)];
  }

  canPlaceOnFoundation(card: Card): boolean {
    return this.foundation(card).length + 1 === card.rank;
  }

  canPlaceOnColumn(card: Card, column: number): boolean {
    const pile = this.columns[column];
    if (!pile) return false;
    if (pile.length === 0) return true;
    return canStack(pile[pile.length - 1], card);
  }

  /** Какой длины серию можно унести из каскада, начиная с cardIndex. */
  runFrom(column: number, cardIndex: number): Card[] | null {
    const pile = this.columns[column];
    if (!pile || cardIndex < 0 || cardIndex >= pile.length) return null;
    const run = pile.slice(cardIndex);
    return isAlternatingRun(run) ? run : null;
  }

  private capacity(toEmptyColumn: boolean): number {
    const freeCells = this.cells.filter((card) => card === null).length;
    const emptyColumns = this.columns.filter((pile) => pile.length === 0).length;
    const exponent = Math.max(0, emptyColumns - (toEmptyColumn ? 1 : 0));
    return (freeCells + 1) * 2 ** exponent;
  }

  /** Можно ли унести серию из cardIndex и поставить её в колонку toColumn. */
  canMoveRun(fromColumn: number, cardIndex: number, toColumn: number): boolean {
    if (fromColumn === toColumn) return false;
    const run = this.runFrom(fromColumn, cardIndex);
    if (!run || run.length === 0) return false;
    const toEmpty = this.columns[toColumn]?.length === 0;
    if (!this.canPlaceOnColumn(run[0], toColumn)) return false;
    return run.length <= this.capacity(toEmpty);
  }

  moveRun(fromColumn: number, cardIndex: number, toColumn: number): boolean {
    if (!this.canMoveRun(fromColumn, cardIndex, toColumn)) return false;
    const run = this.runFrom(fromColumn, cardIndex)!;

    this.remember();
    this.columns[fromColumn].splice(cardIndex);
    this.columns[toColumn].push(...run);
    this.moves++;
    return true;
  }

  moveCell(cellIndex: number, toColumn: number): boolean {
    const card = this.cells[cellIndex];
    if (!card) return false;
    if (!this.canPlaceOnColumn(card, toColumn)) return false;
    this.remember();
    this.cells[cellIndex] = null;
    this.columns[toColumn].push(card);
    this.moves++;
    return true;
  }

  /** Убрать верхнюю карту колонки в свободную ячейку. */
  moveColumnToCell(fromColumn: number, toCell: number): boolean {
    const pile = this.columns[fromColumn];
    const card = pile?.[pile.length - 1];
    if (!card || this.cells[toCell]) return false;
    this.remember();
    pile.pop();
    this.cells[toCell] = card;
    this.moves++;
    return true;
  }

  moveToFoundation(source: FreeCellSource): boolean {
    let card: Card | null = null;
    if (source.kind === "column") {
      const pile = this.columns[source.index];
      card = pile?.[pile.length - 1] ?? null;
    } else {
      card = this.cells[source.index];
    }
    if (!card || !this.canPlaceOnFoundation(card)) return false;

    this.remember();
    if (source.kind === "column") {
      this.columns[source.index].pop();
    } else {
      this.cells[source.index] = null;
    }
    this.foundation(card).push(card);
    this.moves++;
    return true;
  }

  moveCellToCell(fromCell: number, toCell: number): boolean {
    if (fromCell === toCell) return false;
    const card = this.cells[fromCell];
    if (!card || this.cells[toCell]) return false;
    this.remember();
    this.cells[fromCell] = null;
    this.cells[toCell] = card;
    this.moves++;
    return true;
  }

  moveFoundationToColumn(foundationIndex: number, toColumn: number): boolean {
    const pile = this.foundations[foundationIndex];
    const card = pile?.[pile.length - 1];
    if (!card || !this.canPlaceOnColumn(card, toColumn)) return false;
    this.remember();
    pile.pop();
    this.columns[toColumn].push(card);
    this.moves++;
    return true;
  }

  moveFoundationToCell(foundationIndex: number, toCell: number): boolean {
    const pile = this.foundations[foundationIndex];
    const card = pile?.[pile.length - 1];
    if (!card || this.cells[toCell]) return false;
    this.remember();
    pile.pop();
    this.cells[toCell] = card;
    this.moves++;
    return true;
  }

  /** Отправить в фундамент все карты, которые безопасно туда отправлять. */
  autoFoundation(): number {
    let moved = 0;
    let progress = true;
    while (progress) {
      progress = false;
      for (let column = 0; column < this.columns.length; column++) {
        const pile = this.columns[column];
        const card = pile[pile.length - 1];
        if (card && this.canPlaceOnFoundation(card) && safeForFoundation(this.foundations, card)) {
          this.moveToFoundation({ kind: "column", index: column });
          moved++;
          progress = true;
        }
      }
      for (let cell = 0; cell < this.cells.length; cell++) {
        const card = this.cells[cell];
        if (card && this.canPlaceOnFoundation(card) && safeForFoundation(this.foundations, card)) {
          this.moveToFoundation({ kind: "cell", index: cell });
          moved++;
          progress = true;
        }
      }
    }
    return moved;
  }
}

// ── Косынка ────────────────────────────────────────────────────────────────

export interface KlondikeColumn {
  down: Card[];
  up: Card[];
}

export interface KlondikeSnapshot {
  drawCount: 1 | 3;
  columns: KlondikeColumn[];
  stock: Card[];
  waste: Card[];
  foundations: Card[][];
  moves: number;
}

export type KlondikeSource =
  | { kind: "waste" }
  | { kind: "tableau"; index: number };

export class KlondikeGame {
  drawCount: 1 | 3;
  columns: KlondikeColumn[];
  stock: Card[];
  waste: Card[];
  foundations: Card[][];
  moves: number;
  private history: KlondikeSnapshot[] = [];

  constructor(state: KlondikeSnapshot) {
    this.drawCount = state.drawCount;
    this.columns = state.columns.map((column) => ({
      down: column.down.slice(),
      up: column.up.slice(),
    }));
    this.stock = state.stock.slice();
    this.waste = state.waste.slice();
    this.foundations = cloneFoundations(state.foundations);
    this.moves = state.moves;
  }

  static deal(drawCount: 1 | 3, seed = Date.now()): KlondikeGame {
    const deck = shuffle(makeDeck(), mulberry32(seed));
    const columns: KlondikeColumn[] = [];
    let next = 0;
    for (let index = 0; index < 7; index++) {
      const down: Card[] = [];
      for (let k = 0; k < index; k++) down.push(deck[next++]);
      const up: Card[] = [deck[next++]];
      columns.push({ down, up });
    }
    return new KlondikeGame({
      drawCount,
      columns,
      stock: deck.slice(next),
      waste: [],
      foundations: Array.from({ length: 4 }, () => []),
      moves: 0,
    });
  }

  snapshot(): KlondikeSnapshot {
    return {
      drawCount: this.drawCount,
      columns: this.columns.map((column) => ({
        down: column.down.slice(),
        up: column.up.slice(),
      })),
      stock: this.stock.slice(),
      waste: this.waste.slice(),
      foundations: cloneFoundations(this.foundations),
      moves: this.moves,
    };
  }

  private restore(state: KlondikeSnapshot): void {
    this.drawCount = state.drawCount;
    this.columns = state.columns.map((column) => ({
      down: column.down.slice(),
      up: column.up.slice(),
    }));
    this.stock = state.stock.slice();
    this.waste = state.waste.slice();
    this.foundations = cloneFoundations(state.foundations);
    this.moves = state.moves;
  }

  private remember(): void {
    this.history.push(this.snapshot());
    if (this.history.length > 400) this.history.shift();
  }

  undo(): boolean {
    const previous = this.history.pop();
    if (!previous) return false;
    this.restore(previous);
    return true;
  }

  get won(): boolean {
    return isWonFoundations(this.foundations);
  }

  get canUndo(): boolean {
    return this.history.length > 0;
  }

  get wasteTop(): Card | null {
    return this.waste[this.waste.length - 1] ?? null;
  }

  foundation(card: Card): Card[] {
    return this.foundations[SUITS.indexOf(card.suit)];
  }

  canPlaceOnFoundation(card: Card): boolean {
    return this.foundation(card).length + 1 === card.rank;
  }

  canPlaceOnTableau(card: Card, column: number): boolean {
    const pile = this.columns[column];
    if (!pile) return false;
    const top = pile.up[pile.up.length - 1];
    if (!top) return card.rank === 13;
    return canStack(top, card);
  }

  /** Взять из колоды 1 или 3 карты. Возвращает false, если ходов нет. */
  draw(): boolean {
    if (this.stock.length > 0) {
      this.remember();
      for (let k = 0; k < this.drawCount && this.stock.length > 0; k++) {
        this.waste.push(this.stock.pop()!);
      }
      this.moves++;
      return true;
    }
    if (this.waste.length > 0) {
      // Перевернуть стопку сброса: верхняя карта сброса становится нижней
      // новой колоды, нижняя — следующей к сдаче.
      this.remember();
      this.stock = this.waste.slice().reverse();
      this.waste = [];
      this.moves++;
      return true;
    }
    return false;
  }

  /** Можно ли унести серию из колонки и поставить её в колонку toColumn. */
  canMoveTableau(fromColumn: number, cardIndex: number, toColumn: number): boolean {
    if (fromColumn === toColumn) return false;
    const source = this.columns[fromColumn];
    if (!source || cardIndex < 0 || cardIndex >= source.up.length) return false;
    const run = source.up.slice(cardIndex);
    if (!isAlternatingRun(run)) return false;
    return this.canPlaceOnTableau(run[0], toColumn);
  }

  moveTableau(fromColumn: number, cardIndex: number, toColumn: number): boolean {
    if (!this.canMoveTableau(fromColumn, cardIndex, toColumn)) return false;
    const source = this.columns[fromColumn];
    const run = source.up.slice(cardIndex);

    this.remember();
    source.up.splice(cardIndex);
    this.columns[toColumn].up.push(...run);
    this.flipExposed(fromColumn);
    this.moves++;
    return true;
  }

  /** Можно ли переложить верхнюю карту сброса в колонку toColumn. */
  canMoveWaste(toColumn: number): boolean {
    const card = this.wasteTop;
    return card !== null && this.canPlaceOnTableau(card, toColumn);
  }

  moveWaste(toColumn: number): boolean {
    const card = this.wasteTop;
    if (!card || !this.canPlaceOnTableau(card, toColumn)) return false;
    this.remember();
    this.columns[toColumn].up.push(card);
    this.waste.pop();
    this.moves++;
    return true;
  }

  moveToFoundation(source: KlondikeSource): boolean {
    let card: Card | null = null;
    if (source.kind === "waste") {
      card = this.wasteTop;
    } else {
      const pile = this.columns[source.index];
      card = pile?.up[pile.up.length - 1] ?? null;
    }
    if (!card || !this.canPlaceOnFoundation(card)) return false;

    this.remember();
    if (source.kind === "waste") {
      this.waste.pop();
    } else {
      this.columns[source.index].up.pop();
      this.flipExposed(source.index);
    }
    this.foundation(card).push(card);
    this.moves++;
    return true;
  }

  moveFoundationToTableau(foundationIndex: number, toColumn: number): boolean {
    const pile = this.foundations[foundationIndex];
    const card = pile?.[pile.length - 1];
    if (!card || !this.canPlaceOnTableau(card, toColumn)) return false;
    this.remember();
    pile.pop();
    this.columns[toColumn].up.push(card);
    this.moves++;
    return true;
  }

  private flipExposed(column: number): void {
    const pile = this.columns[column];
    if (pile.up.length === 0 && pile.down.length > 0) {
      pile.up.push(pile.down.pop()!);
    }
  }

  autoFoundation(): number {
    let moved = 0;
    let progress = true;
    while (progress) {
      progress = false;
      const waste = this.wasteTop;
      if (waste && this.canPlaceOnFoundation(waste) && safeForFoundation(this.foundations, waste)) {
        this.moveToFoundation({ kind: "waste" });
        moved++;
        progress = true;
      }
      for (let column = 0; column < this.columns.length; column++) {
        const up = this.columns[column].up;
        const card = up[up.length - 1];
        if (card && this.canPlaceOnFoundation(card) && safeForFoundation(this.foundations, card)) {
          this.moveToFoundation({ kind: "tableau", index: column });
          moved++;
          progress = true;
        }
      }
    }
    return moved;
  }
}

// ── Проверка сохранений ───────────────────────────────────────────────────

function isCardOrNull(value: unknown): value is Card | null {
  return value === null || isCardArray([value]);
}

export function isValidFreeCellSave(value: unknown): value is FreeCellSnapshot {
  if (!value || typeof value !== "object") return false;
  const save = value as Partial<FreeCellSnapshot>;
  if (!Array.isArray(save.columns) || save.columns.length !== 8) return false;
  if (!save.columns.every(isCardArray)) return false;
  if (!Array.isArray(save.cells) || save.cells.length !== 4) return false;
  if (!save.cells.every(isCardOrNull)) return false;
  if (!Array.isArray(save.foundations) || save.foundations.length !== 4) return false;
  if (!save.foundations.every(isCardArray)) return false;
  return typeof save.moves === "number" && Number.isFinite(save.moves);
}

export function isValidKlondikeSave(value: unknown): value is KlondikeSnapshot {
  if (!value || typeof value !== "object") return false;
  const save = value as Partial<KlondikeSnapshot>;
  if (save.drawCount !== 1 && save.drawCount !== 3) return false;
  if (!Array.isArray(save.columns) || save.columns.length !== 7) return false;
  for (const column of save.columns) {
    if (!column || typeof column !== "object") return false;
    if (!isCardArray(column.down) || !isCardArray(column.up)) return false;
  }
  if (!isCardArray(save.stock) || !isCardArray(save.waste)) return false;
  if (!Array.isArray(save.foundations) || save.foundations.length !== 4) return false;
  if (!save.foundations.every(isCardArray)) return false;
  return typeof save.moves === "number" && Number.isFinite(save.moves);
}
