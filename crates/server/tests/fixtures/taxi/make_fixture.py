import sys, pyarrow as pa, pyarrow.parquet as pq, pyarrow.compute as pc
src, dst, n_good = sys.argv[1], sys.argv[2], int(sys.argv[3])
f = pq.ParquetFile(src)
it = f.iter_batches(batch_size=500_000)
b = pa.Table.from_batches([next(it)])
lng, lat = b.column(sys.argv[4]), b.column(sys.argv[5])
zero = pc.equal(lng, 0)
far = pc.and_(pc.not_equal(lng, 0), pc.or_(pc.less(lng, -74.3), pc.greater(lat, 41.0)))
idx = list(range(n_good))
idx += [i for i, z in enumerate(zero.to_pylist()) if z and i >= n_good][:15]
idx += [i for i, z in enumerate(far.to_pylist()) if z and i >= n_good][:10]
idx.sort()
t = b.take(pa.array(idx)).replace_schema_metadata(None)
pq.write_table(t, dst, row_group_size=100, compression="zstd")
print(dst, t.num_rows, "rows;", len(idx) - n_good, "bad")
