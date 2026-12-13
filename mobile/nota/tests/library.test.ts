import "fake-indexeddb/auto";

import { strToU8, zipSync } from "fflate";
import { beforeEach, describe, expect, it } from "vitest";

import {
  clearTracks,
  exportLibrary,
  importLibrary,
  inspectAudioBlob,
  listTracks,
} from "../src/library";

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
