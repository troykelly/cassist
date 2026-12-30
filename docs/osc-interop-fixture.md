# OSC byte fixture provenance

The UDP interoperability test in `engine/src/osc/server/tests.rs` uses fixed OSC
1.0 datagram bytes. The subscribe and volume-command datagrams were generated
locally with the encoder from `rosc` 0.11.4 (`rosc::encoder::encode` on a single
`OscPacket::Message` with the address and typed arguments named beside each
constant). The initial-state and changed-volume feedback bytes were captured
from Cassist's listener after feeding it those encoded command datagrams, then
checked against the supported OSC address/type/value contract. `rosc` is not
vendored and is not a project dependency; this fixture retains only the small
wire vectors.

This is byte-format compatibility evidence against an independent library's
encoder. It is not a live-peer test, and it does not establish compatibility
with TouchOSC, QLab, a mixing desk, or any physical device.
