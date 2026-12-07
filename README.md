# Ren

Ren is a local-first runtime for long-lived AI agents, written in Rust. The goal is agents that remember, keep working after you close the terminal, and redo only the affected work when something they relied on changes.

## Status

Early, but you can run agents: ask questions about the files in a folder, using a local model or a remote OpenAI-compatible one.

What works today:

- A background daemon (`rend`, started automatically) that keeps agents, conversations and tasks in SQLite. Close the terminal and work continues; if the daemon is killed, unfinished tasks resume without repeating recorded steps.
- A `main` agent in every workspace, plus your own agents (a name and a purpose).
- A terminal workspace with Work and Team views; press `/` for actions such as history, status and settings.
- Read-only tools: list, read and search files inside the workspace, arithmetic and SHA-256. Agents cannot write files, run commands or browse the web.
- Local inference with Ollama or LM Studio (no API key), or any OpenAI-compatible endpoint.

Not implemented yet: memory, parallel delegation, approvals, detached runs and the HTTP API.

## Quick start

Linux only. `rustup` picks up the pinned toolchain.

```sh
cargo build --release
export PATH="$PWD/target/release:$PATH"
cd ~/some/project
ren                      # pick a model, then talk to @main
```

Ren never installs servers, and downloads a model only when you confirm it: start Ollama or LM Studio first, or enter a remote endpoint. With a remote endpoint, your prompts and any file the agent reads are sent to it.

```sh
ren "which database does this project use?"
ren new sora "Help me research storage engines"
ren @sora "compare the options in docs/"
ren team list
ren work
ren doctor
```

Without a terminal UI:

```sh
ren settings --discover                 # local servers and models
ren settings --model <name>             # use one for this directory
ren settings --model <name> --endpoint https://host/v1 --api-key-env MY_KEY
```

The key is read from the daemon's environment and is never stored.

To try Ren without any model, use the scripted mock:

```sh
cd fixtures/example
ren settings --script ../mock/read-document.json
ren "which database does the design use?"
```

`ren shutdown` (or `/shutdown` in the workspace) stops the daemon. Unfinished tasks resume when it next starts.

Setup lists installed models and, when Ollama is running, optional downloads that fit your machine. Nothing is downloaded without confirmation, and Ren never installs software. `/settings` changes the theme, mascot, animations and keys; `/model` changes the model.

The workspace respects `NO_COLOR` and falls back to ASCII outside UTF-8 locales. `/quiet`, or `REN_REDUCED_MOTION=1`, keeps the mascot still.

Data lives in `~/.local/share/ren` (override with `--data-dir` or `REN_DATA_DIR`). An optional `~/.config/ren/config.toml` can hold a `[model]` section, applied with `ren settings --from-config`:

```toml
[model]
provider = "openai-compatible"
name = "local-model"
endpoint = "http://localhost:1234/v1"
server = "lm-studio"
```

## Resources

Ren adapts to the machine by itself: it runs fewer things at once when memory is tight and says when a task is waiting for memory. `ren doctor` shows what it sees. It never changes your model server or switches models.

## Limits

- Hidden files, symlinks and key or credential files are never read.
- Answers are only as good as the model; Ren does not check facts.
- Process crashes are covered; power loss is untested.

## Development

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo test --release -p cli --test agents -- --ignored --nocapture   # performance
```

No license has been chosen yet, so all rights are reserved.
