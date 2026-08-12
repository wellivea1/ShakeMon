# Integration-test routing

Cargo discovers integration tests at each owning package boundary. The complete
fixture-to-manifest round trip is therefore executable at
`crates/eew-core/tests/capture_path.rs`; capture-format failure tests live with
`eew-capture`. This directory records the repository-level test contract without
creating a second, non-Cargo test runner.
