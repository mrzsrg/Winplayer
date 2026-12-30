import { describe, expect, it } from "vitest";

import { undefineModelBatchDimension } from "../src/model-shape";

const enc = (text: string): Uint8Array => new TextEncoder().encode(text);

function varint(value: number): number[] {
  const out: number[] = [];
  let rest = value;
  do {
    let byte = rest & 0x7f;
    rest >>>= 7;
    if (rest > 0) {
      byte |= 0x80;
    }
    out.push(byte);
  } while (rest > 0);
  return out;
}

function concat(parts: Array<number[] | Uint8Array>): Uint8Array {
  const total = parts.reduce((sum, part) => sum + part.length, 0);
  const out = new Uint8Array(total);
  let offset = 0;
  for (const part of parts) {
    out.set(part, offset);
    offset += part.length;
  }
  return out;
}

function lenField(number: number, payload: Uint8Array): Uint8Array {
  return concat([varint(number * 8 + 2), varint(payload.length), payload]);
}

function varintField(number: number, value: number): Uint8Array {
  return concat([varint(number * 8), varint(value)]);
}

function dimValue(value: number): Uint8Array {
  return varintField(1, value);
}

function dimParam(name: string): Uint8Array {
  return lenField(2, enc(name));
}

function valueInfo(name: string, dims: Uint8Array[]): Uint8Array {
  const shape = concat(dims.map((dim) => lenField(1, dim)));
  const tensor = concat([varintField(1, 1), lenField(2, shape)]);
  const type = lenField(1, tensor);
  return concat([lenField(1, enc(name)), lenField(2, type)]);
}

function modelBytes(batchParam: string | null): Uint8Array {
  const batch = batchParam === null ? dimValue(1) : dimParam(batchParam);
  const valueDims = [batch, dimValue(4), dimValue(3072), dimValue(256)];
  const input = valueInfo("input", valueDims);
  const output = valueInfo("output", valueDims);
  const graph = concat([
    lenField(2, enc("mdx")),
    lenField(11, input),
    lenField(12, output),
  ]);
  return concat([varintField(1, 9), lenField(7, graph)]);
}

interface DecodedField {
  number: number;
  wire: number;
  payload: Uint8Array;
}

function readVarint(bytes: Uint8Array, pos: number): [number, number] {
  let value = 0;
  let shift = 0;
  let at = pos;
  while (true) {
    const byte = bytes[at];
    at += 1;
    value |= (byte & 0x7f) << shift;
    if ((byte & 0x80) === 0) {
      return [value, at];
    }
    shift += 7;
  }
}

function decodeFields(bytes: Uint8Array): DecodedField[] {
  const fields: DecodedField[] = [];
  let pos = 0;
  while (pos < bytes.length) {
    const [key, afterKey] = readVarint(bytes, pos);
    const number = Math.floor(key / 8);
    const wire = key % 8;
    pos = afterKey;
    if (wire === 0) {
      const [, next] = readVarint(bytes, pos);
      fields.push({ number, wire, payload: bytes.subarray(afterKey, next) });
      pos = next;
    } else if (wire === 2) {
      const [length, start] = readVarint(bytes, pos);
      const end = start + length;
      fields.push({ number, wire, payload: bytes.subarray(start, end) });
      pos = end;
    } else {
      throw new Error(`неожиданный wire type ${wire}`);
    }
  }
  return fields;
}

function batchDimIsUnnamed(valueInfoBytes: Uint8Array): boolean {
  const type = decodeFields(valueInfoBytes).find((f) => f.number === 2);
  const tensor = type ? decodeFields(type.payload).find((f) => f.number === 1) : undefined;
  const shape = tensor
    ? decodeFields(tensor.payload).find((f) => f.number === 2)
    : undefined;
  const dims = shape ? decodeFields(shape.payload).filter((f) => f.number === 1) : [];
  if (dims.length !== 4) {
    return false;
  }
  const batchFields = decodeFields(dims[0].payload);
  // У размерности батча не осталось ни dim_value, ни dim_param.
  return batchFields.length === 0;
}

function graphInputsOutputs(bytes: Uint8Array): Uint8Array[] {
  const graph = decodeFields(bytes).find((f) => f.number === 7);
  if (!graph) {
    throw new Error("нет graph");
  }
  return decodeFields(graph.payload)
    .filter((f) => f.number === 11 || f.number === 12)
    .map((f) => f.payload);
}

describe("undefineModelBatchDimension", () => {
  it("убирает имя batch_size у входа и выхода, сохраняя остальные размеры", () => {
    const source = modelBytes("batch_size");
    const patched = undefineModelBatchDimension(source);

    expect(patched.byteLength).toBeLessThan(source.byteLength);
    expect(new TextDecoder().decode(patched)).not.toContain("batch_size");
    const values = graphInputsOutputs(patched);
    expect(values).toHaveLength(2);
    const names = values.map((value) =>
      new TextDecoder().decode(
        decodeFields(value).find((f) => f.number === 1)?.payload ?? new Uint8Array(),
      ),
    );
    expect(names).toEqual(["input", "output"]);
    for (const value of values) {
      expect(batchDimIsUnnamed(value)).toBe(true);
    }
  });

  it("не трогает статический батч и возвращает исходные байты", () => {
    const source = modelBytes(null);
    const patched = undefineModelBatchDimension(source);
    expect(patched).toBe(source);
    expect(patched.byteLength).toBe(source.byteLength);
  });

  it("сохраняет размерности с другими именами и все внешние поля", () => {
    const source = modelBytes("other_batch");
    const patched = undefineModelBatchDimension(source);
    expect(patched).toBe(source);
    expect(new TextDecoder().decode(patched)).toContain("other_batch");
    expect(new TextDecoder().decode(patched)).toContain("mdx");
  });
});
