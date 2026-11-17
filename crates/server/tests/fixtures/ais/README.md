# aisstream.io fixtures

These were **not recorded live**: no `AISSTREAM_API_KEY` was available when the feeder was
written. They follow aisstream.io's published message schema
(`github.com/aisstream/ais-message-models`, `type-definition.yaml`) and the shape of real
frames: `MetaData.time_utc` like `2026-11-16 14:02:11.523117981 +0000 UTC`, names padded
with spaces or `@`, `MMSI_String` sent as a number, and the "not available" sentinels
`TrueHeading = 511`, `Cog = 360`, `Sog = 102.3`, `Latitude = 91` / `Longitude = 181`.
Positions and names are set in NY Harbor.

- `stream.jsonl`: one websocket frame per line. It has PositionReport, ShipStaticData,
  StandardClassBPositionReport, StaticDataReport (parts A and B),
  ExtendedClassBPositionReport, a BaseStationReport (ignored) and a report with no position fix.
- `malformed.jsonl`: truncated, wrongly typed and partial frames. The parser must skip them
  without panicking (the `time_utc: "garbage"` row is still usable and falls back to the
  receive time).
- `error.json`: the frame aisstream sends before closing on a bad subscription.

To replace them with a real capture, run the server with `AISSTREAM_API_KEY` set and
`RUST_LOG=s2db_server::feeds::ais=trace`. Raw frames are logged at trace level; the
subscription message (which holds the key) is never logged.
