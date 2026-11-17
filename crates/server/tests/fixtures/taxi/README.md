# TLC yellow taxi fixtures

Tiny slices of the official TLC Parquet files (https://d37ci6vzurychx.cloudfront.net/trip-data/yellow_tripdata_YYYY-MM.parquet):

- `yellow_tripdata_2010-01_sample.parquet`: 300 good rows + 15 zero-coordinate + 10 out-of-NYC rows, 100-row row groups, zstd.
  Columns: vendor_id, pickup_datetime/dropoff_datetime (Utf8 local time), trip_distance, pickup_/dropoff_longitude/latitude, payment_type (CAS/Cas/CRE/Cre/No /Dis), ...
- `yellow_tripdata_2009-01_sample.parquet`: 100 good + 25 bad rows. 2009 names: vendor_name, Trip_Pickup_DateTime, Start_Lon/Start_Lat, End_Lon/End_Lat, Payment_Type (CASH/Cash/Credit/CREDIT/No Charge/Dispute).

Regenerate: `python -I make_fixture.py <src.parquet> <dst.parquet> <n_good> <lng_col> <lat_col>` (needs pyarrow).

Used by `crates/server/tests/taxi.rs` (loader `taxi`, `src/loaders/taxi.rs`).
