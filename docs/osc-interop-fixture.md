# OSC byte fixture provenance

The UDP interoperability test in `engine/src/osc/server/tests.rs` uses fixed OSC
1.0 datagram bytes. The two command vectors (`/cassist/subscribe` with integer
`1`, and `/cassist/output/kitchen/volume` with float `0.5`) are output from the
`rosc` 0.11.4 encoder. Initial-state and changed-volume feedback vectors were
captured from Cassist's listener after sending those commands and are pinned in
the test as the expected response contract.

## Repeat the command-byte generation

This uses a throwaway project outside the checkout. It prints the two encoded
vectors as lowercase hex, one per line. Compare them to the `SUBSCRIBE` and
`SET_HALF` constants in the test (ignoring whitespace and `0x` prefixes). The
project and dependency are not retained in the repository.

```sh
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/src"
cat >"$work/Cargo.toml" <<'EOF'
[package]
name = "osc-fixture-generator"
version = "0.0.0"
edition = "2021"

[dependencies]
rosc = "=0.11.4"
EOF
cat >"$work/src/main.rs" <<'EOF'
use rosc::{encoder, OscMessage, OscPacket, OscType};

fn show(address: &str, args: Vec<OscType>) {
    let packet = OscPacket::Message(OscMessage {
        addr: address.to_owned(),
        args,
    });
    let bytes = encoder::encode(&packet).expect("valid OSC message");
    for byte in bytes {
        print!("{byte:02x}");
    }
    println!();
}

fn main() {
    show("/cassist/subscribe", vec![OscType::Int(1)]);
    show(
        "/cassist/output/kitchen/volume",
        vec![OscType::Float(0.5)],
    );
}
EOF
cargo run --manifest-path "$work/Cargo.toml" --offline --quiet
```

This pins encoder-format compatibility for valid OSC commands. It does not
prove live-peer acceptance or compatibility with TouchOSC, QLab, a mixing desk,
or a physical device. Invalid-input behavior is covered separately by the
existing server/parser tests; this fixture makes no malformed-input or security
claim.
