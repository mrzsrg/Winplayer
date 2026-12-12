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
  version?: number;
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

// ── Логическая сложность ─────────────────────────────────────────────────

export type LogicalRating = "singles" | "intermediate" | "advanced";

export interface LogicalResult {
  solved: boolean;
  rating: LogicalRating;
  usedLocked: boolean;
  usedPairs: boolean;
}

function isFull(g: Int8Array): boolean {
  for (let i = 0; i < 81; i++) {
    if (g[i] === 0) return false;
  }
  return true;
}

/**
 * Locked candidates: pointing (цифра в блоке держится одной строки/столбца)
 * и claiming (цифра в строке/столбце держится одного блока). Это первый
 * приём после одиночек, поэтому им и ограничивается «средний» уровень.
 */
function applyLockedCandidates(
  g: Int8Array,
  cand: Uint16Array,
  eliminate: (cell: number, bit: number) => boolean,
): boolean {
  let changed = false;

  // Pointing: блок → строка/столбец.
  for (let box = 0; box < 9; box++) {
    const unit = UNITS[18 + box];
    for (let d = 1; d <= 9; d++) {
      const bit = 1 << (d - 1);
      const spots: number[] = [];
      for (const i of unit) {
        if (g[i] === 0 && (cand[i] & bit) !== 0) spots.push(i);
      }
      if (spots.length < 2) continue;
      const row = ROW_OF[spots[0]];
      if (spots.every((i) => ROW_OF[i] === row)) {
        for (let c = 0; c < 9; c++) {
          const i = row * 9 + c;
          if (BOX_OF[i] !== box) changed = eliminate(i, bit) || changed;
        }
      }
      const col = COL_OF[spots[0]];
      if (spots.every((i) => COL_OF[i] === col)) {
        for (let r = 0; r < 9; r++) {
          const i = r * 9 + col;
          if (BOX_OF[i] !== box) changed = eliminate(i, bit) || changed;
        }
      }
    }
  }

  // Claiming: строка/столбец → блок.
  for (let row = 0; row < 9; row++) {
    for (let d = 1; d <= 9; d++) {
      const bit = 1 << (d - 1);
      const spots: number[] = [];
      for (let c = 0; c < 9; c++) {
        const i = row * 9 + c;
        if (g[i] === 0 && (cand[i] & bit) !== 0) spots.push(i);
      }
      if (spots.length < 2) continue;
      const box = BOX_OF[spots[0]];
      if (spots.every((i) => BOX_OF[i] === box)) {
        for (const i of UNITS[18 + box]) {
          if (ROW_OF[i] !== row) changed = eliminate(i, bit) || changed;
        }
      }
    }
  }
  for (let col = 0; col < 9; col++) {
    for (let d = 1; d <= 9; d++) {
      const bit = 1 << (d - 1);
      const spots: number[] = [];
      for (let r = 0; r < 9; r++) {
        const i = r * 9 + col;
        if (g[i] === 0 && (cand[i] & bit) !== 0) spots.push(i);
      }
      if (spots.length < 2) continue;
      const box = BOX_OF[spots[0]];
      if (spots.every((i) => BOX_OF[i] === box)) {
        for (const i of UNITS[18 + box]) {
          if (COL_OF[i] !== col) changed = eliminate(i, bit) || changed;
        }
      }
    }
  }

  return changed;
}

/** Голые пары: две клетки юнита с одинаковыми двумя кандидатами убирают
 * эти цифры из остальных клеток юнита. */
function applyNakedPairs(
  g: Int8Array,
  cand: Uint16Array,
  eliminate: (cell: number, bit: number) => boolean,
): boolean {
  let changed = false;
  for (const unit of UNITS) {
    const pairs: number[] = [];
    for (const i of unit) {
      if (g[i] === 0 && popcount(cand[i]) === 2) pairs.push(i);
    }
    for (let a = 0; a < pairs.length; a++) {
      for (let b = a + 1; b < pairs.length; b++) {
        const mask = cand[pairs[a]];
        if (cand[pairs[b]] !== mask) continue;
        for (const i of unit) {
          if (i === pairs[a] || i === pairs[b] || g[i] !== 0) continue;
          let bits = mask;
          while (bits) {
            const bit = bits & -bits;
            bits ^= bit;
            changed = eliminate(i, bit) || changed;
          }
        }
      }
    }
  }
  return changed;
}

/**
 * Решает партию только человеческими приёмами: голые/скрытые одиночки,
 * locked candidates и голые пары. Нужен не для игры, а чтобы честно
 * называть уровни сложности: «лёгкий» обязан решаться одиночками.
 */
export function solveLogically(board: ArrayLike<number>): LogicalResult {
  const g = Int8Array.from(board as ArrayLike<number>);
  const cand = new Uint16Array(81);
  let usedLocked = false;
  let usedPairs = false;
  let invalid = false;

  const recompute = (): void => {
    for (let i = 0; i < 81; i++) {
      if (g[i] !== 0) {
        cand[i] = 0;
        continue;
      }
      let used = 0;
      for (const p of PEERS[i]) {
        const v = g[p];
        if (v !== 0) used |= 1 << (v - 1);
      }
      cand[i] = (~used) & 0x1ff;
      if (cand[i] === 0) invalid = true;
    }
  };

  const place = (cell: number, digit: number): void => {
    g[cell] = digit;
  };
  const eliminate = (cell: number, bit: number): boolean => {
    if (g[cell] !== 0 || (cand[cell] & bit) === 0) return false;
    cand[cell] &= ~bit;
    if (cand[cell] === 0) invalid = true;
    return true;
  };

  recompute();
  let changed = true;
  while (!invalid && !isFull(g) && changed) {
    changed = false;

    // Голые одиночки.
    for (let i = 0; i < 81; i++) {
      if (g[i] === 0 && popcount(cand[i]) === 1) {
        place(i, lowBitDigit(cand[i]));
        recompute();
        changed = true;
        break;
      }
    }
    if (changed) continue;

    // Скрытые одиночки.
    outer: for (const unit of UNITS) {
      for (let d = 1; d <= 9; d++) {
        const bit = 1 << (d - 1);
        let spot = -1;
        let spots = 0;
        for (const i of unit) {
          if (g[i] === 0 && (cand[i] & bit) !== 0) {
            spot = i;
            spots++;
            if (spots > 1) break;
          }
        }
        if (spots === 1) {
          place(spot, d);
          recompute();
          changed = true;
          break outer;
        }
      }
    }
    if (changed) continue;

    if (applyLockedCandidates(g, cand, eliminate)) {
      usedLocked = true;
      changed = true;
      continue;
    }
    if (applyNakedPairs(g, cand, eliminate)) {
      usedPairs = true;
      changed = true;
    }
  }

  const solved = !invalid && isFull(g);
  const rating: LogicalRating = !solved
    ? "advanced"
    : usedLocked || usedPairs
      ? "intermediate"
      : "singles";
  return { solved, rating, usedLocked, usedPairs };
}

export function ratePuzzle(board: ArrayLike<number>): LogicalRating {
  return solveLogically(board).rating;
}

// ── Сложность и генерация ──────────────────────────────────────────────────

/** Целевое число даных по сложности: меньше даных — труднее. */
const CLUE_TARGETS: Record<Difficulty, number> = {
  easy: 40,
  medium: 32,
  hard: 24,
};

/** Какой логический уровень должен получиться у каждого уровня. */
const WANTED_RATING: Record<Difficulty, LogicalRating> = {
  easy: "singles",
  medium: "intermediate",
  hard: "advanced",
};

/**
 * Сколько раз пробовать генерацию. Вероятность попасть в нужный уровень у
 * одного выколотого борда высокая (лёгкий ≈ 61%, средний ≈ 18%, тяжёлый
 * ≈ 73%), поэтому 80 попыток практически всегда хватает. Генерация одной
 * партии занимает единицы миллисекунд — повтор дешевле, чем дотягивать
 * партию подсказками и получать почти заполненную доску.
 */
const MAX_ATTEMPTS = 80;

const RATING_RANK: Record<LogicalRating, number> = {
  singles: 0,
  intermediate: 1,
  advanced: 2,
};

export function generatePuzzle(difficulty: Difficulty): GeneratedPuzzle {
  const wanted = WANTED_RATING[difficulty];
  const wantedRank = RATING_RANK[wanted];
  let fallback: GeneratedPuzzle | null = null;
  let fallbackDistance = Number.POSITIVE_INFINITY;

  for (let attempt = 0; attempt < MAX_ATTEMPTS; attempt++) {
    const solution = generateSolution();
    const puzzle = digHoles(solution, CLUE_TARGETS[difficulty]);
    const rating = ratePuzzle(puzzle);

    if (rating === wanted) return { puzzle, solution };

    // Запоминаем партию, ближайшую по логическому уровню к желаемому.
    // Это страховка на крайне редкий случай, когда за 80 попыток точный
    // уровень так и не встретился: лучше отдать похожую партию, чем
    // зависнуть на генерации.
    const distance = Math.abs(RATING_RANK[rating] - wantedRank);
    if (distance < fallbackDistance) {
      fallbackDistance = distance;
      fallback = { puzzle, solution };
    }
  }

  if (fallback) return fallback;
  const solution = generateSolution();
  return { puzzle: solution.slice(), solution };
}

/** Сколько цифр ещё можно поставить правильно. Неверные цифры в клетках
 * не должны уменьшать счётчик на панели. */
export function remainingForDigit(
  cells: ArrayLike<number>,
  solution: ArrayLike<number>,
  digit: number,
): number {
  let placed = 0;
  for (let i = 0; i < 81; i++) {
    if (cells[i] === digit && solution[i] === digit) placed++;
  }
  return Math.max(0, 9 - placed);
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

interface NoteChange {
  cell: number;
  notes: number;
}

interface UndoEntry {
  cell: number;
  prevValue: number;
  prevNotes: number;
  /** Пометки соседей, стёртые верной цифрой: их нужно вернуть при отмене. */
  cleared: NoteChange[];
}

export const MAX_MISTAKES = 3;

const DIFFICULTIES: Difficulty[] = ["easy", "medium", "hard"];
const STATUSES: SudokuStatus[] = ["playing", "paused", "lost", "won"];

function isArray81(value: unknown): value is number[] {
  return Array.isArray(value) && value.length === 81;
}

/** Полное решение — каждая строка, столбец и блок содержат 1..9 ровно раз. */
function isValidFullSolution(solution: number[]): boolean {
  for (const unit of UNITS) {
    let mask = 0;
    for (const i of unit) {
      const value = solution[i];
      if (!Number.isInteger(value) || value < 1 || value > 9) return false;
      const bit = 1 << (value - 1);
      if ((mask & bit) !== 0) return false;
      mask |= bit;
    }
    if (mask !== 0x1ff) return false;
  }
  return true;
}

/**
 * Проверяет сохранение из localStorage. Битый или устаревший JSON не должен
 * ронять доску: лучше начать новую партию, чем показывать `undefined`.
 */
export function isValidSudokuSave(value: unknown): value is SudokuSave {
  if (!value || typeof value !== "object") return false;
  const save = value as Partial<SudokuSave>;

  if (save.version !== undefined && save.version !== 1) return false;
  if (!DIFFICULTIES.includes(save.difficulty as Difficulty)) return false;
  if (!STATUSES.includes(save.status as SudokuStatus)) return false;

  const { puzzle, solution, cells, notes } = save;
  if (
    !isArray81(puzzle) ||
    !isArray81(solution) ||
    !isArray81(cells) ||
    !isArray81(notes)
  ) {
    return false;
  }
  if (!isValidFullSolution(solution)) return false;
  if (!puzzle.some((value) => value !== 0)) return false;

  for (let i = 0; i < 81; i++) {
    const given = puzzle[i];
    const current = cells[i];
    const marks = notes[i];
    if (!Number.isInteger(given) || given < 0 || given > 9) return false;
    if (!Number.isInteger(current) || current < 0 || current > 9) return false;
    if (!Number.isInteger(marks) || marks < 0 || marks > 0x1ff) return false;
    if (given !== 0) {
      // Данные нельзя стереть или заменить, и на них не бывает пометок.
      if (given !== solution[i]) return false;
      if (current !== given) return false;
      if (marks !== 0) return false;
    }
    // В клетке не могут одновременно стоять цифра и пометки.
    if (current !== 0 && marks !== 0) return false;
  }

  const mistakes = save.mistakes;
  if (
    typeof mistakes !== "number" ||
    !Number.isInteger(mistakes) ||
    mistakes < 0 ||
    mistakes > MAX_MISTAKES
  ) {
    return false;
  }
  const elapsed = save.elapsedMs;
  if (
    typeof elapsed !== "number" ||
    !Number.isFinite(elapsed) ||
    elapsed < 0
  ) {
    return false;
  }

  return true;
}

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

  private clearPeerNotes(cell: number, digit: number): NoteChange[] {
    const bit = 1 << (digit - 1);
    const cleared: NoteChange[] = [];
    for (const p of PEERS[cell]) {
      if (this.notes[p] & bit) {
        cleared.push({ cell: p, notes: this.notes[p] });
        this.notes[p] &= ~bit;
      }
    }
    return cleared;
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
    const prevNotes = this.notes[cell];
    if (prev === digit) return "invalid";
    this.cells[cell] = digit;
    this.notes[cell] = 0;
    const correct = digit === this.solution[cell];
    const cleared = correct ? this.clearPeerNotes(cell, digit) : [];
    this.history.push({ cell, prevValue: prev, prevNotes, cleared });
    if (correct) {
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
      cleared: [],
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
      cleared: [],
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
    for (const change of entry.cleared) {
      this.notes[change.cell] = change.notes;
    }
    this.selected = entry.cell;
    return true;
  }

  /** Подсказка: раскрывает клетку, решаемую очевидной логикой. Ошибкой не
   *считается и отменяема через undo. */
  hint(): HintMove | null {
    if (this.status !== "playing") return null;
    const move = findHint(this.cells, this.solution, this.selected);
    if (!move) return null;
    const prevNotes = this.notes[move.cell];
    this.cells[move.cell] = move.digit;
    this.notes[move.cell] = 0;
    const cleared = this.clearPeerNotes(move.cell, move.digit);
    this.history.push({
      cell: move.cell,
      prevValue: 0,
      prevNotes,
      cleared,
    });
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
      version: 1,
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