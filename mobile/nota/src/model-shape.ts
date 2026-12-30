//! Подготовка ONNX-модели UVR MDX-Net к запуску в браузере.
//!
//! У исходной `UVR-MDX-NET-Voc_FT.onnx` размер батча задан символической
//! размерностью `batch_size` (`[batch_size, 4, 3072, 256]`) у входа и выхода.
//! ONNX Runtime строит план переиспользования буферов по статическим формам:
//! при одинаковых символах у всех промежуточных тензоров он считает их
//! совместимыми по размеру и «сцепляет» одним буфером через весь граф. На
//! WebGPU EP это держит почти все активации живыми до конца `run`: пик
//! GPU-буферов ~1,35 ГБ вместо ~0,65 ГБ (и ~1,74 ГБ с режимом кэша по
//! умолчанию), чего iPhone не выдерживает.
//!
//! Если убрать у размерности батча имя (`dim_param`), ONNX Runtime не может
//! доказать равенство форм промежуточных тензоров на этапе загрузки сессии и
//! выделяет/освобождает буферы по мере выполнения графа. Реальный размер
//! батча по-прежнему приходит из формы входного тензора `[1, 4, 3072, 256]`,
//! поэтому результат модели не меняется — батч в пайплайне всегда равен 1.
//!
//! Файл правится без сторонних зависимостей: обходим protobuf-поля
//! ModelProto → GraphProto → input/output → TypeProto → Tensor → Shape →
//! Dimension и удаляем у нужной размерности поле `dim_param`.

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
const FIELD_DIM_DIM_PARAM = 2;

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

function rewriteDimension(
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

function rewriteShape(
  bytes: Uint8Array,
  start: number,
  end: number,
): Uint8Array | null {
  return rewriteMessage(bytes, start, end, (field) =>
    field.number === FIELD_SHAPE_DIM && field.wire === WIRE_LEN
      ? rewriteDimension(bytes, field.payloadStart, field.payloadEnd)
      : null,
  );
}

function rewriteTensor(
  bytes: Uint8Array,
  start: number,
  end: number,
): Uint8Array | null {
  return rewriteMessage(bytes, start, end, (field) =>
    field.number === FIELD_TENSOR_SHAPE && field.wire === WIRE_LEN
      ? rewriteShape(bytes, field.payloadStart, field.payloadEnd)
      : null,
  );
}

function rewriteType(
  bytes: Uint8Array,
  start: number,
  end: number,
): Uint8Array | null {
  return rewriteMessage(bytes, start, end, (field) =>
    field.number === FIELD_TYPE_TENSOR && field.wire === WIRE_LEN
      ? rewriteTensor(bytes, field.payloadStart, field.payloadEnd)
      : null,
  );
}

function rewriteValueInfo(
  bytes: Uint8Array,
  start: number,
  end: number,
): Uint8Array | null {
  return rewriteMessage(bytes, start, end, (field) =>
    field.number === FIELD_VALUE_INFO_TYPE && field.wire === WIRE_LEN
      ? rewriteType(bytes, field.payloadStart, field.payloadEnd)
      : null,
  );
}

function rewriteGraph(
  bytes: Uint8Array,
  start: number,
  end: number,
): Uint8Array | null {
  return rewriteMessage(bytes, start, end, (field) =>
    (field.number === FIELD_GRAPH_INPUT ||
      field.number === FIELD_GRAPH_OUTPUT) &&
    field.wire === WIRE_LEN
      ? rewriteValueInfo(bytes, field.payloadStart, field.payloadEnd)
      : null,
  );
}

/**
 * Убирает имя `batch_size` у размерности батча входа и выхода ONNX-модели.
 * Возвращает новый буфер (или исходный, если менять нечего).
 */
export function undefineModelBatchDimension(bytes: Uint8Array): Uint8Array {
  const rewritten = rewriteMessage(bytes, 0, bytes.length, (field) =>
    field.number === FIELD_MODEL_GRAPH && field.wire === WIRE_LEN
      ? rewriteGraph(bytes, field.payloadStart, field.payloadEnd)
      : null,
  );
  return rewritten ?? bytes;
}
