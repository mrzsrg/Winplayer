import "fake-indexeddb/auto";

import { strToU8, zipSync } from "fflate";
import { beforeEach, describe, expect, it } from "vitest";

import { diagClear, diagEntries } from "../src/diag";
import {
  clearTracks,
  exportLibrary,
  importLibrary,
  inspectAudioBlob,
  listTracks,
  putTrack,
  readTrackBytes,
  removeTrack,
  rereadTrack,
} from "../src/library";

/** Журнал пишет в localStorage; без настоящего хранилища проверяем, что
 * удаления и очистка попадают в записи, а не только в память процесса. */
class MemoryStorage {
  private map = new Map<string, string>();

  getItem(key: string): string | null {
    return this.map.get(key) ?? null;
  }

  setItem(key: string, value: string): void {
    this.map.set(key, String(value));
  }

  removeItem(key: string): void {
    this.map.delete(key);
  }

  clear(): void {
    this.map.clear();
  }

  get length(): number {
    return this.map.size;
  }

  key(index: number): string | null {
    return [...this.map.keys()][index] ?? null;
  }
}

beforeEach(() => {
  (globalThis as { localStorage?: Storage }).localStorage =
    new MemoryStorage() as unknown as Storage;
  diagClear();
});

function backupZip(): Blob {
  const manifest = {
    version: 1,
    createdAt: 1,
    tracks: [
      {
        id: "track-1",
        name: "Первый трек",
        duration: 12,
        addedAt: 1,
        file: "tracks/track-1.mp3",
        type: "audio/mpeg",
      },
    ],
  };
  const archive = zipSync({
    "manifest.json": strToU8(JSON.stringify(manifest)),
    "tracks/track-1.mp3": new Uint8Array([0x49, 0x44, 0x33, 0x04]),
  });
  return new Blob([archive.slice()], { type: "application/zip" });
}

describe("резервная копия ленты", () => {
  beforeEach(async () => {
    await clearTracks();
  });

  it("восстанавливает треки из zip", async () => {
    const result = await importLibrary(backupZip());
    expect(result).toEqual({ added: 1, skipped: 0 });

    const tracks = await listTracks();
    expect(tracks).toHaveLength(1);
    expect(tracks[0].id).toBe("track-1");
    expect(tracks[0].name).toBe("Первый трек");
    expect(tracks[0].duration).toBe(12);
    expect(await tracks[0].blob.arrayBuffer()).toHaveProperty("byteLength", 4);
  });

  it("не дублирует треки при повторном импорте и переживает экспорт", async () => {
    await importLibrary(backupZip());

    const repeated = await importLibrary(backupZip());
    expect(repeated).toEqual({ added: 0, skipped: 1 });

    const restored = await importLibrary(await exportLibrary());
    expect(restored.added).toBe(0);
    expect((await listTracks())).toHaveLength(1);
  });
});

describe("записи с микрофона в ленте", () => {
  beforeEach(async () => {
    await clearTracks();
  });

  it("сохраняет пометку recorded при экспорте и восстановлении", async () => {
    await putTrack({
      id: "rec-1",
      name: "Запись_2026-12-18_14-30-22",
      blob: new Blob([new Uint8Array([0x66, 0x74, 0x79, 0x70, 1, 2, 3, 4])], {
        type: "audio/mp4",
      }),
      duration: 3.5,
      addedAt: 1,
      recorded: true,
    });

    const tracks = await listTracks();
    expect(tracks).toHaveLength(1);
    expect(tracks[0].recorded).toBe(true);

    const backup = await exportLibrary();
    await clearTracks();
    const restored = await importLibrary(backup);
    expect(restored).toEqual({ added: 1, skipped: 0 });
    const after = await listTracks();
    expect(after[0].name).toBe("Запись_2026-12-18_14-30-22");
    expect(after[0].duration).toBe(3.5);
    expect(after[0].recorded).toBe(true);
    expect(after[0].blob.type).toBe("audio/mp4");
  });
});

describe("повторное чтение трека", () => {
  beforeEach(async () => {
    await clearTracks();
    diagClear();
  });

  it("возвращает свежую запись по id, а на чужой id — undefined", async () => {
    await importLibrary(backupZip());

    const fresh = await rereadTrack("track-1");
    expect(fresh?.id).toBe("track-1");
    expect(fresh?.name).toBe("Первый трек");
    expect(await rereadTrack("нет-такого-id")).toBeUndefined();
  });
});

describe("журнал удаления и очистки", () => {
  beforeEach(async () => {
    await clearTracks();
    diagClear();
  });

  it("removeTrack пишет в журнал имя удалённого трека", async () => {
    await importLibrary(backupZip());

    await removeTrack("track-1");

    const removed = diagEntries().filter(
      (entry) => entry.msg === "лента: трек удалён",
    );
    expect(removed).toHaveLength(1);
    expect(removed[0].data).toEqual({ id: "track-1", name: "Первый трек" });
    expect(await listTracks()).toHaveLength(0);
  });

  it("clearTracks пишет в журнал, сколько треков стёрто", async () => {
    await importLibrary(backupZip());

    await clearTracks();

    const cleared = diagEntries().filter(
      (entry) => entry.msg === "лента: очищена",
    );
    expect(cleared).toHaveLength(1);
    expect(cleared[0].data).toEqual({ tracks: 1 });
    expect(await listTracks()).toHaveLength(0);
  });
});

describe("чтение байтов трека в память", () => {
  beforeEach(async () => {
    await clearTracks();
    diagClear();
  });

  it("возвращает всё содержимое трека", async () => {
    const data = new Uint8Array(32).fill(1);
    data.set([0x49, 0x44, 0x33, 0x04]); // "ID3"
    await putTrack({
      id: "bytes-1",
      name: "Трек",
      blob: new Blob([data], { type: "audio/mpeg" }),
      duration: 0,
      addedAt: 1,
    });
    const track = (await listTracks())[0];

    const bytes = await readTrackBytes(track);

    expect(bytes?.byteLength).toBe(32);
    expect(new Uint8Array(bytes!)[0]).toBe(0x49);
  });

  it("затёртый blob перечитывается из IndexedDB", async () => {
    const good = new Uint8Array(32).fill(5);
    good.set([0x49, 0x44, 0x33, 0x04]);
    await putTrack({
      id: "bytes-2",
      name: "Трек",
      blob: new Blob([good], { type: "audio/mpeg" }),
      duration: 0,
      addedAt: 1,
    });
    const track = (await listTracks())[0];
    const broken = {
      ...track,
      blob: new Blob([new Uint8Array(32)], { type: "audio/mpeg" }),
    };

    const bytes = await readTrackBytes(broken);

    expect(bytes?.byteLength).toBe(32);
    expect(new Uint8Array(bytes!)[0]).toBe(0x49);
  });

  it("возвращает null, если байты недоступны", async () => {
    const track = {
      id: "нет-такого-id",
      name: "x",
      blob: new Blob([]),
      duration: 0,
      addedAt: 1,
    };
    expect(await readTrackBytes(track)).toBeNull();
  });
});

describe("проверка содержимого трека", () => {
  it("отличает потерю содержимого от неподдерживаемого формата", async () => {
    expect((await inspectAudioBlob(new Blob([]))).ok).toBe(false);

    const zeros = new Blob([new Uint8Array(16)]);
    const zeroHealth = await inspectAudioBlob(zeros);
    expect(zeroHealth.ok).toBe(false);
    expect(zeroHealth.reason).toContain("затёрто");
  });

  it("принимает читаемый файл по сигнатуре", async () => {
    const bytes = new Uint8Array(16);
    bytes.set([0x49, 0x44, 0x33, 0x04]); // "ID3"
    const health = await inspectAudioBlob(new Blob([bytes]));
    expect(health.ok).toBe(true);
    expect(health.header).toContain("ID3");
  });
});
