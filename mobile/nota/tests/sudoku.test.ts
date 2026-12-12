import { describe, expect, it } from "vitest";
import {
  SudokuGame,
  countSolutions,
  findHint,
  generatePuzzle,
  generateSolution,
  isValidSudokuSave,
  MAX_MISTAKES,
  ratePuzzle,
  remainingForDigit,
  solveLogically,
  type SudokuSave,
} from "../src/sudoku";

function isValidFullBoard(board: number[]): boolean {
  const want = [1, 2, 3, 4, 5, 6, 7, 8, 9];
  for (let r = 0; r < 9; r++) {
    const row = board.slice(r * 9, r * 9 + 9).sort((a, b) => a - b);
    if (row.join() !== want.join()) return false;
  }
  for (let c = 0; c < 9; c++) {
    const col = Array.from({ length: 9 }, (_, r) => board[r * 9 + c]).sort(
      (a, b) => a - b,
    );
    if (col.join() !== want.join()) return false;
  }
  for (let b = 0; b < 3; b++) {
    for (let k = 0; k < 3; k++) {
      const br = ((b / 3) | 0) * 3;
      const bc = (b % 3) * 3;
      const box: number[] = [];
      for (let dr = 0; dr < 3; dr++) {
        for (let dc = 0; dc < 3; dc++) {
          box.push(board[(br + dr) * 9 + (bc + dc)]);
        }
      }
      if (box.sort((a, x) => a - x).join() !== want.join()) return false;
    }
  }
  return true;
}

function givenCount(puzzle: number[]): number {
  return puzzle.filter((v) => v !== 0).length;
}

describe("sudoku: генерация", () => {
  it("generateSolution даёт корректный полный борд", () => {
    for (let k = 0; k < 5; k++) {
      expect(isValidFullBoard(generateSolution())).toBe(true);
    }
  });

  it("countSolutions полного борда = 1", () => {
    expect(countSolutions(generateSolution(), 2)).toBe(1);
  });

  it("generatePuzzle: даные — подмножество решения, решение единственно", () => {
    for (const diff of ["easy", "medium", "hard"] as const) {
      const { puzzle, solution } = generatePuzzle(diff);
      expect(isValidFullBoard(solution)).toBe(true);
      for (let i = 0; i < 81; i++) {
        if (puzzle[i] !== 0) expect(puzzle[i]).toBe(solution[i]);
      }
      // У головоломки (даные + пустые) ровно одно решение.
      expect(countSolutions(puzzle, 2)).toBe(1);
    }
  });

  it("число даных убывает со сложностью", () => {
    // Границы широкие: выколачивание может не добрать до цели, если дальше
    // решение перестаёт быть единственным.
    const easy = givenCount(generatePuzzle("easy").puzzle);
    const hard = givenCount(generatePuzzle("hard").puzzle);
    expect(easy).toBeGreaterThan(hard);
    expect(easy).toBeLessThanOrEqual(45);
    expect(hard).toBeGreaterThanOrEqual(20);
  });
});

describe("sudoku: findHint", () => {
  it("возвращает верную цифру для пустой клетки", () => {
    const { puzzle, solution } = generatePuzzle("easy");
    const move = findHint(puzzle, solution);
    expect(move).not.toBeNull();
    if (move) {
      expect(puzzle[move.cell]).toBe(0);
      expect(move.digit).toBe(solution[move.cell]);
    }
  });
});

describe("sudoku: партия", () => {
  function fillAll(game: SudokuGame): void {
    for (let i = 0; i < 81; i++) {
      if (!game.isGiven(i)) {
        game.select(i);
        game.input(game.solution[i]);
      }
    }
  }

  it("верная цифра → correct, ошибка не растёт", () => {
    const game = SudokuGame.newGame("easy");
    const empty = game.cells.findIndex((v) => v === 0);
    game.select(empty);
    expect(game.input(game.solution[empty])).toBe("correct");
    expect(game.mistakes).toBe(0);
  });

  it("неверная цифра → wrong и +1 ошибка", () => {
    const game = SudokuGame.newGame("easy");
    const empty = game.cells.findIndex((v) => v === 0);
    const wrong =
      game.solution[empty] === 1 ? game.solution[empty] + 1 : 1;
    game.select(empty);
    expect(game.input(wrong)).toBe("wrong");
    expect(game.mistakes).toBe(1);
  });

  it("MAX_MISTAKES ошибок → статус lost", () => {
    const game = SudokuGame.newGame("easy");
    let guard = 0;
    while (game.status === "playing" && guard++ < 200) {
      const empty = game.cells.findIndex(
        (v, i) => v === 0 && !game.isGiven(i),
      );
      if (empty < 0) break;
      const wrong =
        game.solution[empty] === 1 ? game.solution[empty] + 1 : 1;
      game.select(empty);
      game.input(wrong);
    }
    expect(game.status).toBe("lost");
    expect(game.mistakes).toBeGreaterThanOrEqual(MAX_MISTAKES);
  });

  it("полное заполнение → won", () => {
    const game = SudokuGame.newGame("easy");
    fillAll(game);
    expect(game.status).toBe("won");
  });

  it("undo откатывает введённую цифру", () => {
    const game = SudokuGame.newGame("easy");
    const empty = game.cells.findIndex((v) => v === 0);
    game.select(empty);
    game.input(game.solution[empty]);
    expect(game.cells[empty]).toBe(game.solution[empty]);
    expect(game.undo()).toBe(true);
    expect(game.cells[empty]).toBe(0);
  });

  it("undo не возвращает счётчик ошибок", () => {
    const game = SudokuGame.newGame("easy");
    const empty = game.cells.findIndex((v) => v === 0);
    const wrong = game.solution[empty] === 1 ? 2 : 1;
    game.select(empty);
    game.input(wrong);
    expect(game.mistakes).toBe(1);
    game.undo();
    expect(game.mistakes).toBe(1);
  });

  it("карандаш: пометка ставится и снимается, автоочистка соседей", () => {
    const game = SudokuGame.newGame("easy");
    const empty = game.cells.findIndex((v) => v === 0);
    game.select(empty);
    game.notesMode = true;
    expect(game.input(5)).toBe("note-on");
    expect(game.notes[empty] & (1 << 4)).toBeTruthy();
    expect(game.input(5)).toBe("note-off");
    expect(game.notes[empty] & (1 << 4)).toBeFalsy();
    game.notesMode = false;
  });

  it("при верной цифре пометки соседей этой цифрой чистятся", () => {
    const game = SudokuGame.newGame("easy");
    // Найти клетку и её соседа в том же юните; сосед обязан быть пустой
    // неданой клеткой — пометку на даную поставить нельзя.
    const cell = game.cells.findIndex((v) => v === 0);
    const peer = game.cells
      .slice()
      .findIndex(
        (_, i) =>
          i !== cell &&
          game.cells[i] === 0 &&
          (i / 9 | 0) === (cell / 9 | 0) &&
          !game.isGiven(i),
      );
    game.select(peer);
    game.notesMode = true;
    game.input(game.solution[cell]); // пометка той же цифры у соседа
    game.notesMode = false;
    expect(game.notes[peer] & (1 << (game.solution[cell] - 1))).toBeTruthy();
    game.select(cell);
    game.input(game.solution[cell]); // верная цифра
    expect(game.notes[peer] & (1 << (game.solution[cell] - 1))).toBeFalsy();
  });

  it("rescue после lost: ошибки обнулены, неверные цифры убраны", () => {
    const game = SudokuGame.newGame("easy");
    // provoke проигрыш
    let guard = 0;
    while (game.status === "playing" && guard++ < 200) {
      const empty = game.cells.findIndex((v, i) => v === 0 && !game.isGiven(i));
      if (empty < 0) break;
      const wrong = game.solution[empty] === 1 ? 2 : 1;
      game.select(empty);
      game.input(wrong);
    }
    expect(game.status).toBe("lost");
    game.rescue();
    expect(game.status).toBe("playing");
    expect(game.mistakes).toBe(0);
    for (let i = 0; i < 81; i++) {
      if (!game.isGiven(i)) {
        expect(game.cells[i] === 0 || game.cells[i] === game.solution[i]).toBe(
          true,
        );
      }
    }
  });

  it("pause/resume управляет таймером через tick", () => {
    const game = SudokuGame.newGame("easy");
    game.tick(1000);
    expect(game.elapsedMs).toBe(1000);
    game.pause();
    game.tick(1000);
    expect(game.elapsedMs).toBe(1000); // на паузе время не идёт
    game.resume();
    game.tick(500);
    expect(game.elapsedMs).toBe(1500);
  });

  it("round-trip сериализации сохраняет партию", () => {
    const game = SudokuGame.newGame("medium");
    const empty = game.cells.findIndex((v) => v === 0);
    game.select(empty);
    game.input(game.solution[empty]);
    game.tick(12345);
    const save: SudokuSave = JSON.parse(JSON.stringify(game.toJSON()));
    const restored = new SudokuGame(save);
    expect(restored.cells).toEqual(game.cells);
    expect(restored.solution).toEqual(game.solution);
    expect(restored.puzzle).toEqual(game.puzzle);
    expect(restored.mistakes).toBe(game.mistakes);
    expect(restored.elapsedMs).toBe(12345);
    expect(restored.status).toBe(game.status);
  });

  it("нельзя редактировать даную клетку", () => {
    const game = SudokuGame.newGame("easy");
    const given = game.cells.findIndex((v) => v !== 0);
    game.select(given);
    expect(game.input(game.solution[given] === 1 ? 2 : 1)).toBe("invalid");
    expect(game.erase()).toBe("invalid");
    expect(game.cells[given]).toBe(game.puzzle[given]);
  });
});

describe("sudoku: честная сложность", () => {
  // Генерация случайна, поэтому проверяем несколько партий. Вероятность
  // промаха за 80 попыток ничтожна; если тест всё же мигнёт — значит,
  // fallback вернул близкий, но не целевой уровень, и это надо увидеть.
  const SAMPLES = 5;

  it("лёгкий решается только одиночками", () => {
    for (let k = 0; k < SAMPLES; k++) {
      const puzzle = generatePuzzle("easy").puzzle;
      const result = solveLogically(puzzle);
      expect(result.solved).toBe(true);
      expect(result.rating).toBe("singles");
      expect(result.usedLocked).toBe(false);
      expect(result.usedPairs).toBe(false);
    }
  });

  it("средний требует locked candidates или пар, но не больше", () => {
    for (let k = 0; k < SAMPLES; k++) {
      const puzzle = generatePuzzle("medium").puzzle;
      const result = solveLogically(puzzle);
      expect(result.solved).toBe(true);
      expect(result.rating).toBe("intermediate");
    }
  });

  it("тяжёлый не решается одиночками, locked candidates и парами", () => {
    for (let k = 0; k < SAMPLES; k++) {
      const { puzzle } = generatePuzzle("hard");
      const result = solveLogically(puzzle);
      expect(result.solved).toBe(false);
      expect(result.rating).toBe("advanced");
      // Но решение всё равно единственное — это проверяет digHoles.
      expect(countSolutions(puzzle, 2)).toBe(1);
    }
  });

  it("ratePuzzle на полном решении — singles", () => {
    expect(ratePuzzle(generateSolution())).toBe("singles");
  });
});

describe("sudoku: счётчик цифр", () => {
  it("неверная цифра не уменьшает остаток", () => {
    const solution = new Array(81).fill(0);
    const cells = new Array(81).fill(0);
    for (let i = 0; i < 9; i++) solution[i] = 5;
    solution[9] = 7;

    // Восемь верных пятёрок и одна неверная — счётчик должен видеть
    // только восемь верных и оставить одну пятёрку.
    for (let i = 0; i < 8; i++) cells[i] = 5;
    cells[9] = 5; // неверно: в решении здесь 7

    expect(remainingForDigit(cells, solution, 5)).toBe(1);
    // Семёрка в клетке 9 не стоит, поэтому все девять ещё доступны.
    expect(remainingForDigit(cells, solution, 7)).toBe(9);
  });

  it("все девять верных цифр → 0", () => {
    const solution = new Array(81).fill(0);
    const cells = new Array(81).fill(0);
    for (let i = 0; i < 9; i++) {
      solution[i] = 3;
      cells[i] = 3;
    }
    expect(remainingForDigit(cells, solution, 3)).toBe(0);
  });
});

describe("sudoku: отмена и пометки", () => {
  it("undo возвращает пометки соседей, стёртые верной цифрой", () => {
    const game = SudokuGame.newGame("easy");
    // Генератор случайный: у первой пустой клетки соседа в своём ряду может
    // не оказаться, поэтому ищем пару пустых не-данных клеток в одном ряду.
    let cell = -1;
    let peer = -1;
    search: for (let i = 0; i < 81; i++) {
      if (game.cells[i] !== 0 || game.isGiven(i)) continue;
      for (let j = i + 1; j < 81; j++) {
        if (
          game.cells[j] === 0 &&
          !game.isGiven(j) &&
          Math.floor(j / 9) === Math.floor(i / 9)
        ) {
          cell = i;
          peer = j;
          break search;
        }
      }
    }
    expect(cell).toBeGreaterThanOrEqual(0);
    const digit = game.solution[cell];

    // Ставим соседу пометку той же цифры, затем верно заполняем клетку.
    game.select(peer);
    game.notesMode = true;
    expect(game.input(digit)).toBe("note-on");
    game.notesMode = false;
    const peerNoteBefore = game.notes[peer];

    game.select(cell);
    expect(game.input(digit)).toBe("correct");
    expect(game.notes[peer] & (1 << (digit - 1))).toBe(0);

    // Отмена обязана вернуть не только клетку, но и пометку соседа.
    expect(game.undo()).toBe(true);
    expect(game.cells[cell]).toBe(0);
    expect(game.notes[peer]).toBe(peerNoteBefore);
  });
});

describe("sudoku: валидация сохранения", () => {
  function validSave(): SudokuSave {
    const game = SudokuGame.newGame("easy");
    return JSON.parse(JSON.stringify(game.toJSON())) as SudokuSave;
  }

  it("принимает корректное сохранение", () => {
    expect(isValidSudokuSave(validSave())).toBe(true);
  });

  it("отклоняет не-объект и неизвестную версию", () => {
    expect(isValidSudokuSave(null)).toBe(false);
    expect(isValidSudokuSave("save")).toBe(false);
    expect(isValidSudokuSave({ ...validSave(), version: 2 })).toBe(false);
  });

  it("отклоняет обрезанные массивы и неверный статус", () => {
    const short = validSave();
    short.solution = short.solution.slice(0, 80);
    expect(isValidSudokuSave(short)).toBe(false);

    const badStatus = { ...validSave(), status: "paused-ish" };
    expect(isValidSudokuSave(badStatus)).toBe(false);
  });

  it("отклоняет битое решение и недопустимые числа", () => {
    const broken = validSave();
    broken.solution[0] = 99;
    expect(isValidSudokuSave(broken)).toBe(false);

    const badNotes = validSave();
    badNotes.notes[0] = -1;
    expect(isValidSudokuSave(badNotes)).toBe(false);

    const badMistakes = { ...validSave(), mistakes: MAX_MISTAKES + 1 };
    expect(isValidSudokuSave(badMistakes)).toBe(false);
  });

  it("отклоняет пометку/цифру на даной клетке", () => {
    const noteOnGiven = validSave();
    const given = noteOnGiven.puzzle.findIndex((v) => v !== 0);
    noteOnGiven.notes[given] = 1;
    expect(isValidSudokuSave(noteOnGiven)).toBe(false);

    const changedGiven = validSave();
    const givenCell = changedGiven.puzzle.findIndex((v) => v !== 0);
    changedGiven.cells[givenCell] =
      changedGiven.cells[givenCell] === 1 ? 2 : 1;
    expect(isValidSudokuSave(changedGiven)).toBe(false);
  });
});