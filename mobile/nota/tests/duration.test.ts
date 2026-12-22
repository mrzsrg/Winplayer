import { describe, expect, it } from "vitest";

import { durationFromBytes } from "../src/duration";

function writeAscii(target: Uint8Array, offset: number, text: string): void {
  for (let index = 0; index < text.length; index += 1) {
    target[offset + index] = text.charCodeAt(index);
  }
}

function concat(parts: Uint8Array[]): Uint8Array {
  const total = parts.reduce((sum, part) => sum + part.length, 0);
  const result = new Uint8Array(total);
  let offset = 0;
  for (const part of parts) {
    result.set(part, offset);
    offset += part.length;
  }
  return result;
}

function box(type: string, body: Uint8Array): Uint8Array {
  const result = new Uint8Array(8 + body.length);
  const view = new DataView(result.buffer);
  view.setUint32(0, result.length, false);
  writeAscii(result, 4, type);
  result.set(body, 8);
  return result;
}

function bufferOf(bytes: Uint8Array): ArrayBuffer {
  return bytes.buffer.slice(
    bytes.byteOffset,
    bytes.byteOffset + bytes.byteLength,
  ) as ArrayBuffer;
}

describe("длительность из заголовка файла", () => {
  it("читает FLAC STREAMINFO", () => {
    const bytes = new Uint8Array(42);
    writeAscii(bytes, 0, "fLaC");
    bytes[4] = 0x80;
    bytes[7] = 34;
    const body = 8;
    const sampleRate = 44_100;
    const totalSamples = 441_000;
    bytes[body + 10] = (sampleRate >> 12) & 0xff;
    bytes[body + 11] = (sampleRate >> 4) & 0xff;
    bytes[body + 12] = (sampleRate & 0x0f) << 4;
    bytes[body + 13] = 0;
    new DataView(bytes.buffer).setUint32(body + 14, totalSamples, false);
    expect(durationFromBytes(bufferOf(bytes))).toBeCloseTo(10, 6);
  });

  it("читает WAV из fmt и data", () => {
    const dataSize = 8000;
    const bytes = new Uint8Array(44 + dataSize);
    const view = new DataView(bytes.buffer);
    writeAscii(bytes, 0, "RIFF");
    view.setUint32(4, bytes.length - 8, true);
    writeAscii(bytes, 8, "WAVE");
    writeAscii(bytes, 12, "fmt ");
    view.setUint32(16, 16, true);
    view.setUint16(20, 1, true);
    view.setUint16(22, 1, true);
    view.setUint32(24, 8000, true);
    view.setUint32(28, 8000, true);
    view.setUint16(32, 1, true);
    view.setUint16(34, 8, true);
    writeAscii(bytes, 36, "data");
    view.setUint32(40, dataSize, true);
    expect(durationFromBytes(bufferOf(bytes))).toBeCloseTo(1, 6);
  });

  it("не берёт WAV с неподдерживаемым кодеком", () => {
    const bytes = new Uint8Array(44 + 8);
    const view = new DataView(bytes.buffer);
    writeAscii(bytes, 0, "RIFF");
    writeAscii(bytes, 8, "WAVE");
    writeAscii(bytes, 12, "fmt ");
    view.setUint32(16, 16, true);
    view.setUint16(20, 0x0055, true);
    view.setUint16(22, 2, true);
    view.setUint32(24, 44_100, true);
    view.setUint32(28, 16_000, true);
    view.setUint16(32, 2, true);
    view.setUint16(34, 16, true);
    writeAscii(bytes, 36, "data");
    view.setUint32(40, 8, true);
    expect(durationFromBytes(bufferOf(bytes))).toBeNull();
  });

  it("читает M4A из moov > mvhd и проверяет кодек", () => {
    const mvhd = new Uint8Array(20);
    const mvhdView = new DataView(mvhd.buffer);
    mvhdView.setUint32(12, 1000, false);
    mvhdView.setUint32(16, 12_500, false);

    const entry = new Uint8Array(16);
    new DataView(entry.buffer).setUint32(0, entry.length, false);
    writeAscii(entry, 4, "mp4a");
    const stsd = new Uint8Array(8 + entry.length);
    new DataView(stsd.buffer).setUint32(4, 1, false);
    stsd.set(entry, 8);

    const stbl = box("stbl", box("stsd", stsd));
    const minf = box("minf", stbl);
    const mdia = box("mdia", minf);
    const trak = box("trak", mdia);
    const moov = box("moov", concat([box("mvhd", mvhd), trak]));
    const ftyp = box("ftyp", new Uint8Array([0x4d, 0x34, 0x41, 0x20, 0, 0, 0, 0]));
    const bytes = concat([ftyp, moov]);

    expect(durationFromBytes(bufferOf(bytes))).toBeCloseTo(12.5, 6);

    const unsupported = new Uint8Array(bytes);
    let codecOffset = -1;
    for (let index = 0; index <= unsupported.length - 4; index += 1) {
      if (
        unsupported[index] === 0x6d &&
        unsupported[index + 1] === 0x70 &&
        unsupported[index + 2] === 0x34 &&
        unsupported[index + 3] === 0x61
      ) {
        codecOffset = index;
        break;
      }
    }
    expect(codecOffset).toBeGreaterThanOrEqual(0);
    writeAscii(unsupported, codecOffset, "ac-3");
    expect(durationFromBytes(bufferOf(unsupported))).toBeNull();
  });

  it("считает MP3 по цепочке кадров без Xing", () => {
    const frameLength = 417;
    const frames = 100;
    const bytes = new Uint8Array(frameLength * frames);
    for (let index = 0; index < frames; index += 1) {
      const offset = index * frameLength;
      bytes[offset] = 0xff;
      bytes[offset + 1] = 0xfb;
      bytes[offset + 2] = 0x90;
      bytes[offset + 3] = 0x00;
    }
    const expected = (frames * 1152) / 44_100;
    expect(durationFromBytes(bufferOf(bytes))).toBeCloseTo(expected, 6);
  });

  it("пропускает ID3v2.4 и берёт число кадров из Xing", () => {
    const frameLength = 417;
    const header = new Uint8Array(10 + 20);
    writeAscii(header, 0, "ID3");
    header[3] = 4;
    header[6] = 0;
    header[7] = 0;
    header[8] = 0;
    header[9] = 20;
    const frames = new Uint8Array(frameLength * 2);
    for (let index = 0; index < 2; index += 1) {
      const offset = index * frameLength;
      frames[offset] = 0xff;
      frames[offset + 1] = 0xfb;
      frames[offset + 2] = 0x90;
      frames[offset + 3] = 0x00;
    }
    writeAscii(frames, 4 + 32, "Xing");
    const view = new DataView(frames.buffer);
    view.setUint32(4 + 32 + 4, 1, false);
    view.setUint32(4 + 32 + 8, 200, false);
    const expected = (200 * 1152) / 44_100;
    expect(durationFromBytes(bufferOf(concat([header, frames])))).toBeCloseTo(
      expected,
      6,
    );
  });

  it("не распознаёт обрезанные и чужие данные", () => {
    expect(durationFromBytes(new ArrayBuffer(0))).toBeNull();
    expect(durationFromBytes(new ArrayBuffer(64))).toBeNull();
  });
});
