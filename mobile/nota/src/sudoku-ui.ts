// Судоку — интерфейс: рисует доску 9×9, панель цифр, статус и оверлеи.
// Вся логика — в sudoku.ts; этот модуль только показывает состояние партии и
// шлёт ходы. Панель встраивается в #app: при открытии дека уменьшается и
// уезжает вверх (класс `.sudoku-open` на #app), игра занимает низ экрана.

import {
  BOX_OF,
  COL_OF,
  MAX_MISTAKES,
  ROW_OF,
  SudokuGame,
  type Difficulty,
  type SudokuSave,
} from "./sudoku";

const SAVE_KEY = "nota203.sudoku";
const DIFF_KEY = "nota203.sudoku.diff";

type OverlayMode = "none" | "paused" | "lost" | "won" | "picker" | "confirm";

const DIFF_LABELS: Record<Difficulty, string> = {
  easy: "Лёгкий",
  medium: "Средний",
  hard: "Тяжёлый",
};

function formatTime(ms: number): string {
  const total = Math.floor(ms / 1000);
  const m = Math.floor(total / 60);
  const s = total % 60;
  return `${String(m).padStart(2, "0")}:${String(s).padStart(2, "0")}`;
}

export class SudokuUI {
  private readonly app: HTMLElement;
  private readonly root: HTMLElement;
  private readonly boardEl: HTMLElement;
  private readonly overlayEl: HTMLElement;
  private readonly mistakesEl: HTMLElement;
  private readonly timeEl: HTMLElement;
  private readonly diffBtn: HTMLButtonElement;
  private readonly notesBtn: HTMLButtonElement;
  private readonly pauseBtn: HTMLButtonElement;

  private readonly cellEls: HTMLElement[] = [];
  private readonly padEls: HTMLButtonElement[] = [];

  private game: SudokuGame | null = null;
  private overlayMode: OverlayMode = "none";
  private timerId = 0;
  private lastTick = 0;
  private isOpen = false;
  private hintCell = -1;
  private hintTimer = 0;

  constructor(app: HTMLElement) {
    this.app = app;
    this.root = document.createElement("div");
    this.root.id = "sudoku";
    this.root.className = "sudoku";
    this.root.innerHTML = SUDOKU_TEMPLATE;
    app.appendChild(this.root);

    this.boardEl = this.root.querySelector("#sk-board") as HTMLElement;
    this.overlayEl = this.root.querySelector("#sk-overlay") as HTMLElement;
    this.mistakesEl = this.root.querySelector("#sk-mistakes") as HTMLElement;
    this.timeEl = this.root.querySelector("#sk-time") as HTMLElement;
    this.diffBtn = this.root.querySelector("#sk-diff") as HTMLButtonElement;
    this.notesBtn = this.root.querySelector("#sk-notes") as HTMLButtonElement;
    this.pauseBtn = this.root.querySelector("#sk-pause") as HTMLButtonElement;

    this.buildBoard();
    this.buildPad();
    this.bind();

    document.addEventListener("visibilitychange", () => {
      if (!this.isOpen) return;
      if (document.hidden) {
        this.stopTimer();
        this.save();
      } else {
        this.lastTick = performance.now();
        this.startTimer();
      }
    });
    window.addEventListener("pagehide", () => this.save());
  }

  // ── Построение DOM ────────────────────────────────────────────────────

  private buildBoard(): void {
    for (let i = 0; i < 81; i++) {
      const cell = document.createElement("button");
      cell.type = "button";
      cell.className = "cell";
      cell.dataset.index = String(i);
      cell.addEventListener("click", () => this.onCellTap(i));
      this.boardEl.appendChild(cell);
      this.cellEls.push(cell);
    }
  }

  private buildPad(): void {
    const pad = this.root.querySelector("#sk-pad") as HTMLElement;
    for (let d = 1; d <= 9; d++) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "pad-key";
      btn.dataset.digit = String(d);
      btn.innerHTML = `<span class="pad-digit">${d}</span><span class="pad-left"></span>`;
      btn.addEventListener("click", () => this.onPadTap(d));
      pad.appendChild(btn);
      this.padEls.push(btn);
    }
  }

  private bind(): void {
    this.diffBtn.addEventListener("click", () => this.setOverlay("picker"));
    this.notesBtn.addEventListener("click", () => this.toggleNotes());
    this.pauseBtn.addEventListener("click", () => this.togglePause());
    this.root
      .querySelector("#sk-new")!
      .addEventListener("click", () => this.requestNewGame());
    this.root
      .querySelector("#sk-min")!
      .addEventListener("click", () => this.minimize());
    this.root
      .querySelector("#sk-close")!
      .addEventListener("click", () => this.close());
    this.root
      .querySelector("#sk-undo")!
      .addEventListener("click", () => this.doUndo());
    this.root
      .querySelector("#sk-erase")!
      .addEventListener("click", () => this.doErase());
    this.root
      .querySelector("#sk-rescue")!
      .addEventListener("click", () => this.doRescue());
    this.root
      .querySelector("#sk-continue")!
      .addEventListener("click", () => this.doContinue());
    this.root
      .querySelector("#sk-hint")!
      .addEventListener("click", () => this.doHint());
  }

  // ── Открытие / закрытие ───────────────────────────────────────────────

  open(): void {
    if (!this.game) {
      const save = this.load();
      this.game = save ? new SudokuGame(save) : SudokuGame.newGame(this.lastDifficulty());
    }
    this.isOpen = true;
    this.app.classList.add("sudoku-open");
    this.root.hidden = false;
    const status = this.game.status;
    this.setOverlay(
      status === "paused"
        ? "paused"
        : status === "lost"
          ? "lost"
          : status === "won"
            ? "won"
            : "none",
    );
    this.render();
    this.lastTick = performance.now();
    this.startTimer();
  }

  /** Свернуть: сохранить и спрятать, партия остаётся в памяти — при
   *повторном открытии игра продолжится мгновенно, без чтения хранилища. */
  minimize(): void {
    this.save();
    this.hide();
  }

  /** Закрыть: сохранить и спрятать; при следующем открытии партия
   *восстановится из хранилища. */
  close(): void {
    this.save();
    this.hide();
  }

  private hide(): void {
    this.isOpen = false;
    this.stopTimer();
    this.app.classList.remove("sudoku-open");
    this.root.hidden = true;
    this.setOverlay("none");
  }

  // ── Ходы ──────────────────────────────────────────────────────────────

  private onCellTap(i: number): void {
    if (!this.game || this.game.status !== "playing") return;
    this.game.select(i);
    this.render();
  }

  private onPadTap(d: number): void {
    if (!this.game || this.game.status !== "playing") return;
    if (this.game.selected < 0) return;
    const result = this.game.input(d);
    if (result === "wrong" || result === "correct") {
      this.save();
    }
    this.render();
  }

  private toggleNotes(): void {
    if (!this.game) return;
    this.game.notesMode = !this.game.notesMode;
    this.render();
  }

  private togglePause(): void {
    if (!this.game) return;
    if (this.game.status === "playing") {
      this.game.pause();
      this.setOverlay("paused");
      this.save();
    } else if (this.game.status === "paused") {
      this.game.resume();
      this.setOverlay("none");
      this.lastTick = performance.now();
    }
    this.render();
  }

  private doUndo(): void {
    if (!this.game) return;
    if (this.game.undo()) {
      this.save();
      this.render();
    }
  }

  private doErase(): void {
    if (!this.game) return;
    this.game.erase();
    this.save();
    this.render();
  }

  private doRescue(): void {
    if (!this.game || this.game.status !== "lost") return;
    this.game.rescue();
    this.setOverlay("none");
    this.save();
    this.render();
  }

  private doContinue(): void {
    if (!this.game || this.game.status !== "paused") return;
    this.game.resume();
    this.setOverlay("none");
    this.lastTick = performance.now();
    this.render();
  }

  private doHint(): void {
    if (!this.game || this.game.status !== "playing") return;
    const move = this.game.hint();
    if (!move) return;
    this.hintCell = move.cell;
    window.clearTimeout(this.hintTimer);
    this.hintTimer = window.setTimeout(() => {
      this.hintCell = -1;
      this.render();
    }, 1600);
    this.save();
    this.render();
  }

  private requestNewGame(): void {
    if (!this.game) {
      this.startNewGame(this.lastDifficulty());
      return;
    }
    // Если партия в процессе — спросим, чтобы не потерять её случайно.
    const inProgress = this.game.status === "playing" && this.game.cells.some((v, i) => v !== 0 && !this.game!.isGiven(i));
    if (inProgress) {
      this.setOverlay("confirm");
    } else {
      this.startNewGame(this.game.difficulty);
    }
  }

  private startNewGame(difficulty: Difficulty): void {
    this.game = SudokuGame.newGame(difficulty);
    try {
      localStorage.setItem(DIFF_KEY, difficulty);
    } catch {
      // приватный режим — переживём
    }
    this.setOverlay("none");
    this.save();
    this.lastTick = performance.now();
    this.render();
  }

  // ── Отрисовка ─────────────────────────────────────────────────────────

  private render(): void {
    if (!this.game) return;
    this.renderBoard();
    this.renderPad();
    this.renderStatus();
    this.renderControls();
  }

  private renderBoard(): void {
    const game = this.game!;
    const sel = game.selected;
    for (let i = 0; i < 81; i++) {
      const el = this.cellEls[i];
      const value = game.cells[i];
      const given = game.isGiven(i);
      let cls = "cell";
      if (given) cls += " cell--given";
      if (value !== 0) {
        cls += " cell--filled";
        if (value !== game.solution[i]) cls += " cell--wrong";
      } else if (game.notes[i] !== 0) {
        cls += " cell--notes";
      }
      if (sel >= 0) {
        if (i === sel) {
          cls += " cell--selected";
        } else if (
          ROW_OF[i] === ROW_OF[sel] ||
          COL_OF[i] === COL_OF[sel] ||
          BOX_OF[i] === BOX_OF[sel]
        ) {
          cls += " cell--peer";
        }
        if (value !== 0 && value === game.cells[sel] && i !== sel) {
          cls += " cell--same";
        }
      }
      if (i === this.hintCell) cls += " cell--hint";
      el.className = cls;

      // содержимое
      el.textContent = "";
      if (value !== 0) {
        el.textContent = String(value);
      } else if (game.notes[i] !== 0) {
        const wrap = document.createElement("span");
        wrap.className = "cell-notes";
        for (let d = 1; d <= 9; d++) {
          const n = document.createElement("span");
          if (game.notes[i] & (1 << (d - 1))) n.textContent = String(d);
          wrap.appendChild(n);
        }
        el.appendChild(wrap);
      }
    }
  }

  private renderPad(): void {
    const game = this.game!;
    for (let d = 1; d <= 9; d++) {
      const btn = this.padEls[d - 1];
      let placed = 0;
      for (let i = 0; i < 81; i++) {
        if (game.cells[i] === d) placed++;
      }
      const left = 9 - placed;
      const leftEl = btn.querySelector(".pad-left") as HTMLElement;
      leftEl.textContent = left > 0 ? String(left) : "";
      btn.classList.toggle("pad-key--done", left <= 0);
      btn.classList.toggle("pad-key--active", game.notesMode);
    }
  }

  private renderStatus(): void {
    const game = this.game!;
    this.mistakesEl.textContent = `Ошибки ${game.mistakes}/${MAX_MISTAKES}`;
    this.mistakesEl.classList.toggle(
      "sudoku-mistakes--hot",
      game.mistakes >= MAX_MISTAKES - 1,
    );
    this.timeEl.textContent = formatTime(game.elapsedMs);
    this.diffBtn.textContent = "";
    this.diffBtn.append(DIFF_LABELS[game.difficulty]);
    const caret = document.createElement("span");
    caret.className = "sudoku-diff-caret";
    caret.textContent = " ▾";
    this.diffBtn.appendChild(caret);
    this.notesBtn.classList.toggle("sk-hbtn--on", game.notesMode);
    this.pauseBtn.textContent = game.status === "paused" ? "▶" : "⏸";
    this.pauseBtn.setAttribute(
      "aria-label",
      game.status === "paused" ? "Продолжить" : "Пауза",
    );
  }

  private renderControls(): void {
    const game = this.game!;
    const playing = game.status === "playing";
    const set = (id: string, enabled: boolean) => {
      (this.root.querySelector(`#${id}`) as HTMLButtonElement).disabled =
        !enabled;
    };
    set("sk-undo", playing);
    set("sk-erase", playing && game.selected >= 0 && !game.isGiven(game.selected));
    set("sk-rescue", game.status === "lost");
    set("sk-continue", game.status === "paused");
    set("sk-hint", playing);
  }

  private setOverlay(mode: OverlayMode): void {
    this.overlayMode = mode;
    const ov = this.overlayEl;
    ov.textContent = "";
    if (mode === "none") {
      ov.hidden = true;
      return;
    }
    ov.hidden = false;
    const box = document.createElement("div");
    box.className = "sk-ov-box";
    const add = (
      text: string,
      cls: string,
      onClick?: () => void,
    ): void => {
      if (onClick) {
        const btn = document.createElement("button");
        btn.type = "button";
        btn.className = cls;
        btn.textContent = text;
        btn.addEventListener("click", onClick);
        box.appendChild(btn);
      } else {
        const div = document.createElement("div");
        div.className = cls;
        div.textContent = text;
        box.appendChild(div);
      }
    };

    const game = this.game;
    if (mode === "paused") {
      add("Пауза", "sk-ov-title");
      add("Время не идёт, доска скрыта.", "sk-ov-sub");
      add("Продолжить", "sk-ov-btn sk-ov-btn--main", () => this.doContinue());
    } else if (mode === "lost") {
      add("Игра окончена", "sk-ov-title");
      add("Три ошибки. Можно попробовать снова.", "sk-ov-sub");
      add("Восстановить", "sk-ov-btn sk-ov-btn--main", () => this.doRescue());
      add("Новая игра", "sk-ov-btn", () =>
        this.startNewGame(game ? game.difficulty : this.lastDifficulty()),
      );
    } else if (mode === "won") {
      add("Победа!", "sk-ov-title");
      add(`Время: ${formatTime(game ? game.elapsedMs : 0)}`, "sk-ov-sub");
      add("Новая игра", "sk-ov-btn sk-ov-btn--main", () =>
        this.startNewGame(game ? game.difficulty : this.lastDifficulty()),
      );
    } else if (mode === "picker") {
      add("Сложность", "sk-ov-title");
      const entries: [Difficulty, string][] = [
        ["easy", "Лёгкий"],
        ["medium", "Средний"],
        ["hard", "Тяжёлый"],
      ];
      for (const [d, label] of entries) {
        add(label, "sk-ov-btn", () => this.startNewGame(d));
      }
      add("Отмена", "sk-ov-btn", () => this.setOverlay("none"));
    } else if (mode === "confirm") {
      add("Начать новую игру?", "sk-ov-title");
      add("Текущая партия будет потеряна.", "sk-ov-sub");
      add("Новая игра", "sk-ov-btn sk-ov-btn--main", () =>
        this.startNewGame(game ? game.difficulty : this.lastDifficulty()),
      );
      add("Отмена", "sk-ov-btn", () => this.setOverlay("none"));
    }
    ov.appendChild(box);
  }

  // ── Таймер ────────────────────────────────────────────────────────────

  private startTimer(): void {
    this.stopTimer();
    this.timerId = window.setInterval(() => {
      if (!this.isOpen || !this.game) return;
      const now = performance.now();
      const delta = now - this.lastTick;
      this.lastTick = now;
      this.game.tick(delta);
      this.timeEl.textContent = formatTime(this.game.elapsedMs);
    }, 500);
  }

  private stopTimer(): void {
    if (this.timerId) {
      window.clearInterval(this.timerId);
      this.timerId = 0;
    }
  }

  // ── Хранилище ─────────────────────────────────────────────────────────

  private save(): void {
    if (!this.game) return;
    try {
      localStorage.setItem(SAVE_KEY, JSON.stringify(this.game.toJSON()));
    } catch {
      // приватный режим / переполнение — переживём
    }
  }

  private load(): SudokuSave | null {
    try {
      const raw = localStorage.getItem(SAVE_KEY);
      if (!raw) return null;
      const save = JSON.parse(raw) as SudokuSave;
      if (
        !Array.isArray(save.cells) ||
        save.cells.length !== 81 ||
        !Array.isArray(save.solution) ||
        !Array.isArray(save.puzzle)
      ) {
        return null;
      }
      return save;
    } catch {
      return null;
    }
  }

  private lastDifficulty(): Difficulty {
    try {
      const raw = localStorage.getItem(DIFF_KEY);
      if (raw === "easy" || raw === "medium" || raw === "hard") return raw;
    } catch {
      // ignore
    }
    return "easy";
  }
}

const SUDOKU_TEMPLATE = `
<header class="sudoku-head">
  <button class="sudoku-diff" id="sk-diff" type="button" aria-label="Выбрать сложность"></button>
  <div class="sudoku-head-actions">
    <button class="sk-hbtn" id="sk-notes" type="button" aria-label="Карандаш: пометки" title="Пометки">✎</button>
    <button class="sk-hbtn" id="sk-pause" type="button" aria-label="Пауза" title="Пауза">⏸</button>
    <button class="sk-hbtn" id="sk-new" type="button" aria-label="Новая игра" title="Новая игра">↻</button>
    <button class="sk-hbtn" id="sk-min" type="button" aria-label="Свернуть" title="Свернуть">−</button>
    <button class="sk-hbtn" id="sk-close" type="button" aria-label="Закрыть" title="Закрыть">✕</button>
  </div>
</header>
<div class="sudoku-mid">
  <div class="sudoku-board-wrap">
    <div class="sudoku-board" id="sk-board"></div>
    <div class="sudoku-overlay" id="sk-overlay" hidden></div>
  </div>
</div>
<div class="sudoku-status">
  <span class="sudoku-mistakes" id="sk-mistakes">Ошибки 0/3</span>
  <span class="sudoku-time" id="sk-time">00:00</span>
</div>
<div class="sudoku-toolbar">
  <button class="sk-tbtn" id="sk-undo" type="button">Отменить</button>
  <button class="sk-tbtn" id="sk-erase" type="button">Удалить</button>
  <button class="sk-tbtn" id="sk-rescue" type="button">Восстановить</button>
  <button class="sk-tbtn" id="sk-continue" type="button">Продолжить</button>
  <button class="sk-tbtn" id="sk-hint" type="button">Подсказка</button>
</div>
<div class="sudoku-pad" id="sk-pad"></div>
`;