import { describe, expect, it } from "vitest";

import { patchStemModel } from "../src/model-shape";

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

function modelBytes(batchParam: string | null, frames = 256): Uint8Array {
  const batch = batchParam === null ? dimValue(1) : dimParam(batchParam);
  const valueDims = [batch, dimValue(4), dimValue(3072), dimValue(frames)];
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

interface DimInfo {
  value: number | null;
  param: string | null;
}

function decodeDims(valueInfoBytes: Uint8Array): DimInfo[] {
  const type = decodeFields(valueInfoBytes).find((f) => f.number === 2);
  const tensor = type ? decodeFields(type.payload).find((f) => f.number === 1) : undefined;
  const shape = tensor
    ? decodeFields(tensor.payload).find((f) => f.number === 2)
    : undefined;
  const dims = shape ? decodeFields(shape.payload).filter((f) => f.number === 1) : [];
  return dims.map((dim) => {
    let value: number | null = null;
    let param: string | null = null;
    for (const field of decodeFields(dim.payload)) {
      if (field.number === 1 && field.wire === 0) {
        value = readVarint(field.payload, 0)[0];
      } else if (field.number === 2 && field.wire === 2) {
        param = new TextDecoder().decode(field.payload);
      }
    }
    return { value, param };
  });
}

function batchDimIsUnnamed(valueInfoBytes: Uint8Array): boolean {
  const dims = decodeDims(valueInfoBytes);
  if (dims.length !== 4) {
    return false;
  }
  // У размерности батча не осталось ни dim_value, ни dim_param.
  return dims[0].value === null && dims[0].param === null;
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

describe("patchStemModel", () => {
  it("убирает имя batch_size и ставит 64 кадра у входа и выхода", () => {
    const source = modelBytes("batch_size", 256);
    const patched = patchStemModel(source, 64);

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
      expect(decodeDims(value)).toEqual([
        { value: null, param: null },
        { value: 4, param: null },
        { value: 3072, param: null },
        { value: 64, param: null },
      ]);
    }
  });

  it("сохраняет статический батч и меняет только кадры", () => {
    const source = modelBytes(null, 256);
    const patched = patchStemModel(source, 64);
    expect(patched).not.toBe(source);
    for (const value of graphInputsOutputs(patched)) {
      expect(decodeDims(value)).toEqual([
        { value: 1, param: null },
        { value: 4, param: null },
        { value: 3072, param: null },
        { value: 64, param: null },
      ]);
    }
  });

  it("сохраняет размерности с другими именами и все внешние поля", () => {
    const source = modelBytes("other_batch", 256);
    const patched = patchStemModel(source, 64);
    const text = new TextDecoder().decode(patched);
    expect(text).toContain("other_batch");
    expect(text).toContain("mdx");
    for (const value of graphInputsOutputs(patched)) {
      const dims = decodeDims(value);
      expect(dims[0]).toEqual({ value: null, param: "other_batch" });
      expect(dims[3]).toEqual({ value: 64, param: null });
    }
  });

  it("требует число кадров, кратное 32", () => {
    const source = modelBytes("batch_size", 256);
    expect(() => patchStemModel(source, 0)).toThrow(RangeError);
    expect(() => patchStemModel(source, 48)).toThrow(RangeError);
    expect(() => patchStemModel(source, 64.5)).toThrow(RangeError);
  });
});
