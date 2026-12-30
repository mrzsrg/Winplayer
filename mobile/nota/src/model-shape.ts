//! Подготовка ONNX-модели UVR MDX-Net к запуску в браузере.
//!
//! У исходной `UVR-MDX-NET-Voc_FT.onnx` размер батча задан символической
//! размерностью `batch_size` (`[batch_size, 4, 3072, 256]`) у входа и выхода.
//! ONNX Runtime строит план переиспользования буферов по статическим формам:
//! при статическом батче он держит почти все активации живыми до конца
//! `run` (пик GPU-буферов на WebGPU EP ~1,35 ГБ), а с именованной
//! размерностью `batch_size` — ~0,65 ГБ. iPhone не выдерживает и этого:
//! вкладка/ PWA убивается jetsam'ом на первом же инференсе.
//!
//! Здесь модель правится в двух местах:
//! 1. У размерности батча убирается имя (`dim_param`), чтобы ONNX Runtime
//!    не мог доказать равенство форм промежуточных тензоров и освобождал
//!    буферы по мере выполнения графа. Реальный батч по-прежнему приходит из
//!    формы входа `[1, 4, 3072, 64]` — он всегда равен 1.
//! 2. Время-кадровое измерение входа и выхода уменьшается с 256 до 64 кадров
//!    (модель полностью свёрточная по этому измерению: пять stride-2
//!    downsampling'ов требуют кратности 32, так что 64 — минимальный удобный
//!    размер). Активации и пик GPU-памяти падают ещё в 4 раза: на стенде
//!    Edge/WebGPU с `storageBufferCacheMode/defaultBufferCacheMode: "disabled"`
//!    пик буферов ~0,17 ГБ вместо ~0,65 ГБ при почти той же суммарной
//!    скорости (кусков больше, но каждый короче). Пайплайн STFT/iSTFT в
//!    `stem-core.ts` использует то же число кадров `STEM_FRAMES = 64`.
//!
//! Файл правится без сторонних зависимостей: обходим protobuf-поля
//! ModelProto → GraphProto → input/output → TypeProto → Tensor → Shape →
//! Dimension, удаляем у батча `dim_param` и заменяем `dim_value` у
//! последней размерности формы.

const WIRE_VARINT = 0;
const WIRE_FIXED64 = 1;
const WIRE_LEN = 2;
const WIRE_FIXED32 = 5;

const FIELD_MODEL_GRAPH = 7;
const FIELD_GRAPH_INPUT = 11;
const FIELD_GRAPH_OUTPUT = 12;
const FIELD_VALUE_INFO_TYPE = 2;
const FIELD_TYPE_TENSOR = 1;
const FIELD_TENSOR_SHAPE = 2;
const FIELD_SHAPE_DIM = 1;
const FIELD_DIM_DIM_VALUE = 1;
const FIELD_DIM_DIM_PARAM = 2;

/** Номер размерности формы, отвечающей за время (кадры), — последний. */
const FRAMES_DIM_INDEX = 3;
/** Пять stride-2 downsampling'ов в модели: время кратно 32. */
const FRAMES_MULTIPLE = 32;

// "batch_size" в байтах UTF-8.
const BATCH_DIM_PARAM = [98, 97, 116, 99, 104, 95, 115, 105, 122, 101];

interface PbField {
  number: number;
  wire: number;
  /** Начало и конец всего поля (ключ + значение) в исходном буфере. */
  start: number;
  end: number;
  /** Границы содержимого для length-delimited полей. */
  payloadStart: number;
  payloadEnd: number;
}

function readVarint(
  bytes: Uint8Array,
  start: number,
  end: number,
): { value: number; next: number } {
  let value = 0;
  let factor = 1;
  let pos = start;
  for (let i = 0; i < 10; i += 1) {
    if (pos >= end) {
      throw new Error("повреждён protobuf: обрыв varint");
    }
    const byte = bytes[pos];
    pos += 1;
    value += (byte & 0x7f) * factor;
    if ((byte & 0x80) === 0) {
      return { value, next: pos };
    }
    factor *= 128;
  }
  throw new Error("повреждён protobuf: слишком длинный varint");
}

function encodeVarint(value: number): Uint8Array {
  const out: number[] = [];
  let rest = value;
  do {
    let byte = rest % 128;
    rest = Math.floor(rest / 128);
    if (rest > 0) {
      byte |= 0x80;
    }
    out.push(byte);
  } while (rest > 0);
  return Uint8Array.from(out);
}

function scanFields(bytes: Uint8Array, start: number, end: number): PbField[] {
  const fields: PbField[] = [];
  let pos = start;
  while (pos < end) {
    const key = readVarint(bytes, pos, end);
    const fieldStart = pos;
    const number = Math.floor(key.value / 8);
    const wire = key.value % 8;
    pos = key.next;
    let payloadStart = pos;
    let payloadEnd = pos;
    if (number === 0) {
      throw new Error("повреждён protobuf: номер поля 0");
    }
    if (wire === WIRE_VARINT) {
      const value = readVarint(bytes, pos, end);
      pos = value.next;
    } else if (wire === WIRE_FIXED64) {
      pos += 8;
    } else if (wire === WIRE_LEN) {
      const length = readVarint(bytes, pos, end);
      payloadStart = length.next;
      payloadEnd = payloadStart + length.value;
      pos = payloadEnd;
    } else if (wire === WIRE_FIXED32) {
      pos += 4;
    } else {
      throw new Error(`повреждён protobuf: неподдерживаемый wire type ${wire}`);
    }
    if (pos > end) {
      throw new Error("повреждён protobuf: поле выходит за границы сообщения");
    }
    fields.push({
      number,
      wire,
      start: fieldStart,
      end: pos,
      payloadStart,
      payloadEnd,
    });
  }
  return fields;
}

function concatParts(parts: Uint8Array[], total: number): Uint8Array {
  const out = new Uint8Array(total);
  let offset = 0;
  for (const part of parts) {
    out.set(part, offset);
    offset += part.length;
  }
  return out;
}

function encodeLenField(number: number, payload: Uint8Array): Uint8Array {
  const key = encodeVarint(number * 8 + WIRE_LEN);
  const length = encodeVarint(payload.length);
  return concatParts(
    [key, length, payload],
    key.length + length.length + payload.length,
  );
}

function encodeVarintField(number: number, value: number): Uint8Array {
  const key = encodeVarint(number * 8 + WIRE_VARINT);
  const payload = encodeVarint(value);
  return concatParts([key, payload], key.length + payload.length);
}

type Transform = (field: PbField) => Uint8Array | null;

/**
 * Пересобирает сообщение, подменяя только выбранные length-delimited поля.
 * `transform` возвращает `null`, если поле надо оставить как есть, или новые
 * байты содержимого. Если ничего не изменилось, возвращается `null`.
 */
function rewriteMessage(
  bytes: Uint8Array,
  start: number,
  end: number,
  transform: Transform,
): Uint8Array | null {
  const fields = scanFields(bytes, start, end);
  const parts: Uint8Array[] = [];
  let total = 0;
  let changed = false;
  for (const field of fields) {
    const replacement = transform(field);
    if (replacement === null) {
      const raw = bytes.subarray(field.start, field.end);
      parts.push(raw);
      total += raw.length;
    } else {
      changed = true;
      const encoded = encodeLenField(field.number, replacement);
      parts.push(encoded);
      total += encoded.length;
    }
  }
  return changed ? concatParts(parts, total) : null;
}

function isBatchDimParam(bytes: Uint8Array, start: number, end: number): boolean {
  const length = end - start;
  if (length !== BATCH_DIM_PARAM.length) {
    return false;
  }
  for (let i = 0; i < length; i += 1) {
    if (bytes[start + i] !== BATCH_DIM_PARAM[i]) {
      return false;
    }
  }
  return true;
}

function rewriteBatchDimension(
  bytes: Uint8Array,
  start: number,
  end: number,
): Uint8Array | null {
  const fields = scanFields(bytes, start, end);
  const parts: Uint8Array[] = [];
  let total = 0;
  let changed = false;
  for (const field of fields) {
    if (
      field.number === FIELD_DIM_DIM_PARAM &&
      field.wire === WIRE_LEN &&
      isBatchDimParam(bytes, field.payloadStart, field.payloadEnd)
    ) {
      changed = true;
      continue;
    }
    const raw = bytes.subarray(field.start, field.end);
    parts.push(raw);
    total += raw.length;
  }
  return changed ? concatParts(parts, total) : null;
}

function rewriteFramesDimension(
  bytes: Uint8Array,
  start: number,
  end: number,
  frames: number,
): Uint8Array {
  const fields = scanFields(bytes, start, end);
  const valueField = encodeVarintField(FIELD_DIM_DIM_VALUE, frames);
  const parts: Uint8Array[] = [valueField];
  let total = valueField.length;
  for (const field of fields) {
    if (
      field.number === FIELD_DIM_DIM_VALUE ||
      field.number === FIELD_DIM_DIM_PARAM
    ) {
      continue;
    }
    const raw = bytes.subarray(field.start, field.end);
    parts.push(raw);
    total += raw.length;
  }
  return concatParts(parts, total);
}

function rewriteShape(
  bytes: Uint8Array,
  start: number,
  end: number,
  frames: number,
): Uint8Array | null {
  const fields = scanFields(bytes, start, end);
  const parts: Uint8Array[] = [];
  let total = 0;
  let changed = false;
  let dimIndex = 0;
  for (const field of fields) {
    let replacement: Uint8Array | null = null;
    if (field.number === FIELD_SHAPE_DIM && field.wire === WIRE_LEN) {
      if (dimIndex === 0) {
        replacement = rewriteBatchDimension(
          bytes,
          field.payloadStart,
          field.payloadEnd,
        );
      } else if (dimIndex === FRAMES_DIM_INDEX) {
        replacement = rewriteFramesDimension(
          bytes,
          field.payloadStart,
          field.payloadEnd,
          frames,
        );
      }
      dimIndex += 1;
    }
    if (replacement === null) {
      const raw = bytes.subarray(field.start, field.end);
      parts.push(raw);
      total += raw.length;
    } else {
      changed = true;
      const encoded = encodeLenField(field.number, replacement);
      parts.push(encoded);
      total += encoded.length;
    }
  }
  return changed ? concatParts(parts, total) : null;
}

function rewriteTensor(
  bytes: Uint8Array,
  start: number,
  end: number,
  frames: number,
): Uint8Array | null {
  return rewriteMessage(bytes, start, end, (field) =>
    field.number === FIELD_TENSOR_SHAPE && field.wire === WIRE_LEN
      ? rewriteShape(bytes, field.payloadStart, field.payloadEnd, frames)
      : null,
  );
}

function rewriteType(
  bytes: Uint8Array,
  start: number,
  end: number,
  frames: number,
): Uint8Array | null {
  return rewriteMessage(bytes, start, end, (field) =>
    field.number === FIELD_TYPE_TENSOR && field.wire === WIRE_LEN
      ? rewriteTensor(bytes, field.payloadStart, field.payloadEnd, frames)
      : null,
  );
}

function rewriteValueInfo(
  bytes: Uint8Array,
  start: number,
  end: number,
  frames: number,
): Uint8Array | null {
  return rewriteMessage(bytes, start, end, (field) =>
    field.number === FIELD_VALUE_INFO_TYPE && field.wire === WIRE_LEN
      ? rewriteType(bytes, field.payloadStart, field.payloadEnd, frames)
      : null,
  );
}

function rewriteGraph(
  bytes: Uint8Array,
  start: number,
  end: number,
  frames: number,
): Uint8Array | null {
  return rewriteMessage(bytes, start, end, (field) =>
    (field.number === FIELD_GRAPH_INPUT ||
      field.number === FIELD_GRAPH_OUTPUT) &&
    field.wire === WIRE_LEN
      ? rewriteValueInfo(bytes, field.payloadStart, field.payloadEnd, frames)
      : null,
  );
}

/**
 * Готовит вход и выход модели к пайплайну стемов: убирает имя `batch_size`
 * у размерности батча и выставляет `frames` кадров (кратно 32) у последней
 * размерности формы. Возвращает новый буфер (или исходный, если менять
 * нечего).
 */
export function patchStemModel(bytes: Uint8Array, frames: number): Uint8Array {
  if (!Number.isInteger(frames) || frames <= 0 || frames % FRAMES_MULTIPLE !== 0) {
    throw new RangeError(
      `число кадров модели должно быть положительным и кратным ${FRAMES_MULTIPLE}`,
    );
  }
  const rewritten = rewriteMessage(bytes, 0, bytes.length, (field) =>
    field.number === FIELD_MODEL_GRAPH && field.wire === WIRE_LEN
      ? rewriteGraph(bytes, field.payloadStart, field.payloadEnd, frames)
      : null,
  );
  return rewritten ?? bytes;
}
