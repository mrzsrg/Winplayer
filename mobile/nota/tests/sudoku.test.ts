import { describe, expect, it } from "vitest";
import {
  SudokuGame,
  countSolutions,
  findHint,
  generatePuzzle,
  generateSolution,
  MAX_MISTAKES,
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