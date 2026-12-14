# Offline gateway worker

The Rust scenarios start the shipping gateway for normal command and protocol checks. A separate Cargo example builds the same commands, queue, providers and storage with local substitutes for the OS credential store, HTTP transport and file replacement failures. This lets the suite exercise paid-request handling without credentials, network access or delays from the OS.

Build with `cargo build --manifest-path gateway/Cargo.toml --locked --offline --example offline-worker`. The example is never included in a release. Use only the synthetic inputs created by the scenarios in temporary directories.
