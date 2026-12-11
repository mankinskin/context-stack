# `context-bench`

Consolidated release benchmark harness for the `context-stack` workspace (zero
`test-api` validation overhead).

## Usage

Run in release mode from the workspace root:

```bash
cargo run --release -p context-bench -- --help
```

Output CSV files default under `target/bench-results/`.
