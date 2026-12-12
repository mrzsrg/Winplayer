// Карты — общая модель для всех встроенных игр: масть, достоинство,
// колода, перемешивание и маленькие предикаты. Без DOM: этим пользуются и
// движки (src/solitaire.ts, src/durak.ts), и интерфейс (src/cards-ui.ts).

export type Suit = "S" | "H" | "D" | "C";

/** Достоинство: 1 — туз, 11 — валет, 12 — дама, 13 — король. */
export interface Card {
  /** Уникальный id в пределах колоды: "S1", "H13" и т. п. */
  id: string;
  suit: Suit;
  rank: number;
}

export const SUITS: readonly Suit[] = ["S", "H", "D", "C"];
export const RANKS: readonly number[] = Array.from({ length: 13 }, (_, i) => i + 1);

const SUIT_SYMBOLS: Record<Suit, string> = {
  S: "♠",
  H: "♥",
  D: "♦",
  C: "♣",
};

const RANK_LABELS: Record<number, string> = {
  1: "A",
  11: "J",
  12: "Q",
  13: "K",
};

export function rankLabel(rank: number): string {
  return RANK_LABELS[rank] ?? String(rank);
}

export function suitSymbol(suit: Suit): string {
  return SUIT_SYMBOLS[suit];
}

export function isRed(card: Card): boolean {
  return card.suit === "H" || card.suit === "D";
}

/** Полная колода (по умолчанию 52 карты). Для дурака используйте
 * makeDurakDeck: там 36 карт от шестёрки до туза. */
export function makeDeck(minRank = 1, maxRank = 13): Card[] {
  const ranks = RANKS.filter((r) => r >= minRank && r <= maxRank);
  return makeDeckFromRanks(ranks);
}

export function makeDeckFromRanks(ranks: readonly number[]): Card[] {
  const deck: Card[] = [];
  for (const suit of SUITS) {
    for (const rank of ranks) {
      deck.push({ id: `${suit}${rank}`, suit, rank });
    }
  }
  return deck;
}

/** 36-карточная колода дурака: 6..10, J, Q, K, A. */
export function makeDurakDeck(): Card[] {
  return makeDeckFromRanks([6, 7, 8, 9, 10, 11, 12, 13, 1]);
}

/** Детерминированный генератор для тестов и «раздачи по номеру». */
export function mulberry32(seed: number): () => number {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

export function shuffle<T>(items: readonly T[], rng: () => number = Math.random): T[] {
  const result = items.slice();
  for (let i = result.length - 1; i > 0; i--) {
    const j = Math.floor(rng() * (i + 1));
    [result[i], result[j]] = [result[j], result[i]];
  }
  return result;
}

export function cardName(card: Card): string {
  return `${rankLabel(card.rank)}${suitSymbol(card.suit)}`;
}

/** lower можно положить на upper: на единицу меньше и другой цвет. */
export function canStack(upper: Card, lower: Card): boolean {
  return lower.rank === upper.rank - 1 && isRed(upper) !== isRed(lower);
}

/** Проверка, что массив карт — корректная нисходящая последовательность
 * через цвет (сверху вниз). */
export function isAlternatingRun(cards: readonly Card[]): boolean {
  for (let i = 0; i + 1 < cards.length; i++) {
    if (!canStack(cards[i], cards[i + 1])) return false;
  }
  return true;
}

/** Сила карты в дураке: 6..10, J=11, Q=12, K=13, A=14. */
export function durakStrength(rank: number): number {
  return rank === 1 ? 14 : rank;
}

/** Может ли defense побить attack в дураке. */
export function durakBeats(defense: Card, attack: Card, trump: Suit): boolean {
  const dTrump = defense.suit === trump;
  const aTrump = attack.suit === trump;
  if (dTrump && !aTrump) return true;
  if (!dTrump && aTrump) return false;
  if (defense.suit !== attack.suit) return false;
  return durakStrength(defense.rank) > durakStrength(attack.rank);
}

/** Структурная проверка карты — для чтения сохранений. */
export function isCard(value: unknown): value is Card {
  if (!value || typeof value !== "object") return false;
  const card = value as Partial<Card>;
  return (
    typeof card.id === "string" &&
    (card.suit === "S" || card.suit === "H" || card.suit === "D" || card.suit === "C") &&
    typeof card.rank === "number" &&
    Number.isInteger(card.rank) &&
    card.rank >= 1 &&
    card.rank <= 13
  );
}

export function isCardArray(value: unknown): value is Card[] {
  return Array.isArray(value) && value.every(isCard);
}
