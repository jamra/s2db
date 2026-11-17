import {
  Field,
  Float32,
  Float64,
  RecordBatch,
  Schema,
  Struct,
  Table,
  Uint16,
  Uint32,
  Uint8,
  Utf8,
  makeData,
  tableToIPC,
  type Data,
  type DataType,
} from 'apache-arrow';

export type Column =
  | { name: string; type: 'UInt8'; values: Uint8Array }
  | { name: string; type: 'UInt16'; values: Uint16Array }
  | { name: string; type: 'UInt32'; values: Uint32Array }
  | { name: string; type: 'Float32'; values: Float32Array }
  | { name: string; type: 'Float64'; values: Float64Array }
  | { name: string; type: 'Utf8'; values: string[] };

function columnData(c: Column): Data<DataType> {
  switch (c.type) {
    case 'UInt8':
      return makeData({ type: new Uint8(), length: c.values.length, nullCount: 0, data: c.values });
    case 'UInt16':
      return makeData({ type: new Uint16(), length: c.values.length, nullCount: 0, data: c.values });
    case 'UInt32':
      return makeData({ type: new Uint32(), length: c.values.length, nullCount: 0, data: c.values });
    case 'Float32':
      return makeData({ type: new Float32(), length: c.values.length, nullCount: 0, data: c.values });
    case 'Float64':
      return makeData({ type: new Float64(), length: c.values.length, nullCount: 0, data: c.values });
    case 'Utf8': {
      const enc = new TextEncoder();
      const parts = c.values.map((s) => enc.encode(s));
      const offsets = new Int32Array(parts.length + 1);
      for (let i = 0; i < parts.length; i++) offsets[i + 1] = offsets[i]! + parts[i]!.length;
      const bytes = new Uint8Array(offsets[parts.length]!);
      parts.forEach((p, i) => bytes.set(p, offsets[i]!));
      return makeData({ type: new Utf8(), length: parts.length, nullCount: 0, valueOffsets: offsets, data: bytes });
    }
  }
}

/** One record batch, non-nullable columns, IPC *stream* format, no compression. */
export function toArrowStream(columns: Column[]): Uint8Array {
  const children = columns.map(columnData);
  const fields = columns.map((c, i) => new Field(c.name, children[i]!.type, false));
  const length = columns[0]?.values.length ?? 0;
  const data = makeData({ type: new Struct(fields), length, nullCount: 0, children });
  const batch = new RecordBatch(new Schema(fields), data);
  return tableToIPC(new Table([batch]), 'stream');
}
