import { tableFromIPC, Type, type DataType, type Table } from 'apache-arrow';

/** Expected Arrow column types, as named in CONTRACT.md. */
export type ColumnType = 'UInt8' | 'UInt16' | 'UInt32' | 'Float32' | 'Float64' | 'Utf8';

export type Schema = Record<string, ColumnType>;

export class SchemaError extends Error {
  constructor(endpoint: string, problems: string[]) {
    super(`${endpoint}: Arrow schema mismatch: ${problems.join('; ')}`);
    this.name = 'SchemaError';
  }
}

export function describeType(t: DataType): string {
  switch (t.typeId) {
    case Type.Int: {
      const it = t as unknown as { isSigned: boolean; bitWidth: number };
      return `${it.isSigned ? 'Int' : 'UInt'}${it.bitWidth}`;
    }
    case Type.Float: {
      const precision = (t as unknown as { precision: number }).precision;
      return ['Float16', 'Float32', 'Float64'][precision] ?? 'Float?';
    }
    case Type.Utf8:
      return 'Utf8';
    case Type.LargeUtf8:
      return 'LargeUtf8';
    case Type.Dictionary:
      return 'Dictionary';
    default:
      return Type[t.typeId] ?? String(t.typeId);
  }
}

/** Throws a SchemaError listing every column that is missing or has the wrong type. */
export function validateSchema(endpoint: string, table: Table, expected: Schema): void {
  const problems: string[] = [];
  for (const [name, want] of Object.entries(expected)) {
    const field = table.schema.fields.find((f) => f.name === name);
    if (!field) {
      problems.push(`missing column "${name}" (${want})`);
      continue;
    }
    const got = describeType(field.type);
    if (got !== want) problems.push(`column "${name}" is ${got}, expected ${want}`);
  }
  if (problems.length) throw new SchemaError(endpoint, problems);
}

type ArrayFor<T extends ColumnType> = T extends 'UInt8'
  ? Uint8Array
  : T extends 'UInt16'
    ? Uint16Array
  : T extends 'UInt32'
    ? Uint32Array
    : T extends 'Float32'
      ? Float32Array
      : T extends 'Float64'
        ? Float64Array
        : string[];

export type Decoded<S extends Schema> = { length: number } & { [K in keyof S]: ArrayFor<S[K]> };

const ctors = {
  UInt8: Uint8Array,
  UInt16: Uint16Array,
  UInt32: Uint32Array,
  Float32: Float32Array,
  Float64: Float64Array,
} as const;

/** Decode an IPC stream, validate it, and return one contiguous array per column. */
export function decodeArrow<S extends Schema>(endpoint: string, bytes: Uint8Array, expected: S): Decoded<S> {
  let table: Table;
  try {
    table = tableFromIPC(bytes);
  } catch (err) {
    throw new Error(`${endpoint}: response is not a valid Arrow IPC stream (${(err as Error).message})`);
  }
  validateSchema(endpoint, table, expected);
  const out: Record<string, unknown> = { length: table.numRows };
  for (const [name, type] of Object.entries(expected)) {
    const col = table.getChild(name)!;
    if (type === 'Utf8') {
      const strings = new Array<string>(col.length);
      let i = 0;
      for (const v of col) strings[i++] = v as string;
      out[name] = strings;
    } else {
      const arr = col.toArray();
      // toArray() concatenates chunks; guard against exotic encodings anyway.
      out[name] = arr instanceof ctors[type] ? arr : ctors[type].from(arr as ArrayLike<number>);
    }
  }
  return out as Decoded<S>;
}

const OBJECT_ATTRS = {
  dataset: 'UInt16',
  kind: 'Utf8',
  route: 'Utf8',
  updated_at: 'UInt32',
  attr1: 'Float32',
  attr2: 'Float32',
} as const;

export const POINTS_SCHEMA = { id: 'UInt32', lng: 'Float64', lat: 'Float64', heading: 'Float32', speed: 'Float32', ...OBJECT_ATTRS } as const;
export const AGGREGATE_SCHEMA = { token: 'Utf8', level: 'UInt8', count: 'UInt32' } as const;
export const ZONE_COUNTS_SCHEMA = { zone_id: 'UInt32', count: 'UInt32' } as const;
export const KNN_SCHEMA = { id: 'UInt32', lng: 'Float64', lat: 'Float64', distance_m: 'Float64', ...OBJECT_ATTRS } as const;
