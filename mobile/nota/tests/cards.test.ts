import { describe, expect, it } from "vitest";
import {
  canStack,
  durakBeats,
  durakStrength,
  isAlternatingRun,
  makeDeck,
  makeDurakDeck,
  mulberry32,
  shuffle,
  type Card,
  type Suit,
} from "../src/cards";
import {
  FreeCellGame,
  KlondikeGame,
  isValidFreeCellSave,
  isValidKlondikeSave,
} from "../src/solitaire";

function C(suit: Suit, rank: number): Card {
  return { id: `${suit}${rank}`, suit, rank };
}

function ids(cards: readonly Card[]): string[] {
  return cards.map((card) => card.id);
}

// ── Колода ────────────────────────────────────────────────────────────────

describe("cards: колода и правила", () => {
  it("полная колода — 52 уникальные карты", () => {
    const deck = makeDeck();
    expect(deck).toHaveLength(52);
    expect(new Set(ids(deck)).size).toBe(52);
  });

  it("колода дурака — 36 карт от 6 до туза", () => {
    const deck = makeDurakDeck();
    expect(deck).toHaveLength(36);
    const ranks = new Set(deck.map((card) => card.rank));
    expect([...ranks].sort((a, b) => a - b)).toEqual([1, 6, 7, 8, 9, 10, 11, 12, 13]);
    expect(deck.some((card) => card.rank === 2)).toBe(false);
  });

  it("shuffle детерминирован для одного seed и сохраняет карты", () => {
    const deck = makeDeck();
    const a = shuffle(deck, mulberry32(42));
    const b = shuffle(deck, mulberry32(42));
    const c = shuffle(deck, mulberry32(43));
    expect(ids(a)).toEqual(ids(b));
    expect(ids(a)).not.toEqual(ids(c));
    expect(ids(a).sort()).toEqual(ids(deck).sort());
    expect(ids(deck)).toEqual(ids(makeDeck()));
  });

  it("canStack: на единицу меньше и другой цвет", () => {
    expect(canStack(C("S", 10), C("H", 9))).toBe(true);
    expect(canStack(C("S", 10), C("D", 9))).toBe(true);
    expect(canStack(C("S", 10), C("C", 9))).toBe(false);
    expect(canStack(C("S", 10), C("H", 8))).toBe(false);
    expect(canStack(C("S", 1), C("H", 13))).toBe(false);
  });

  it("isAlternatingRun проверяет всю последовательность", () => {
    expect(isAlternatingRun([C("S", 10), C("H", 9), C("S", 8)])).toBe(true);
    expect(isAlternatingRun([C("S", 10), C("C", 9)])).toBe(false);
    expect(isAlternatingRun([C("S", 10), C("H", 8)])).toBe(false);
    expect(isAlternatingRun([C("S", 5)])).toBe(true);
    expect(isAlternatingRun([])).toBe(true);
  });

  it("сила карт и козыри в дураке", () => {
    expect(durakStrength(1)).toBe(14);
    expect(durakStrength(6)).toBe(6);
    expect(durakStrength(13)).toBe(13);
    const trump: Suit = "H";
    expect(durakBeats(C("S", 7), C("S", 6), trump)).toBe(true);
    expect(durakBeats(C("S", 6), C("S", 6), trump)).toBe(false);
    expect(durakBeats(C("H", 6), C("S", 13), trump)).toBe(true);
    expect(durakBeats(C("H", 7), C("H", 6), trump)).toBe(true);
    expect(durakBeats(C("H", 6), C("H", 7), trump)).toBe(false);
    expect(durakBeats(C("D", 13), C("H", 6), trump)).toBe(false);
  });
});

// ── Свободная ячейка ──────────────────────────────────────────────────────

function freeCellState(overrides: Partial<ConstructorParameters<typeof FreeCellGame>[0]> = {}) {
  return {
    columns: Array.from({ length: 8 }, () => [] as Card[]),
    cells: [null, null, null, null] as (Card | null)[],
    foundations: Array.from({ length: 4 }, () => [] as Card[]),
    moves: 0,
    ...overrides,
  };
}

describe("Свободная ячейка", () => {
  it("раздача: 52 карты, четыре колонки по 7 и четыре по 6", () => {
    const game = FreeCellGame.deal(7);
    const sizes = game.columns.map((column) => column.length);
    expect(sizes.filter((n) => n === 7)).toHaveLength(4);
    expect(sizes.filter((n) => n === 6)).toHaveLength(4);
    expect(game.columns.flat()).toHaveLength(52);
    expect(new Set(ids(game.columns.flat())).size).toBe(52);
    expect(game.cells).toEqual([null, null, null, null]);
    expect(game.won).toBe(false);
  });

  it("в фундамент кладутся карты по возрастанию масти", () => {
    const game = new FreeCellGame(
      freeCellState({
        columns: [
          [C("S", 1)],
          [C("S", 2)],
          ...Array.from({ length: 6 }, () => [] as Card[]),
        ],
      }),
    );
    expect(game.canPlaceOnFoundation(C("S", 1))).toBe(true);
    expect(game.canPlaceOnFoundation(C("S", 2))).toBe(false);
    expect(game.moveToFoundation({ kind: "column", index: 0 })).toBe(true);
    expect(game.foundations[0].map((card) => card.id)).toEqual(["S1"]);
    expect(game.canPlaceOnFoundation(C("S", 2))).toBe(true);
    expect(game.moveToFoundation({ kind: "column", index: 1 })).toBe(true);
    expect(game.moves).toBe(2);
  });

  it("серия переносится только целиком и по правилам", () => {
    const game = new FreeCellGame(
      freeCellState({
        columns: [
          [C("S", 10), C("H", 9), C("S", 8)],
          [C("C", 10)],
          [C("C", 9)],
          ...Array.from({ length: 5 }, () => [] as Card[]),
        ],
      }),
    );
    expect(game.runFrom(0, 1)?.map((card) => card.id)).toEqual(["H9", "S8"]);
    expect(game.runFrom(0, 2)?.map((card) => card.id)).toEqual(["S8"]);
    // H9 на C10 (чёрная десятка) можно, S10 на C9 — нельзя.
    expect(game.moveRun(0, 1, 1)).toBe(true);
    expect(ids(game.columns[1])).toEqual(["C10", "H9", "S8"]);
    expect(ids(game.columns[0])).toEqual(["S10"]);
    expect(game.moveRun(0, 0, 2)).toBe(false);
  });

  it("суперход ограничен свободными ячейками и пустыми колонками", () => {
    const base = {
      columns: [
        [C("H", 12), C("S", 11), C("H", 10), C("S", 9)],
        [C("C", 13)],
        [C("S", 13)],
        [C("H", 13)],
        [C("D", 13)],
        [C("C", 2)],
        [C("D", 2)],
        [C("S", 4)],
      ],
      cells: [C("H", 2), C("D", 3), null, null] as (Card | null)[],
    };
    const game = new FreeCellGame(freeCellState(base));
    // 2 свободные ячейки, пустых колонок нет: переносим max 3 карты.
    expect(game.moveRun(0, 0, 1)).toBe(false);

    // Появилась пустая колонка — уже можно перенести 6.
    const game2 = new FreeCellGame(
      freeCellState({
        ...base,
        columns: base.columns.map((column, index) => (index === 7 ? [] : column)),
      }),
    );
    expect(game2.moveRun(0, 0, 1)).toBe(true);
    expect(game2.columns[1]).toHaveLength(5);
  });

  it("ячейки и возврат из фундамента работают", () => {
    const game = new FreeCellGame(
      freeCellState({
        columns: [[C("S", 2)], [C("H", 3)], ...Array.from({ length: 6 }, () => [] as Card[])],
        foundations: [[C("S", 1)], [], [], []],
      }),
    );
    expect(game.moveCellToCell(0, 1)).toBe(false); // ячейка пуста
    expect(game.moveToFoundation({ kind: "column", index: 0 })).toBe(true);
    expect(game.canPlaceOnFoundation(C("S", 10))).toBe(false);
    // Возврат двойки пик из фундамента на тройку червей.
    expect(game.moveFoundationToColumn(0, 1)).toBe(true);
    expect(ids(game.columns[1])).toEqual(["H3", "S2"]);
  });

  it("автоподбор не отправляет небезопасные карты", () => {
    const game = new FreeCellGame(
      freeCellState({
        columns: [[C("S", 1)], [C("H", 3)], ...Array.from({ length: 6 }, () => [] as Card[])],
        foundations: [[], [C("H", 1)], [], []],
      }),
    );
    // Туз пик — безопасно, тройка червей ждёт двойку.
    expect(game.autoFoundation()).toBe(1);
    expect(ids(game.foundations[0])).toEqual(["S1"]);
    expect(game.columns[1].map((card) => card.id)).toEqual(["H3"]);
  });

  it("undo возвращает состояние и счётчик ходов", () => {
    const game = new FreeCellGame(
      freeCellState({ columns: [[C("S", 1)], [], ...Array.from({ length: 6 }, () => [] as Card[])] }),
    );
    expect(game.moveToFoundation({ kind: "column", index: 0 })).toBe(true);
    expect(game.moves).toBe(1);
    expect(game.canUndo).toBe(true);
    expect(game.undo()).toBe(true);
    expect(game.foundations[0]).toHaveLength(0);
    expect(game.columns[0].map((card) => card.id)).toEqual(["S1"]);
    expect(game.moves).toBe(0);
    expect(game.undo()).toBe(false);
  });

  it("победа — все четыре фундамента по 13 карт", () => {
    const foundations = (["S", "H", "D", "C"] as Suit[]).map((suit) =>
      Array.from({ length: 13 }, (_, index) => C(suit, index + 1)),
    );
    const game = new FreeCellGame(freeCellState({ foundations }));
    expect(game.won).toBe(true);
  });
});

// ── Косынка ───────────────────────────────────────────────────────────────

function klondikeState(
  overrides: Partial<ConstructorParameters<typeof KlondikeGame>[0]> = {},
) {
  return {
    drawCount: 1 as const,
    columns: Array.from({ length: 7 }, () => ({ down: [] as Card[], up: [] as Card[] })),
    stock: [] as Card[],
    waste: [] as Card[],
    foundations: Array.from({ length: 4 }, () => [] as Card[]),
    moves: 0,
    ...overrides,
  };
}

describe("Косынка", () => {
  it("раздача по одной: 7 столбцов, открыта одна карта, в колоде 24", () => {
    const game = KlondikeGame.deal(1, 11);
    expect(game.columns.map((column) => column.down.length + column.up.length)).toEqual([
      1, 2, 3, 4, 5, 6, 7,
    ]);
    expect(game.columns.map((column) => column.down.length)).toEqual([0, 1, 2, 3, 4, 5, 6]);
    expect(game.columns.every((column) => column.up.length === 1)).toBe(true);
    expect(game.stock).toHaveLength(24);
    expect(game.waste).toHaveLength(0);
    expect(new Set(ids([...game.columns.flatMap((c) => [...c.down, ...c.up]), ...game.stock])).size).toBe(52);
  });

  it("сдача по одной и по три, пересдача колоды", () => {
    const one = KlondikeGame.deal(1, 5);
    const before = one.stock.length;
    expect(one.draw()).toBe(true);
    expect(one.stock).toHaveLength(before - 1);
    expect(one.waste).toHaveLength(1);

    const three = KlondikeGame.deal(3, 5);
    expect(three.draw()).toBe(true);
    expect(three.stock).toHaveLength(21);
    expect(three.waste).toHaveLength(3);

    const empty = new KlondikeGame(
      klondikeState({ stock: [], waste: [C("S", 1), C("H", 2), C("D", 3)] }),
    );
    expect(empty.draw()).toBe(true);
    expect(empty.waste).toHaveLength(0);
    expect(empty.stock.map((card) => card.id)).toEqual(["D3", "H2", "S1"]);

    const nothing = new KlondikeGame(klondikeState());
    expect(nothing.draw()).toBe(false);
  });

  it("на стол кладутся только чередующиеся цвета, на пустой — король", () => {
    const game = new KlondikeGame(
      klondikeState({
        columns: [
          { down: [], up: [C("S", 13)] },
          { down: [], up: [] },
          { down: [], up: [C("H", 9)] },
          { down: [], up: [] },
          { down: [], up: [] },
          { down: [], up: [] },
          { down: [], up: [] },
        ],
      }),
    );
    expect(game.canPlaceOnTableau(C("H", 12), 0)).toBe(true);
    expect(game.canPlaceOnTableau(C("C", 12), 0)).toBe(false);
    expect(game.canPlaceOnTableau(C("S", 12), 1)).toBe(false);
    expect(game.canPlaceOnTableau(C("S", 13), 1)).toBe(true);
    expect(game.canPlaceOnTableau(C("C", 8), 2)).toBe(true);
  });

  it("перенос серии и переворот нижней карты", () => {
    const game = new KlondikeGame(
      klondikeState({
        columns: [
          { down: [], up: [C("S", 13), C("H", 12), C("S", 11)] },
          { down: [], up: [C("C", 13)] },
        ],
      }),
    );
    expect(game.moveTableau(0, 1, 1)).toBe(true);
    expect(ids(game.columns[0].up)).toEqual(["S13"]);
    expect(ids(game.columns[1].up)).toEqual(["C13", "H12", "S11"]);

    const flip = new KlondikeGame(
      klondikeState({
        columns: [
          { down: [C("D", 5)], up: [C("H", 12)] },
          { down: [], up: [C("C", 13)] },
        ],
      }),
    );
    expect(flip.moveTableau(0, 0, 1)).toBe(true);
    expect(ids(flip.columns[0].down)).toEqual([]);
    expect(ids(flip.columns[0].up)).toEqual(["D5"]);
  });

  it("сброс и фундамент", () => {
    const game = new KlondikeGame(
      klondikeState({
        columns: [
          { down: [], up: [C("S", 13)] },
          { down: [], up: [C("H", 8)] },
        ],
        waste: [C("S", 1)],
      }),
    );
    expect(game.canPlaceOnFoundation(C("S", 1))).toBe(true);
    expect(game.moveToFoundation({ kind: "waste" })).toBe(true);
    expect(game.waste).toHaveLength(0);
    expect(game.foundations[0].map((card) => card.id)).toEqual(["S1"]);

    const toTable = new KlondikeGame(
      klondikeState({
        columns: [
          { down: [], up: [C("S", 13)] },
          { down: [], up: [] },
        ],
        waste: [C("H", 12)],
      }),
    );
    expect(toTable.moveWaste(0)).toBe(true);
    expect(ids(toTable.columns[0].up)).toEqual(["S13", "H12"]);
    expect(toTable.waste).toHaveLength(0);
  });

  it("автоподбор и undo", () => {
    const game = new KlondikeGame(
      klondikeState({
        columns: [
          { down: [], up: [C("S", 1)] },
          { down: [], up: [C("H", 1)] },
        ],
      }),
    );
    expect(game.autoFoundation()).toBe(2);
    expect(game.foundations[0].map((card) => card.id)).toEqual(["S1"]);
    expect(game.foundations[1].map((card) => card.id)).toEqual(["H1"]);
    expect(game.undo()).toBe(true);
    expect(game.foundations[1]).toHaveLength(0);
    expect(game.moves).toBe(1);
  });

  it("победа — все фундаменты собраны", () => {
    const foundations = (["S", "H", "D", "C"] as Suit[]).map((suit) =>
      Array.from({ length: 13 }, (_, index) => C(suit, index + 1)),
    );
    const game = new KlondikeGame(klondikeState({ foundations }));
    expect(game.won).toBe(true);
  });
});

// ── Сохранения ─────────────────────────────────────────────────────────

describe("Перетаскивание: предикаты допустимости", () => {
  it("свободная ячейка: canMoveRun учитывает стек, серию и ёмкость", () => {
    const game = new FreeCellGame(
      freeCellState({
        columns: [
          [C("S", 10), C("H", 9), C("C", 8)],
          [C("D", 11)],
          [C("H", 13)],
          [],
          [],
          [],
          [],
          [],
        ],
      }),
    );
    expect(game.canMoveRun(0, 0, 1)).toBe(true); // серия S10-H9-C8 на валете
    expect(game.canMoveRun(0, 0, 0)).toBe(false); // та же колонка
    expect(game.canMoveRun(0, 1, 2)).toBe(false); // H9 не серия и не встаёт на короля
    expect(game.canMoveRun(2, 0, 3)).toBe(true); // король на пустую колонку

    // Ёмкость суперхода: четыре свободные ячейки и одна пустая колонка —
    // унести можно не больше пяти карт.
    const packed = new FreeCellGame(
      freeCellState({
        columns: [
          [C("S", 10), C("H", 9), C("S", 8), C("H", 7), C("S", 6), C("H", 5)],
          [C("C", 2)],
          [C("D", 2)],
          [C("C", 3)],
          [C("D", 3)],
          [C("C", 4)],
          [C("D", 4)],
          [],
        ],
      }),
    );
    expect(packed.canMoveRun(0, 0, 7)).toBe(false); // шесть карт — сверх ёмкости
    expect(packed.canMoveRun(0, 1, 7)).toBe(true); // пять — впритык
  });

  it("косынка: canMoveTableau и canMoveWaste по правилам", () => {
    const game = new KlondikeGame(
      klondikeState({
        columns: [
          { down: [], up: [C("H", 13), C("S", 12)] },
          { down: [], up: [] },
          { down: [], up: [C("D", 13)] },
          { down: [], up: [] },
          { down: [], up: [] },
          { down: [], up: [] },
          { down: [], up: [] },
        ],
        waste: [C("H", 13)],
      }),
    );
    expect(game.canMoveTableau(0, 0, 1)).toBe(true); // K-Q на пустую колонку
    expect(game.canMoveTableau(0, 1, 2)).toBe(true); // Q на короля-бубну
    expect(game.canMoveTableau(0, 0, 2)).toBe(false); // K на K не встаёт
    expect(game.canMoveTableau(0, 1, 0)).toBe(false); // та же колонка
    expect(game.canMoveWaste(1)).toBe(true); // король на пустую
    expect(game.canMoveWaste(0)).toBe(false); // король не на даму
    expect(game.canMoveWaste(2)).toBe(false);

    const emptyWaste = new KlondikeGame(klondikeState());
    expect(emptyWaste.canMoveWaste(0)).toBe(false);
  });
});

describe("Пасьянсы: проверка сохранений", () => {
  it("принимает снимки реальных партий после сериализации", () => {
    const freeCell = FreeCellGame.deal(5);
    const klondike = KlondikeGame.deal(3, 9);
    expect(
      isValidFreeCellSave(JSON.parse(JSON.stringify(freeCell.snapshot()))),
    ).toBe(true);
    expect(
      isValidKlondikeSave(JSON.parse(JSON.stringify(klondike.snapshot()))),
    ).toBe(true);
  });

  it("отклоняет не-объекты и пустые данные", () => {
    expect(isValidFreeCellSave(null)).toBe(false);
    expect(isValidFreeCellSave({})).toBe(false);
    expect(isValidKlondikeSave(null)).toBe(false);
    expect(isValidKlondikeSave({})).toBe(false);
  });

  it("отклоняет снимки неверной формы", () => {
    // Свободная ячейка: восемь колонок, четыре ячейки, четыре фундамента.
    expect(isValidFreeCellSave(freeCellState({ columns: [] }))).toBe(false);
    expect(isValidFreeCellSave(freeCellState({ cells: [null, null, null] }))).toBe(false);
    expect(
      isValidFreeCellSave(freeCellState({ foundations: [[]] })),
    ).toBe(false);
    // Косынка: drawCount только 1 или 3, столбцов ровно семь.
    expect(isValidKlondikeSave({ ...klondikeState(), drawCount: 2 })).toBe(false);
    expect(isValidKlondikeSave(klondikeState({ columns: [] }))).toBe(false);
    expect(
      isValidKlondikeSave(klondikeState({ foundations: [[]] })),
    ).toBe(false);
  });

  it("отклоняет битые карты и неверный счётчик ходов", () => {
    expect(
      isValidFreeCellSave({
        ...freeCellState(),
        columns: [[{ id: "S1", suit: "X", rank: 1 }]],
      }),
    ).toBe(false);
    expect(isValidKlondikeSave({ ...klondikeState(), moves: Number.NaN })).toBe(false);
    expect(isValidFreeCellSave({ ...freeCellState(), moves: Infinity })).toBe(false);
  });
});
