// Дурак (подкидной, два игрока) — движок без DOM.
//
// Правила (Pagat, «Podkidnoy Durak»): колода 36 карт, по 6 на руку, козырь —
// нижняя карта колоды. Атакующий кладёт карту, защищающийся бьёт старшей
// картой той же масти или козырем (козырь бьётся только старшим козырем).
// Подкидывать можно только достоинства, уже лежащие на столе, всего до 6
// карт за кон. Защищающийся может «взять» — тогда все карты со стола уходят
// ему в руку. После кона игроки добирают до 6: сначала атакующий, потом
// защищающийся. Роли меняются. Кто первым остался без карт при пустой
// колоде — победил, второй — «дурак». Возможна ничья, если опустели оба.

import {
  durakBeats,
  durakStrength,
  isCard,
  isCardArray,
  isRed,
  makeDurakDeck,
  mulberry32,
  shuffle,
  type Card,
  type Suit,
} from "./cards";

export const DURAK_MAX_TABLE = 6;
export const DURAK_HAND_SIZE = 6;

export type DurakPhase = "attack" | "defend" | "over";
export type DurakWinner = 0 | 1 | "draw";

export interface DurakTablePair {
  attack: Card;
  defense: Card | null;
}

export interface DurakSnapshot {
  version: 1;
  stock: Card[];
  trump: Suit;
  hands: [Card[], Card[]];
  table: DurakTablePair[];
  attacker: 0 | 1;
  phase: DurakPhase;
  winner: DurakWinner | null;
  discard: number;
  message: string;
}

function cardCopy(card: Card): Card {
  return { id: card.id, suit: card.suit, rank: card.rank };
}

function cloneHand(hand: readonly Card[]): Card[] {
  return hand.map(cardCopy);
}

/** Сортировка для показа: козыри справа, внутри — по силе. */
export function sortHand(hand: readonly Card[], trump: Suit): Card[] {
  return hand.slice().sort((a, b) => {
    const at = a.suit === trump ? 1 : 0;
    const bt = b.suit === trump ? 1 : 0;
    if (at !== bt) return at - bt;
    if (a.suit !== b.suit) return a.suit.localeCompare(b.suit);
    return durakStrength(a.rank) - durakStrength(b.rank);
  });
}

function lowestTrump(hand: readonly Card[], trump: Suit): Card | null {
  let best: Card | null = null;
  for (const card of hand) {
    if (card.suit !== trump) continue;
    if (!best || durakStrength(card.rank) < durakStrength(best.rank)) best = card;
  }
  return best;
}

function canDefendCard(card: Card, attack: Card, trump: Suit): boolean {
  return durakBeats(card, attack, trump);
}

export class DurakGame {
  stock: Card[];
  trump: Suit;
  hands: [Card[], Card[]];
  table: DurakTablePair[];
  attacker: 0 | 1;
  phase: DurakPhase;
  winner: DurakWinner | null;
  discard: number;
  message: string;

  constructor(state: DurakSnapshot) {
    this.stock = state.stock.map(cardCopy);
    this.trump = state.trump;
    this.hands = [cloneHand(state.hands[0]), cloneHand(state.hands[1])];
    this.table = state.table.map((pair) => ({
      attack: cardCopy(pair.attack),
      defense: pair.defense ? cardCopy(pair.defense) : null,
    }));
    this.attacker = state.attacker;
    this.phase = state.phase;
    this.winner = state.winner;
    this.discard = state.discard;
    this.message = state.message;
  }

  static deal(seed = Date.now()): DurakGame {
    const deck = shuffle(makeDurakDeck(), mulberry32(seed));
    // Низ колоды — козырь. Массив хранит колоду снизу вверх: stock[0] —
    // открытый козырь, pop() берёт верхнюю карту, поэтому козырь вскрывается
    // последним.
    const trumpCard = deck[0];
    const hands: [Card[], Card[]] = [[], []];
    let next = 1;
    for (let i = 0; i < DURAK_HAND_SIZE; i++) hands[0].push(deck[next++]);
    for (let i = 0; i < DURAK_HAND_SIZE; i++) hands[1].push(deck[next++]);
    const stock = [trumpCard, ...deck.slice(next)];

    const low0 = lowestTrump(hands[0], trumpCard.suit);
    const low1 = lowestTrump(hands[1], trumpCard.suit);
    let attacker: 0 | 1 = 0;
    if (low0 && low1) {
      attacker =
        durakStrength(low0.rank) <= durakStrength(low1.rank) ? 0 : 1;
    } else if (low1) {
      attacker = 1;
    }

    return new DurakGame({
      version: 1,
      stock,
      trump: trumpCard.suit,
      hands,
      table: [],
      attacker,
      phase: "attack",
      winner: null,
      discard: 0,
      message: "Ходите: выберите карту для атаки.",
      // козырь-карта остаётся в колоде — берётся последней
    });
  }

  get trumpCard(): Card | null {
    return this.stock[0] ?? null;
  }

  get over(): boolean {
    return this.phase === "over";
  }

  get humanAttacks(): boolean {
    return this.attacker === 0;
  }

  get stockCount(): number {
    return this.stock.length;
  }

  /** Карта, которую сейчас нужно побить, либо null. */
  get pendingAttack(): DurakTablePair | null {
    if (this.phase !== "defend") return null;
    for (let i = this.table.length - 1; i >= 0; i--) {
      if (!this.table[i].defense) return this.table[i];
    }
    return null;
  }

  /** Достоинства, которыми можно подкидывать (пусто — стол пуст). */
  attackRanks(): number[] {
    const ranks = new Set<number>();
    for (const pair of this.table) {
      ranks.add(pair.attack.rank);
      if (pair.defense) ranks.add(pair.defense.rank);
    }
    return [...ranks].sort((a, b) => a - b);
  }

  canAttack(card: Card, player: 0 | 1): boolean {
    if (this.phase !== "attack" && this.phase !== "defend") return false;
    if (this.phase === "defend") return false;
    if (player !== this.attacker) return false;
    if (this.table.length >= DURAK_MAX_TABLE) return false;
    if (this.table.length === 0) return true;
    return this.attackRanks().includes(card.rank);
  }

  /** Можно ли подкинуть ещё хоть что-то (для кнопки «Бито»). */
  canAddAttack(player: 0 | 1): boolean {
    if (player !== this.attacker) return false;
    if (this.phase !== "attack") return false;
    if (this.table.length === 0) return true;
    if (this.table.length >= DURAK_MAX_TABLE) return false;
    const ranks = this.attackRanks();
    return this.hands[player].some((card) => ranks.includes(card.rank));
  }

  canDefendWith(card: Card, player: 0 | 1): boolean {
    if (this.phase !== "defend") return false;
    if (player === this.attacker) return false;
    const pair = this.pendingAttack;
    if (!pair) return false;
    return canDefendCard(card, pair.attack, this.trump);
  }

  private removeFromHand(player: 0 | 1, cardId: string): Card | null {
    const hand = this.hands[player];
    const index = hand.findIndex((card) => card.id === cardId);
    if (index < 0) return null;
    return hand.splice(index, 1)[0];
  }

  /** Ход атакующего. Возвращает false, если ход недопустим. */
  attack(cardId: string): boolean {
    if (this.phase !== "attack") return false;
    const card = this.hands[this.attacker].find((item) => item.id === cardId);
    if (!card || !this.canAttack(card, this.attacker)) return false;
    this.removeFromHand(this.attacker, cardId);
    this.table.push({ attack: card, defense: null });
    this.phase = "defend";
    this.message =
      this.attacker === 0
        ? "Ваша карта на столе. Соперник отбивается."
        : "Соперник атакует. Побейте карту или возьмите.";
    return true;
  }

  /** Защита от последней непобитой карты. */
  defend(cardId: string): boolean {
    const pair = this.pendingAttack;
    if (!pair) return false;
    const defender = (1 - this.attacker) as 0 | 1;
    const card = this.hands[defender].find((item) => item.id === cardId);
    if (!card || !canDefendCard(card, pair.attack, this.trump)) return false;
    this.removeFromHand(defender, cardId);
    pair.defense = card;
    this.message = this.attacker === 0 ? "Соперник отбился." : "Вы отбились.";

    if (this.table.every((item) => item.defense)) {
      this.phase = "attack";
      if (!this.canAddAttack(this.attacker)) {
        this.bito();
      } else {
        this.message =
          this.attacker === 0
            ? "Можно подкинуть карту того же достоинства или сказать «Бито»."
            : "Соперник может подкинуть карту.";
      }
    }
    return true;
  }

  /** Защищающийся забирает все карты со стола. */
  take(): boolean {
    if (this.phase !== "defend") return false;
    const defender = (1 - this.attacker) as 0 | 1;
    for (const pair of this.table) {
      this.hands[defender].push(pair.attack);
      if (pair.defense) this.hands[defender].push(pair.defense);
    }
    this.table = [];
    this.message =
      defender === 0 ? "Вы взяли карты." : "Соперник взял карты.";
    this.finishBout(defender);
    return true;
  }

  /** Атакующий закончил кон — карты со стола в сброс. */
  bito(): boolean {
    if (this.phase !== "attack") return false;
    if (this.table.length === 0) return false;
    if (this.table.some((pair) => !pair.defense)) return false;
    const cards = this.table.length * 2;
    this.discard += cards;
    this.table = [];
    this.message = "Бито.";
    this.finishBout((1 - this.attacker) as 0 | 1);
    return true;
  }

  private refill(player: 0 | 1): void {
    const hand = this.hands[player];
    while (hand.length < DURAK_HAND_SIZE && this.stock.length > 0) {
      hand.push(this.stock.pop()!);
    }
  }

  private finishBout(nextAttacker: 0 | 1): void {
    // Добор: сначала атакующий, затем защищающийся.
    this.refill(this.attacker);
    this.refill(nextAttacker);
    this.attacker = nextAttacker;

    if (this.stock.length === 0) {
      const humanEmpty = this.hands[0].length === 0;
      const aiEmpty = this.hands[1].length === 0;
      if (humanEmpty && aiEmpty) {
        this.winner = "draw";
        this.phase = "over";
        this.message = "Ничья: оба остались без карт.";
        return;
      }
      if (humanEmpty) {
        this.winner = 0;
        this.phase = "over";
        this.message = "Победа! Соперник остался в дураках.";
        return;
      }
      if (aiEmpty) {
        this.winner = 1;
        this.phase = "over";
        this.message = "Вы проиграли: остались в дураках.";
        return;
      }
    }

    this.phase = "attack";
    this.message =
      this.attacker === 0
        ? "Ваш ход. Выберите карту для атаки."
        : "Ход соперника.";
  }

  // ── ИИ ────────────────────────────────────────────────────────────────

  /** Какая карта соперника побьёт данную при минимальных потерях. */
  private aiDefenseCard(): Card | null {
    const pair = this.pendingAttack;
    if (!pair) return null;
    const hand = this.hands[1];
    const options = hand.filter((card) => canDefendCard(card, pair.attack, this.trump));
    if (options.length === 0) return null;
    options.sort((a, b) => {
      const at = a.suit === this.trump ? 1 : 0;
      const bt = b.suit === this.trump ? 1 : 0;
      if (at !== bt) return at - bt;
      return durakStrength(a.rank) - durakStrength(b.rank);
    });
    return options[0];
  }

  /** Карта для атаки/подкидывания: младшая не-козырь, если можно. */
  private aiAttackCard(): Card | null {
    if (!this.canAddAttack(1)) return null;
    const ranks = this.table.length === 0 ? null : this.attackRanks();
    const candidates = this.hands[1].filter(
      (card) => ranks === null || ranks.includes(card.rank),
    );
    if (candidates.length === 0) return null;
    candidates.sort((a, b) => {
      const at = a.suit === this.trump ? 1 : 0;
      const bt = b.suit === this.trump ? 1 : 0;
      if (at !== bt) return at - bt;
      return durakStrength(a.rank) - durakStrength(b.rank);
    });
    return candidates[0];
  }

  /** Один шаг ИИ. true, если ИИ что-то сделал. */
  aiStep(): boolean {
    if (this.phase === "over") return false;
    if (this.attacker === 1) {
      if (this.phase === "attack") {
        const card = this.aiAttackCard();
        if (card) return this.attack(card.id);
        if (this.table.length > 0) return this.bito();
        return false;
      }
      if (this.phase === "defend") {
        // Сюда ИИ-атакующий попасть не должен, но на всякий случай.
        return false;
      }
    } else {
      // Человек атакует, ИИ защищается.
      if (this.phase === "defend") {
        const card = this.aiDefenseCard();
        if (card) return this.defend(card.id);
        return this.take();
      }
      if (this.phase === "attack") {
        // Человек может подкинуть; ИИ ждёт.
        return false;
      }
    }
    return false;
  }

  // ── Сериализация ──────────────────────────────────────────────────────

  toJSON(): DurakSnapshot {
    return {
      version: 1,
      stock: this.stock.map(cardCopy),
      trump: this.trump,
      hands: [cloneHand(this.hands[0]), cloneHand(this.hands[1])],
      table: this.table.map((pair) => ({
        attack: cardCopy(pair.attack),
        defense: pair.defense ? cardCopy(pair.defense) : null,
      })),
      attacker: this.attacker,
      phase: this.phase,
      winner: this.winner,
      discard: this.discard,
      message: this.message,
    };
  }
}

export function isValidDurakSave(value: unknown): value is DurakSnapshot {
  if (!value || typeof value !== "object") return false;
  const save = value as Partial<DurakSnapshot>;
  if (save.version !== 1) return false;
  if (!isCardArray(save.stock)) return false;
  if (save.trump !== "S" && save.trump !== "H" && save.trump !== "D" && save.trump !== "C") {
    return false;
  }
  if (!Array.isArray(save.hands) || save.hands.length !== 2) return false;
  if (!isCardArray(save.hands[0]) || !isCardArray(save.hands[1])) return false;
  if (!Array.isArray(save.table)) return false;
  for (const pair of save.table) {
    if (!pair || typeof pair !== "object") return false;
    if (!isCard(pair.attack)) return false;
    if (pair.defense !== null && !isCard(pair.defense)) return false;
  }
  if (save.attacker !== 0 && save.attacker !== 1) return false;
  if (save.phase !== "attack" && save.phase !== "defend" && save.phase !== "over") {
    return false;
  }
  if (
    save.winner !== null &&
    save.winner !== 0 &&
    save.winner !== 1 &&
    save.winner !== "draw"
  ) {
    return false;
  }
  return typeof save.discard === "number" && typeof save.message === "string";
}

/** Масть козыря для подписи в интерфейсе. */
export function trumpName(suit: Suit): string {
  const names: Record<Suit, string> = {
    S: "пики",
    H: "черви",
    D: "бубны",
    C: "трефы",
  };
  return names[suit];
}

/** Небольшой помощник для интерфейса: красная ли масть. */
export function isTrumpCard(card: Card, trump: Suit): boolean {
  return card.suit === trump;
}

export { isRed };
