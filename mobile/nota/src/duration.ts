//! Быстрое чтение длительности прямо из заголовка файла.
//!
//! Медиаэлемент на iOS отдаёт метаданные части MP3 (ID3v2.4) только после
//! старта воспроизведения, поэтому импорт каждого такого файла ждал таймаут
//! пробы (4 секунды), а `preload = "auto"` заставлял WebKit тянуть в память
//! весь трек. Для популярных форматов длительность считается из уже
//! прочитанных байтов за доли миллисекунды; если разобрать не удалось —
//! вызывающий код, как и раньше, пробует медиаэлементом.

function validDuration(value: number): number | null {
  return Number.isFinite(value) && value > 0 ? value : null;
}

function ascii(bytes: Uint8Array, offset: number, length: number): string {
  let text = "";
  for (let index = 0; index < length; index += 1) {
    text += String.fromCharCode(bytes[offset + index] ?? 0);
  }
  return text;
}

function hasRange(bytes: Uint8Array, offset: number, length: number): boolean {
  return offset >= 0 && length >= 0 && offset + length <= bytes.length;
}

function readUint64(
  view: DataView,
  offset: number,
  littleEndian: boolean,
): number | null {
  const low = view.getUint32(offset + (littleEndian ? 0 : 4), littleEndian);
  const high = view.getUint32(offset + (littleEndian ? 4 : 0), littleEndian);
  if (high > 0x1f_ffff) {
    return null;
  }
  const value = high * 0x1_0000_0000 + low;
  return Number.isSafeInteger(value) ? value : null;
}

/** Длительность из байтов файла; `null` — формат не распознан. */
export function durationFromBytes(buffer: ArrayBuffer): number | null {
  const bytes = new Uint8Array(buffer);
  if (bytes.length < 16) {
    return null;
  }
  const view = new DataView(buffer);
  return (
    flacDuration(bytes, view) ??
    wavDuration(bytes, view) ??
    mp4Duration(bytes, view) ??
    mp3Duration(bytes, view)
  );
}

/** FLAC: STREAMINFO хранит частоту дискретизации и число сэмплов. */
function flacDuration(bytes: Uint8Array, view: DataView): number | null {
  if (bytes.length < 42 || ascii(bytes, 0, 4) !== "fLaC") {
    return null;
  }
  let offset = 4;
  while (hasRange(bytes, offset, 4)) {
    const header = bytes[offset];
    const type = header & 0x7f;
    const last = (header & 0x80) !== 0;
    const length =
      (bytes[offset + 1] << 16) | (bytes[offset + 2] << 8) | bytes[offset + 3];
    const body = offset + 4;
    if (!hasRange(bytes, body, length)) {
      return null;
    }
    if (type === 0 && length >= 34) {
      const sampleRate =
        (bytes[body + 10] << 12) |
        (bytes[body + 11] << 4) |
        (bytes[body + 12] >> 4);
      const high = bytes[body + 13] & 0x0f;
      const low = view.getUint32(body + 14, false);
      const totalSamples = high * 0x1_0000_0000 + low;
      if (sampleRate <= 0 || totalSamples <= 0) {
        return null;
      }
      return validDuration(totalSamples / sampleRate);
    }
    if (last) {
      break;
    }
    offset = body + length;
  }
  return null;
}

/** WAV/RF64: размер data делится на byteRate из fmt. */
function wavDuration(bytes: Uint8Array, view: DataView): number | null {
  const riff = ascii(bytes, 0, 4);
  if ((riff !== "RIFF" && riff !== "RF64") || ascii(bytes, 8, 4) !== "WAVE") {
    return null;
  }
  let offset = 12;
  let byteRate = 0;
  let formatOk = false;
  let rf64Data = 0;
  while (hasRange(bytes, offset, 8)) {
    const id = ascii(bytes, offset, 4);
    let size = view.getUint32(offset + 4, true);
    const body = offset + 8;
    if (id === "ds64" && size >= 24 && hasRange(bytes, body, size)) {
      rf64Data = readUint64(view, body + 8, true) ?? 0;
    } else if (id === "fmt " && size >= 16 && hasRange(bytes, body, 16)) {
      let format = view.getUint16(body, true);
      const channels = view.getUint16(body + 2, true);
      const sampleRate = view.getUint32(body + 4, true);
      byteRate = view.getUint32(body + 8, true);
      const blockAlign = view.getUint16(body + 12, true);
      if (format === 0xfffe && size >= 40 && hasRange(bytes, body, 40)) {
        format = view.getUint16(body + 24, true);
      }
      // PCM и IEEE float; редкие кодеки внутри WAV пусть проверит медиаэлемент.
      if (
        (format !== 1 && format !== 3) ||
        channels < 1 ||
        sampleRate < 1 ||
        byteRate < 1 ||
        blockAlign < 1
      ) {
        return null;
      }
      formatOk = true;
    } else if (id === "data") {
      if (size === 0xffff_ffff && rf64Data > 0) {
        size = rf64Data;
      }
      if (formatOk && byteRate > 0 && size > 0) {
        // Обрезанный файл не должен врать длительностью — отдаём медиаэлементу.
        if (!hasRange(bytes, body, size)) {
          return null;
        }
        return validDuration(size / byteRate);
      }
      return null;
    }
    if (size === 0xffff_ffff) {
      // RF64: data — последний чанк, дальше идти некуда.
      break;
    }
    const next = body + size + (size & 1);
    if (next <= offset || next > bytes.length) {
      break;
    }
    offset = next;
  }
  return null;
}

interface Mp4Box {
  type: string;
  body: number;
  end: number;
  next: number;
}

function readBox(
  bytes: Uint8Array,
  view: DataView,
  offset: number,
  limit: number,
): Mp4Box | null {
  if (offset + 8 > limit) {
    return null;
  }
  let size = view.getUint32(offset, false);
  const type = ascii(bytes, offset + 4, 4);
  let header = 8;
  if (size === 1) {
    if (offset + 16 > limit) {
      return null;
    }
    const large = readUint64(view, offset + 8, false);
    if (large === null) {
      return null;
    }
    size = large;
    header = 16;
  } else if (size === 0) {
    size = limit - offset;
  }
  if (size < header || offset + size > limit) {
    return null;
  }
  return { type, body: offset + header, end: offset + size, next: offset + size };
}

function findChildBox(
  bytes: Uint8Array,
  view: DataView,
  start: number,
  end: number,
  type: string,
): Mp4Box | null {
  let offset = start;
  while (offset + 8 <= end) {
    const box = readBox(bytes, view, offset, end);
    if (!box) {
      return null;
    }
    if (box.type === type) {
      return box;
    }
    offset = box.next;
  }
  return null;
}

/**
 * M4A/MP4: длительность в `moov > mvhd`. Проверяем и кодек в `stsd`,
 * чтобы файл с неподдерживаемым звуком не проскочил мимо пробы.
 */
function mp4Duration(bytes: Uint8Array, view: DataView): number | null {
  if (bytes.length < 16 || ascii(bytes, 4, 4) !== "ftyp") {
    return null;
  }
  const moov = findChildBox(bytes, view, 0, bytes.length, "moov");
  if (!moov) {
    return null;
  }
  const mvhd = findChildBox(bytes, view, moov.body, moov.end, "mvhd");
  if (!mvhd || mvhd.body + 4 > mvhd.end) {
    return null;
  }
  const version = bytes[mvhd.body];
  let timescale = 0;
  let duration: number | null = null;
  if (version === 0) {
    if (mvhd.body + 20 > mvhd.end) {
      return null;
    }
    timescale = view.getUint32(mvhd.body + 12, false);
    duration = view.getUint32(mvhd.body + 16, false);
  } else if (version === 1) {
    if (mvhd.body + 32 > mvhd.end) {
      return null;
    }
    timescale = view.getUint32(mvhd.body + 20, false);
    duration = readUint64(view, mvhd.body + 24, false);
  } else {
    return null;
  }
  if (!duration || timescale <= 0 || !mp4HasSupportedAudio(bytes, view, moov)) {
    return null;
  }
  return validDuration(duration / timescale);
}

function mp4HasSupportedAudio(
  bytes: Uint8Array,
  view: DataView,
  moov: Mp4Box,
): boolean {
  let offset = moov.body;
  while (offset + 8 <= moov.end) {
    const trak = readBox(bytes, view, offset, moov.end);
    if (!trak) {
      return false;
    }
    if (trak.type === "trak") {
      const mdia = findChildBox(bytes, view, trak.body, trak.end, "mdia");
      const minf = mdia
        ? findChildBox(bytes, view, mdia.body, mdia.end, "minf")
        : null;
      const stbl = minf
        ? findChildBox(bytes, view, minf.body, minf.end, "stbl")
        : null;
      const stsd = stbl
        ? findChildBox(bytes, view, stbl.body, stbl.end, "stsd")
        : null;
      if (stsd && stsd.body + 8 <= stsd.end) {
        const count = view.getUint32(stsd.body + 4, false);
        let entry = stsd.body + 8;
        for (let index = 0; index < count && entry + 8 <= stsd.end; index += 1) {
          const size = view.getUint32(entry, false);
          const format = ascii(bytes, entry + 4, 4);
          if (format === "mp4a" || format === "alac") {
            return true;
          }
          if (size < 8) {
            break;
          }
          entry += size;
        }
      }
    }
    offset = trak.next;
  }
  return false;
}

interface Mp3Frame {
  offset: number;
  frameLength: number;
  samplesPerFrame: number;
  sampleRate: number;
  versionBits: number;
  layerBits: number;
  channelMode: number;
}

const MP3_BITRATES_MPEG1: Record<number, number[]> = {
  1: [0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448],
  2: [0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384],
  3: [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320],
};

const MP3_BITRATES_MPEG2: Record<number, number[]> = {
  1: [0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256],
  2: [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],
  3: [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],
};

const MP3_SAMPLE_RATES: Record<number, number[]> = {
  3: [44100, 48000, 32000],
  2: [22050, 24000, 16000],
  0: [11025, 12000, 8000],
};

function parseMp3Frame(
  bytes: Uint8Array,
  view: DataView,
  offset: number,
): Mp3Frame | null {
  if (offset + 4 > bytes.length) {
    return null;
  }
  if (bytes[offset] !== 0xff || (bytes[offset + 1] & 0xe0) !== 0xe0) {
    return null;
  }
  const versionBits = (bytes[offset + 1] >> 3) & 0x03;
  const layerBits = (bytes[offset + 1] >> 1) & 0x03;
  const bitrateIndex = (bytes[offset + 2] >> 4) & 0x0f;
  const sampleRateIndex = (bytes[offset + 2] >> 2) & 0x03;
  const padding = (bytes[offset + 2] >> 1) & 0x01;
  const channelMode = (bytes[offset + 3] >> 6) & 0x03;
  if (
    versionBits === 1 ||
    layerBits === 0 ||
    bitrateIndex === 0 ||
    bitrateIndex === 15 ||
    sampleRateIndex === 3
  ) {
    return null;
  }
  const layer = 4 - layerBits;
  const table = versionBits === 3 ? MP3_BITRATES_MPEG1 : MP3_BITRATES_MPEG2;
  const bitrate = table[layer][bitrateIndex] * 1000;
  const sampleRate = MP3_SAMPLE_RATES[versionBits][sampleRateIndex];
  if (bitrate <= 0 || sampleRate <= 0) {
    return null;
  }
  let frameLength: number;
  let samplesPerFrame: number;
  if (layer === 1) {
    frameLength = Math.floor((12 * bitrate) / sampleRate + padding) * 4;
    samplesPerFrame = 384;
  } else if (layer === 2) {
    frameLength = Math.floor((144 * bitrate) / sampleRate) + padding;
    samplesPerFrame = 1152;
  } else {
    frameLength =
      Math.floor(((versionBits === 3 ? 144 : 72) * bitrate) / sampleRate) +
      padding;
    samplesPerFrame = versionBits === 3 ? 1152 : 576;
  }
  if (frameLength < 4) {
    return null;
  }
  return {
    offset,
    frameLength,
    samplesPerFrame,
    sampleRate,
    versionBits,
    layerBits,
    channelMode,
  };
}

function findFirstMp3Frame(
  bytes: Uint8Array,
  view: DataView,
  start: number,
): Mp3Frame | null {
  const limit = Math.min(bytes.length - 4, start + 65_536);
  for (let offset = Math.max(0, start); offset <= limit; offset += 1) {
    const frame = parseMp3Frame(bytes, view, offset);
    if (!frame) {
      continue;
    }
    const nextOffset = offset + frame.frameLength;
    if (nextOffset + 4 <= bytes.length) {
      const next = parseMp3Frame(bytes, view, nextOffset);
      if (
        next &&
        next.versionBits === frame.versionBits &&
        next.layerBits === frame.layerBits &&
        next.sampleRate === frame.sampleRate
      ) {
        return frame;
      }
    } else if (nextOffset >= bytes.length - 4) {
      return frame;
    }
  }
  return null;
}

function mp3HeaderFrames(
  bytes: Uint8Array,
  view: DataView,
  frame: Mp3Frame,
): number | null {
  const mono = frame.channelMode === 3;
  // Layer III = 1, Layer II = 2, Layer I = 3 в двух битах заголовка.
  if (frame.layerBits !== 1) {
    return null;
  }
  if (frame.versionBits === 3) {
    const xing = frame.offset + 4 + (mono ? 17 : 32);
    const count = xingFrames(bytes, view, xing);
    if (count !== null) {
      return count;
    }
    const vbri = frame.offset + 36;
    if (hasRange(bytes, vbri, 18) && ascii(bytes, vbri, 4) === "VBRI") {
      const frames = view.getUint32(vbri + 14, false);
      if (frames > 0) {
        return frames;
      }
    }
  } else {
    const xing = frame.offset + 4 + (mono ? 9 : 17);
    const count = xingFrames(bytes, view, xing);
    if (count !== null) {
      return count;
    }
  }
  return null;
}

function xingFrames(
  bytes: Uint8Array,
  view: DataView,
  offset: number,
): number | null {
  if (!hasRange(bytes, offset, 12)) {
    return null;
  }
  const tag = ascii(bytes, offset, 4);
  if (tag !== "Xing" && tag !== "Info") {
    return null;
  }
  const flags = view.getUint32(offset + 4, false);
  if ((flags & 1) === 0) {
    return null;
  }
  const frames = view.getUint32(offset + 8, false);
  return frames > 0 ? frames : null;
}

function mp3Duration(bytes: Uint8Array, view: DataView): number | null {
  let start = 0;
  if (hasRange(bytes, 0, 10) && ascii(bytes, 0, 3) === "ID3") {
    if (
      (bytes[6] & 0x80) !== 0 ||
      (bytes[7] & 0x80) !== 0 ||
      (bytes[8] & 0x80) !== 0 ||
      (bytes[9] & 0x80) !== 0
    ) {
      return null;
    }
    const size =
      (bytes[6] << 21) | (bytes[7] << 14) | (bytes[8] << 7) | bytes[9];
    start = 10 + size;
    // ID3v2.4 с флагом футера: после тега идут ещё 10 байт.
    if (bytes[3] === 4 && (bytes[5] & 0x10) !== 0) {
      start += 10;
    }
    if (start >= bytes.length) {
      return null;
    }
  }
  const first = findFirstMp3Frame(bytes, view, start);
  if (!first) {
    return null;
  }
  const byHeader = mp3HeaderFrames(bytes, view, first);
  if (byHeader !== null) {
    return validDuration(
      (byHeader * first.samplesPerFrame) / first.sampleRate,
    );
  }
  // Без Xing/Info идём по кадрам — точно для CBR и VBR, пока цепочка цела.
  let end = bytes.length;
  if (end >= 128 && ascii(bytes, end - 128, 3) === "TAG") {
    end -= 128;
  }
  let position = first.offset;
  let frames = 0;
  let lastEnd = position;
  while (position + 4 <= end) {
    const frame = parseMp3Frame(bytes, view, position);
    if (
      !frame ||
      frame.versionBits !== first.versionBits ||
      frame.layerBits !== first.layerBits ||
      frame.sampleRate !== first.sampleRate ||
      position + frame.frameLength > end
    ) {
      break;
    }
    frames += 1;
    lastEnd = position + frame.frameLength;
    position = lastEnd;
    if (frames > 5_000_000) {
      return null;
    }
  }
  if (frames === 0) {
    return null;
  }
  const leftover = end - lastEnd;
  if (leftover > 128) {
    // Хвост после кадров — только известный тег, иначе цепочка оборвалась.
    const tail = ascii(bytes, lastEnd, 4);
    if (tail !== "APET" && !tail.startsWith("ID3") && tail !== "LYRI") {
      return null;
    }
  }
  return validDuration((frames * first.samplesPerFrame) / first.sampleRate);
}
