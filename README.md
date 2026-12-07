# Ren

Ren is a local-first runtime for long-lived AI agents, written in Rust. The goal is agents that remember, keep working after you close the terminal, and redo only the affected work when something they relied on changes.

## Status

Early. Only the foundation exists, and **you cannot run an agent yet**.

What works today:

- `rend`, a daemon that owns a private data directory, creates and migrates its SQLite database, and answers status requests on a Unix socket. Only one can run per data directory.
- `ren doctor`, which checks the config, data directory, database and daemon without changing your setup.

Agents, model calls, tools, memory and the terminal UI are not implemented.

## Build

Linux only. `rustup` picks up the pinned toolchain.

```sh
cargo build --release
./target/release/rend           # runs in the foreground; Ctrl+C stops it
./target/release/ren doctor     # from another terminal
```

Data lives in `~/.local/share/ren` (override with `--data-dir` or `REN_DATA_DIR`).

## Configuration

Optional, at `~/.config/ren/config.toml` (override with `--config` or `REN_CONFIG`). It is validated now but no model is called yet.

```toml
[model]
provider = "openai-compatible"
name = "local-model"
endpoint = "http://localhost:1234/v1"
api_key_env = "MY_API_KEY"  # optional; the key itself never goes in this file
```

## Development

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

No license has been chosen yet, so all rights are reserved.
