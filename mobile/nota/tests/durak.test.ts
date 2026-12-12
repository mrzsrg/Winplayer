import { describe, expect, it } from "vitest";
import { durakStrength, type Card, type Suit } from "../src/cards";
import {
  DurakGame,
  isValidDurakSave,
  sortHand,
  type DurakSnapshot,
  type DurakTablePair,
} from "../src/durak";

function C(suit: Suit, rank: number): Card {
  return { id: `${suit}${rank}`, suit, rank };
}

function snap(overrides: Partial<DurakSnapshot> = {}): DurakSnapshot {
  return {
    version: 1,
    stock: [],
    trump: "H",
    hands: [[], []],
    table: [],
    attacker: 0,
    phase: "attack",
    winner: null,
    discard: 0,
    message: "",
    ...overrides,
  };
}

function pair(attack: Card, defense: Card | null = null): DurakTablePair {
  return { attack, defense };
}

function ids(cards: readonly Card[]): string[] {
  return cards.map((card) => card.id);
}

describe("Дурак: раздача", () => {
  it("36 карт, по 6 на руку, козырь — нижняя карта колоды", () => {
    for (let seed = 1; seed <= 20; seed++) {
      const game = DurakGame.deal(seed);
      expect(game.hands[0]).toHaveLength(6);
      expect(game.hands[1]).toHaveLength(6);
      expect(game.stock).toHaveLength(24);
      expect(game.trumpCard?.suit).toBe(game.trump);
      const all = [...game.hands[0], ...game.hands[1], ...game.stock];
      expect(new Set(ids(all)).size).toBe(36);
      expect(game.table).toHaveLength(0);
      expect(game.phase).toBe("attack");
    }
  });

  it("первым атакует игрок с младшим козырем", () => {
    for (let seed = 1; seed <= 30; seed++) {
      const game = DurakGame.deal(seed);
      const lowest = (hand: Card[]): number => {
        const trumps = hand.filter((card) => card.suit === game.trump);
        return trumps.length
          ? Math.min(...trumps.map((card) => durakStrength(card.rank)))
          : 99;
      };
      const a = lowest(game.hands[0]);
      const b = lowest(game.hands[1]);
      const expected = a <= b ? 0 : 1;
      expect(game.attacker).toBe(expected);
    }
  });

  it("рука сортируется: козыри справа", () => {
    const hand = [C("H", 7), C("S", 10), C("H", 6), C("D", 13), C("S", 6)];
    const sorted = sortHand(hand, "H");
    expect(sorted.slice(0, 3).every((card) => card.suit !== "H")).toBe(true);
    expect(sorted.slice(3).map((card) => card.id).sort()).toEqual(["H6", "H7"]);
  });
});

describe("Дурак: ходы", () => {
  it("атака, защита и добор после «Бито»", () => {
    const game = new DurakGame(
      snap({
        stock: [C("H", 6), C("D", 9), C("C", 9), C("S", 9)],
        hands: [[C("S", 6), C("H", 7)], [C("S", 7), C("H", 8)]],
        attacker: 0,
        phase: "attack",
      }),
    );
    expect(game.canAttack(C("S", 6), 0)).toBe(true);
    expect(game.attack("S6")).toBe(true);
    expect(game.phase).toBe("defend");
    expect(game.pendingAttack?.attack.id).toBe("S6");

    // ИИ бьёт младшей некозырной семёркой, а не козырем.
    expect(game.aiStep()).toBe(true);
    expect(game.table[0].defense?.id).toBe("S7");
    expect(game.phase).toBe("attack");
    expect(game.canAddAttack(0)).toBe(true);
    expect(game.bito()).toBe(true);

    expect(game.phase).toBe("attack");
    expect(game.attacker).toBe(1);
    expect(game.discard).toBe(2);
    // Добор: атакующий первым, затем защищающийся. Из колоды ушли все
    // оставшиеся карты — у человека 5 карт, у ИИ одна.
    expect(ids(game.hands[0])).toEqual(["H7", "S9", "C9", "D9", "H6"]);
    expect(ids(game.hands[1])).toEqual(["H8"]);
    expect(game.stock).toHaveLength(0);
  });

  it("защита: старшая той же масти или козырь", () => {
    const base = snap({
      hands: [[C("S", 7)], [C("S", 6)]],
      table: [pair(C("S", 6))],
      attacker: 1,
      phase: "defend",
    });
    const game = new DurakGame(base);
    expect(game.canDefendWith(C("S", 7), 0)).toBe(true);
    expect(game.canDefendWith(C("D", 7), 0)).toBe(false);
    expect(game.canDefendWith(C("S", 6), 0)).toBe(false);

    const trump = new DurakGame(
      snap({
        hands: [[C("H", 6), C("D", 7), C("H", 7)], []],
        table: [pair(C("S", 6))],
        attacker: 1,
        phase: "defend",
      }),
    );
    expect(trump.canDefendWith(C("H", 6), 0)).toBe(true);
    expect(trump.canDefendWith(C("D", 7), 0)).toBe(false);

    const higherTrump = new DurakGame(
      snap({
        hands: [[C("H", 7), C("H", 9)], []],
        table: [pair(C("H", 8))],
        attacker: 1,
        phase: "defend",
      }),
    );
    expect(higherTrump.canDefendWith(C("H", 7), 0)).toBe(false);
    expect(higherTrump.canDefendWith(C("H", 9), 0)).toBe(true);
  });

  it("подкидывать можно только достоинства со стола, всего до 6 карт", () => {
    const game = new DurakGame(
      snap({
        hands: [[C("S", 7), C("D", 9)], [C("S", 9)]],
        table: [pair(C("S", 6), C("H", 8))],
        attacker: 0,
        phase: "attack",
      }),
    );
    expect(game.attackRanks()).toEqual([6, 8]);
    expect(game.canAttack(C("S", 7), 0)).toBe(false);
    expect(game.canAttack(C("D", 9), 0)).toBe(false);
    // Семёрка пик не подходит по достоинству: на столе 6 и 8.
    expect(game.attack("S7")).toBe(false);
    // Меняем руку на подходящую семёрку того же стола нельзя, поэтому
    // проверим достоинство 8 отдельным состоянием.
    const eights = new DurakGame(
      snap({
        hands: [[C("S", 8), C("D", 9)], [C("S", 9)]],
        table: [pair(C("S", 6), C("H", 8))],
        attacker: 0,
        phase: "attack",
      }),
    );
    expect(eights.canAttack(C("S", 8), 0)).toBe(true);
    expect(eights.attack("S8")).toBe(true);
    expect(eights.table).toHaveLength(2);

    const full: DurakTablePair[] = [
      pair(C("S", 6), C("H", 6)),
      pair(C("S", 7), C("H", 7)),
      pair(C("S", 8), C("H", 8)),
      pair(C("S", 9), C("H", 9)),
      pair(C("S", 10), C("H", 10)),
      pair(C("S", 11), C("H", 11)),
    ];
    const sixth = new DurakGame(
      snap({
        hands: [[C("S", 6)], [C("H", 12)]],
        table: full,
        attacker: 0,
        phase: "attack",
      }),
    );
    expect(sixth.canAttack(C("S", 6), 0)).toBe(false);
    expect(sixth.canAddAttack(0)).toBe(false);
    expect(sixth.attack("S6")).toBe(false);
  });

  it("«Взять»: защищающийся забирает стол, роли меняются", () => {
    const game = new DurakGame(
      snap({
        stock: [C("H", 6), C("D", 9)],
        hands: [
          [C("S", 7), C("D", 10), C("C", 10), C("S", 10), C("D", 11), C("C", 11)],
          [],
        ],
        table: [pair(C("S", 6))],
        attacker: 1,
        phase: "defend",
      }),
    );
    expect(game.take()).toBe(true);
    expect(game.table).toHaveLength(0);
    expect(game.attacker).toBe(0);
    expect(game.phase).toBe("attack");
    expect(ids(game.hands[0])).toContain("S6");
    expect(game.hands[0]).toHaveLength(7);
    // ИИ (бывший атакующий) добирает первым.
    expect(ids(game.hands[1])).toEqual(["D9", "H6"]);
    expect(game.stock).toHaveLength(0);
  });

  it("победа: соперник остался с картами при пустой колоде", () => {
    const game = new DurakGame(
      snap({
        hands: [[C("S", 6)], [C("D", 7)]],
        attacker: 0,
        phase: "attack",
      }),
    );
    expect(game.attack("S6")).toBe(true);
    // ИИ не может побить шестёрку пик семёркой бубён — берёт.
    expect(game.aiStep()).toBe(true);
    expect(game.phase).toBe("over");
    expect(game.winner).toBe(0);
    expect(game.hands[0]).toHaveLength(0);
  });

  it("ничья: оба остались без карт", () => {
    const game = new DurakGame(
      snap({
        hands: [[C("S", 6)], [C("S", 7)]],
        attacker: 0,
        phase: "attack",
      }),
    );
    expect(game.attack("S6")).toBe(true);
    expect(game.aiStep()).toBe(true);
    expect(game.phase).toBe("over");
    expect(game.winner).toBe("draw");
    expect(game.table).toHaveLength(0);
  });

  it("ИИ атакует младшей некозырной картой", () => {
    const game = new DurakGame(
      snap({
        stock: [C("H", 6)],
        hands: [[C("D", 9)], [C("H", 7), C("D", 8)]],
        attacker: 1,
        phase: "attack",
      }),
    );
    expect(game.aiStep()).toBe(true);
    expect(game.table).toHaveLength(1);
    expect(game.table[0].attack.id).toBe("D8");
    expect(game.phase).toBe("defend");
  });

  it("ИИ защищается младшей подходящей некозырной картой", () => {
    const game = new DurakGame(
      snap({
        hands: [[C("C", 9)], [C("H", 6), C("D", 10), C("S", 9)]],
        table: [pair(C("S", 6))],
        attacker: 0,
        phase: "defend",
      }),
    );
    expect(game.aiStep()).toBe(true);
    expect(game.table[0].defense?.id).toBe("S9");
  });

  it("ИИ не может побить — берёт карты", () => {
    const game = new DurakGame(
      snap({
        hands: [[C("S", 7)], [C("D", 10)]],
        table: [pair(C("S", 6))],
        attacker: 0,
        phase: "defend",
      }),
    );
    expect(game.aiStep()).toBe(true);
    expect(game.table).toHaveLength(0);
    expect(ids(game.hands[1])).toContain("S6");
  });
});

describe("Дурак: сохранение", () => {
  it("toJSON и восстановление сохраняют партию", () => {
    const game = DurakGame.deal(99);
    const save = JSON.parse(JSON.stringify(game.toJSON())) as unknown;
    expect(isValidDurakSave(save)).toBe(true);
    const restored = new DurakGame(save as DurakSnapshot);
    expect(restored.hands).toEqual(game.hands);
    expect(restored.stock).toEqual(game.stock);
    expect(restored.trump).toBe(game.trump);
    expect(restored.attacker).toBe(game.attacker);
  });

  it("валидация отвергает битые сохранения", () => {
    expect(isValidDurakSave(null)).toBe(false);
    expect(isValidDurakSave({})).toBe(false);
    expect(isValidDurakSave({ version: 2 })).toBe(false);
    expect(
      isValidDurakSave({
        ...snap(),
        hands: [[], []],
        stock: [{ id: "X1", suit: "X", rank: 1 }],
      }),
    ).toBe(false);
  });
});
