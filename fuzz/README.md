# Fuzz targets

Dev-only, outside the main workspace (`cargo-fuzz` with `libfuzzer-sys`, nightly toolchain).

```sh
cargo install cargo-fuzz        # once
cd fuzz
cargo +nightly fuzz run frame_payload -- -max_total_time=60
```

Targets: `frame_payload` (wire decoders and re-encode), `motion_seq` (motion datagram and the
sequence gate against a model), `discovery_txt` (announcement parsing), `gestures_parse` (saved
settings). Each asserts its invariant in `fuzz_targets/`. A crash is written to `fuzz/artifacts/`;
replay it with `cargo +nightly fuzz run <target> artifacts/<target>/<file>`.
