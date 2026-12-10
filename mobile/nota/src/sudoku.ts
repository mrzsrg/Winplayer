// Судоку — ядро игры без DOM: генерация, решатель, состояние партии.
// По образцу nota.ts — чистые функции и класс, всё покрыто тестами
// (tests/sudoku.test.ts). здесь нет ни элемента, ни таймера: UI (sudoku-ui.ts)
// только рисует состояние и шлёт ходы.

export type Difficulty = "easy" | "medium" | "hard";

export type SudokuStatus = "playing" | "paused" | "lost" | "won";

/** Результат ввода цифры в выделенную клетку — для подсветки в UI. */
export type InputResult =
  | "correct" // верная цифра
  | "wrong" // неверная цифра (ошибка засчитана)
  | "invalid" // ход отклонён (клетка-дана, игра не идёт, тот же цифра)
  | "note-on" // поставлена пометка
  | "note-off"; // пометка снята

export interface SudokuSave {
  difficulty: Difficulty;
  puzzle: number[]; // даные (0 — пустая)
  solution: number[]; // полное решение
  cells: number[]; // текущее состояние
  notes: number[]; // пометки-кандидаты, битовая маска на клетку
  mistakes: number;
  elapsedMs: number;
  status: SudokuStatus;
}

// ── Геометрия доски ────────────────────────────────────────────────────────
// Индекс клетки i = row*9 + col. Блок — 3×3 квадрат.

export const ROW_OF: number[] = [];
export const COL_OF: number[] = [];
export const BOX_OF: number[] = [];
/** 27 «юнитов»: 9 строк, 9 столбцов, 9 блоков — по 9 клеток каждый. */
export const UNITS: number[][] = [];
/** Соседи клетки: все, с кем делит строку/столбец/блок (помимо самой). */
export const PEERS: number[][] = [];

for (let i = 0; i < 81; i++) {
  const r = (i / 9) | 0;
  const c = i % 9;
  ROW_OF[i] = r;
  COL_OF[i] = c;
  BOX_OF[i] = ((r / 3) | 0) * 3 + ((c / 3) | 0);
}
for (let r = 0; r < 9; r++) {
  UNITS.push(Array.from({ length: 9 }, (_, c) => r * 9 + c));
}
for (let c = 0; c < 9; c++) {
  UNITS.push(Array.from({ length: 9 }, (_, r) => r * 9 + c));
}
for (let b = 0; b < 3; b++) {
  for (let k = 0; k < 3; k++) {
    const unit: number[] = [];
    for (let dr = 0; dr < 3; dr++) {
      for (let dc = 0; dc < 3; dc++) {
        unit.push((b * 3 + dr) * 9 + (b * 3 + dc));
      }
    }
    UNITS.push(unit);
  }
}
for (let i = 0; i < 81; i++) {
  const peers = new Set<number>();
  for (const unit of UNITS) {
    if (unit.includes(i)) {
      for (const j of unit) {
        if (j !== i) peers.add(j);
      }
    }
  }
  PEERS[i] = Array.from(peers);
}

function shuffle<T>(list: T[]): T[] {
  const a = list.slice();
  for (let i = a.length - 1; i > 0; i--) {
    const j = (Math.random() * (i + 1)) | 0;
    [a[i], a[j]] = [a[j], a[i]];
  }
  return a;
}

function popcount(mask: number): number {
  let n = 0;
  while (mask) {
    mask &= mask - 1;
    n++;
  }
  return n;
}

/** Индекс младшего установленного бита (0..8) → цифра 1..9. */
function lowBitDigit(mask: number): number {
  return 31 - Math.clz32(mask & -mask); // позиция бита + 1
}

// ── Генерация ──────────────────────────────────────────────────────────────

function canPlace(g: Int8Array, i: number, d: number): boolean {
  const r = ROW_OF[i];
  const c = COL_OF[i];
  for (let k = 0; k < 9; k++) {
    if (g[r * 9 + k] === d) return false;
    if (g[k * 9 + c] === d) return false;
  }
  const br = ((r / 3) | 0) * 3;
  const bc = ((c / 3) | 0) * 3;
  for (let dr = 0; dr < 3; dr++) {
    for (let dc = 0; dc < 3; dc++) {
      if (g[(br + dr) * 9 + (bc + dc)] === d) return false;
    }
  }
  return true;
}

/** Заполняет все пустые клетки бэктрекингом со случайным порядком цифр. */
function fillEmpty(g: Int8Array): boolean {
  let i = 0;
  while (i < 81 && g[i] !== 0) i++;
  if (i === 81) return true;
  for (const d of shuffle([1, 2, 3, 4, 5, 6, 7, 8, 9])) {
    if (canPlace(g, i, d)) {
      g[i] = d;
      if (fillEmpty(g)) return true;
      g[i] = 0;
    }
  }
  return false;
}

/** Случайный полный корректный борд: три диагональных блока (независимые)
 *заполняются случайными перестановками, остаток доискивается бэктрекингом. */
export function generateSolution(): number[] {
  const g = new Int8Array(81);
  for (let b = 0; b < 3; b++) {
    const digits = shuffle([1, 2, 3, 4, 5, 6, 7, 8, 9]);
    let k = 0;
    for (let r = 0; r < 3; r++) {
      for (let c = 0; c < 3; c++) {
        g[(b * 3 + r) * 9 + (b * 3 + c)] = digits[k++];
      }
    }
  }
  fillEmpty(g);
  return Array.from(g);
}

/** Считает решения boards до `limit` (ранний выход — для проверки
 *единственности). Битовые маски строк/столбцов/блоков + MRV (клетка с
 *наименьшим числом кандидатов) — быстро даже для «дырявых» бордов. */
export function countSolutions(board: ArrayLike<number>, limit = 2): number {
  const g = Int8Array.from(board as ArrayLike<number>);
  const rowMask = new Uint16Array(9);
  const colMask = new Uint16Array(9);
  const boxMask = new Uint16Array(9);
  const empties: number[] = [];
  for (let i = 0; i < 81; i++) {
    const v = g[i];
    if (v === 0) {
      empties.push(i);
      continue;
    }
    const bit = 1 << (v - 1);
    rowMask[ROW_OF[i]] |= bit;
    colMask[COL_OF[i]] |= bit;
    boxMask[BOX_OF[i]] |= bit;
  }

  let count = 0;
  const search = (): void => {
    if (count >= limit) return;
    // MRV: ищем пустую клетку с минимумом кандидатов.
    let best = -1;
    let bestMask = 0;
    let bestPop = 10;
    for (const i of empties) {
      if (g[i] !== 0) continue;
      const used =
        rowMask[ROW_OF[i]] | colMask[COL_OF[i]] | boxMask[BOX_OF[i]];
      const mask = (~used) & 0x1ff;
      if (mask === 0) return; // тупик
      const pop = popcount(mask);
      if (pop < bestPop) {
        bestPop = pop;
        best = i;
        bestMask = mask;
        if (pop === 1) break;
      }
    }
    if (best === -1) {
      count++; // пустых клеток не осталось — решение найдено
      return;
    }
    let mask = bestMask;
    while (mask) {
      const bit = mask & -mask;
      mask ^= bit;
      const d = lowBitDigit(bit);
      g[best] = d;
      rowMask[ROW_OF[best]] |= bit;
      colMask[COL_OF[best]] |= bit;
      boxMask[BOX_OF[best]] |= bit;
      search();
      g[best] = 0;
      rowMask[ROW_OF[best]] &= ~bit;
      colMask[COL_OF[best]] &= ~bit;
      boxMask[BOX_OF[best]] &= ~bit;
      if (count >= limit) return;
    }
  };

  search();
  return count;
}

/** Целевое число даных по сложности: меньше даных — труднее. */
const CLUE_TARGETS: Record<Difficulty, number> = {
  easy: 40,
  medium: 32,
  hard: 26,
};

/** Выколоть дырки из полного борда, сохранив единственное решение. */
function digHoles(solution: number[], targetClues: number): number[] {
  const puzzle = solution.slice();
  let clues = 81;
  for (const i of shuffle(Array.from({ length: 81 }, (_, k) => k))) {
    if (clues <= targetClues) break;
    const saved = puzzle[i];
    puzzle[i] = 0;
    if (countSolutions(puzzle, 2) === 1) {
      clues--;
    } else {
      puzzle[i] = saved;
    }
  }
  return puzzle;
}

export interface GeneratedPuzzle {
  puzzle: number[];
  solution: number[];
}

export function generatePuzzle(difficulty: Difficulty): GeneratedPuzzle {
  const solution = generateSolution();
  const puzzle = digHoles(solution, CLUE_TARGETS[difficulty]);
  return { puzzle, solution };
}

// ── Подсказка ──────────────────────────────────────────────────────────────

export interface HintMove {
  cell: number;
  digit: number;
}

/** Ищет клетку, решаемую «очевидной» логикой: голая одиночка (один
 *кандидат) или спрятанная одиночка (цифра может встать лишь в одну клетку
 *юнита). Если выделена такая клетка — proposes её первой. Запасной вариант —
 *любая пустая клетка из решения. */
export function findHint(
  cells: ArrayLike<number>,
  solution: ArrayLike<number>,
  selected = -1,
): HintMove | null {
  // Кандидаты для пустых клеток по текущим введённым цифрам.
  const cand = new Int16Array(81);
  for (let i = 0; i < 81; i++) {
    if (cells[i] !== 0) continue;
    let used = 0;
    for (const p of PEERS[i]) {
      const v = cells[p];
      if (v !== 0) used |= 1 << (v - 1);
    }
    cand[i] = (~used) & 0x1ff;
  }

  // Голая одиночка.
  const obvious: HintMove[] = [];
  for (let i = 0; i < 81; i++) {
    if (cells[i] !== 0) continue;
    if (popcount(cand[i]) === 1) {
      obvious.push({ cell: i, digit: solution[i] });
    }
  }
  if (obvious.length > 0) {
    const sel = obvious.find((m) => m.cell === selected);
    return sel ?? obvious[0];
  }

  // Спрятанная одиночка: цифра d в юните встречается в единственной клетке.
  for (const unit of UNITS) {
    for (let d = 1; d <= 9; d++) {
      const bit = 1 << (d - 1);
      let spot = -1;
      let spots = 0;
      for (const i of unit) {
        if (cells[i] === 0 && (cand[i] & bit) !== 0) {
          spot = i;
          spots++;
          if (spots > 1) break;
        }
      }
      if (spots === 1) {
        return { cell: spot, digit: solution[spot] };
      }
    }
  }

  // Запасное: первая пустая клетка.
  for (let i = 0; i < 81; i++) {
    if (cells[i] === 0) return { cell: i, digit: solution[i] };
  }
  return null;
}

// ── Партия ─────────────────────────────────────────────────────────────────

interface UndoEntry {
  cell: number;
  prevValue: number;
  prevNotes: number;
}

export const MAX_MISTAKES = 3;

export class SudokuGame {
  readonly difficulty: Difficulty;
  readonly puzzle: number[];
  readonly solution: number[];
  cells: number[];
  notes: number[];
  mistakes = 0;
  elapsedMs = 0;
  status: SudokuStatus;
  selected = -1;
  notesMode = false;
  private history: UndoEntry[] = [];

  constructor(save: SudokuSave) {
    this.difficulty = save.difficulty;
    this.puzzle = save.puzzle.slice();
    this.solution = save.solution.slice();
    this.cells = save.cells.slice();
    this.notes = save.notes.slice();
    this.mistakes = save.mistakes;
    this.elapsedMs = save.elapsedMs;
    this.status = save.status;
  }

  static newGame(difficulty: Difficulty): SudokuGame {
    const { puzzle, solution } = generatePuzzle(difficulty);
    return new SudokuGame({
      difficulty,
      puzzle,
      solution,
      cells: puzzle.slice(),
      notes: new Array(81).fill(0),
      mistakes: 0,
      elapsedMs: 0,
      status: "playing",
    });
  }

  isGiven(cell: number): boolean {
    return this.puzzle[cell] !== 0;
  }

  select(cell: number): void {
    this.selected = cell;
  }

  private clearPeerNotes(cell: number, digit: number): void {
    const bit = 1 << (digit - 1);
    for (const p of PEERS[cell]) {
      this.notes[p] &= ~bit;
    }
  }

  private isComplete(): boolean {
    for (let i = 0; i < 81; i++) {
      if (this.cells[i] !== this.solution[i]) return false;
    }
    return true;
  }

  /** Ввод цифры в выделенную клетку. В режиме карандаша — пометка. */
  input(digit: number): InputResult {
    if (this.status !== "playing" || this.selected < 0) return "invalid";
    const cell = this.selected;
    if (this.isGiven(cell)) return "invalid";
    if (this.notesMode) return this.toggleNote(digit);

    const prev = this.cells[cell];
    if (prev === digit) return "invalid";
    this.history.push({ cell, prevValue: prev, prevNotes: this.notes[cell] });
    this.cells[cell] = digit;
    this.notes[cell] = 0;
    if (digit === this.solution[cell]) {
      this.clearPeerNotes(cell, digit);
      if (this.isComplete()) this.status = "won";
      return "correct";
    }
    this.mistakes++;
    if (this.mistakes >= MAX_MISTAKES) this.status = "lost";
    return "wrong";
  }

  /** Стереть выделенную клетку (не даную). */
  erase(): InputResult {
    if (this.status !== "playing" || this.selected < 0) return "invalid";
    const cell = this.selected;
    if (this.isGiven(cell)) return "invalid";
    if (this.cells[cell] === 0 && this.notes[cell] === 0) return "invalid";
    this.history.push({
      cell,
      prevValue: this.cells[cell],
      prevNotes: this.notes[cell],
    });
    this.cells[cell] = 0;
    this.notes[cell] = 0;
    return "correct";
  }

  /** Переключить пометку-кандидата в выделенной клетке. */
  toggleNote(digit: number): InputResult {
    if (this.status !== "playing" || this.selected < 0) return "invalid";
    const cell = this.selected;
    if (this.isGiven(cell)) return "invalid";
    if (this.cells[cell] !== 0) return "invalid"; // цифра уже стоит
    const bit = 1 << (digit - 1);
    const had = (this.notes[cell] & bit) !== 0;
    this.history.push({
      cell,
      prevValue: this.cells[cell],
      prevNotes: this.notes[cell],
    });
    this.notes[cell] = had ? this.notes[cell] & ~bit : this.notes[cell] | bit;
    return had ? "note-off" : "note-on";
  }

  /** Отменить последний ход (поле и пометки). Счётчик ошибок не возвращается:
   *иначе «3 ошибки» потеряли бы смысл — можно было бы перебирать наугад. */
  undo(): boolean {
    if (this.status !== "playing") return false;
    const entry = this.history.pop();
    if (!entry) return false;
    this.cells[entry.cell] = entry.prevValue;
    this.notes[entry.cell] = entry.prevNotes;
    this.selected = entry.cell;
    return true;
  }

  /** Подсказка: раскрывает клетку, решаемую очевидной логикой. Ошибкой не
   *считается и отменяема через undo. */
  hint(): HintMove | null {
    if (this.status !== "playing") return null;
    const move = findHint(this.cells, this.solution, this.selected);
    if (!move) return null;
    this.history.push({
      cell: move.cell,
      prevValue: this.cells[move.cell],
      prevNotes: this.notes[move.cell],
    });
    this.cells[move.cell] = move.digit;
    this.notes[move.cell] = 0;
    this.clearPeerNotes(move.cell, move.digit);
    this.selected = move.cell;
    if (this.isComplete()) this.status = "won";
    return move;
  }

  pause(): void {
    if (this.status === "playing") this.status = "paused";
  }

  resume(): void {
    if (this.status === "paused") this.status = "playing";
  }

  /** Спасение после проигрыша: обнулить ошибки, убрать неверные цифры,
   *продолжить игру. */
  rescue(): void {
    if (this.status !== "lost") return;
    for (let i = 0; i < 81; i++) {
      if (!this.isGiven(i) && this.cells[i] !== this.solution[i]) {
        this.cells[i] = 0;
      }
    }
    this.mistakes = 0;
    this.status = "playing";
  }

  /** Прибавить время (вызывается тикером UI, пока игра активна). */
  tick(deltaMs: number): void {
    if (this.status === "playing") {
      this.elapsedMs += deltaMs;
    }
  }

  toJSON(): SudokuSave {
    return {
      difficulty: this.difficulty,
      puzzle: this.puzzle.slice(),
      solution: this.solution.slice(),
      cells: this.cells.slice(),
      notes: this.notes.slice(),
      mistakes: this.mistakes,
      elapsedMs: this.elapsedMs,
      status: this.status,
    };
  }
}