# aisstream.io fixtures

One websocket frame per line.

- `capture.jsonl`: **recorded live** from aisstream.io for NY Harbor (the feeder's bounding
  box) on 2026-11-17 05:38–05:54 UTC: the first 60 frames of the connection (starting with
  aisstream's `SubscriptionConfirmation`) plus the 6 `StaticDataReport` frames seen in the
  first 16 minutes. 45 vessels; PositionReport, StandardClassBPositionReport, ShipStaticData
  and StaticDataReport. Frames are verbatim: they hold no credentials (the API key is only in
  the subscription the client sends, which is never logged). MMSIs, names and positions are
  public AIS broadcasts.
- `stream.jsonl`: hand-written frames in aisstream's published schema
  (`github.com/aisstream/ais-message-models`) for cases the capture lacks:
  ExtendedClassBPositionReport, a BaseStationReport (ignored), a report with no position fix
  (`Latitude = 91` / `Longitude = 181`), out-of-order reports, static data before position.
- `malformed.jsonl`: truncated, wrongly typed and partial frames. The parser must skip them
  without panicking (the `time_utc: "garbage"` row is still usable and falls back to the
  receive time).
- `error.json`: the frame aisstream sends before closing on a bad subscription.

To record a new capture, run the server with `AISSTREAM_API_KEY` set and
`RUST_LOG=s2db_server::feeds::ais=trace`, then take the text after `ais frame: ` from the
log. Raw frames are logged at trace level; the subscription message (which holds the key) is
never logged.
