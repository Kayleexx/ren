# Ren

Ren is a local-first runtime for long-lived AI agents, written in Rust. The goal is agents that remember, keep working after you close the terminal, and redo only the affected work when something they relied on changes.

## Status

Early, but you can run agents: ask questions about the files in a folder, using a local model or a hosted provider.

What works today:

- A background daemon (`rend`, started automatically) that keeps agents, conversations and tasks in SQLite. Close the terminal and work continues; if the daemon is killed, unfinished tasks resume without repeating recorded steps.
- Several agents working at once, and delegation to your other agents: an agent asks first, then waits without holding a slot while they work.
- Detached tasks, cancellation, per-agent tool permissions that take effect immediately, and an inbox of what happened while you were away.
- A `main` agent in every workspace, plus your own agents (a name and a purpose).
- A terminal workspace with Work and Team views; press `/` for actions such as history, status and settings.
- Read-only tools: list, read and search files inside the workspace, arithmetic and SHA-256. Agents cannot write files, run commands or browse the web.
- Local inference with Ollama or LM Studio (no API key), or a hosted provider: Anthropic, OpenAI, Google Gemini, DeepSeek, OpenRouter, Groq, Mistral or your own OpenAI-compatible endpoint. Only the wire formats are tested, against a local stand-in; no hosted provider has been exercised with a real key yet.

Not implemented yet: memory and the HTTP API.

## Quick start

Linux only. `rustup` picks up the pinned toolchain.

```sh
cargo build --release
export PATH="$PWD/target/release:$PATH"
cd ~/some/project
ren                      # pick a model, then talk to @main
```

Setup offers three ways in: use a local model, connect a provider, or explore first without either. Ren never installs servers, and downloads a model only when you confirm it. With a hosted model, your prompts, conversation history and any file the agent reads are sent to that provider.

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

With `--api-key-env` the key is read from the daemon's environment. A key typed during setup is saved in your desktop keyring (needs libsecret's `secret-tool`). Ren never writes a key to its own files.

To try Ren without any model, use the scripted mock:

```sh
cd fixtures/example
ren settings --script ../mock/read-document.json
ren "which database does the design use?"
```

## Following up

```sh
ren run sora "survey the docs" --detach   # prints the task id once saved
ren resume <id>                           # attach to it; nothing is repeated
ren inspect <id>                          # steps, delegated work, open questions
ren stop <id>                             # cancels it and what it delegated
ren approve <question>                    # or: deny, resolve <question> happened
ren permissions main read_file deny       # allow, ask or deny, per agent and tool
```

Without a terminal, a task that needs an answer exits with status 3 and says how to answer; nothing is approved by itself. In the workspace, `ctrl+a` answers.

`ren shutdown` (or `/shutdown` in the workspace) stops the daemon. Unfinished tasks resume when it next starts. Upgrading Ren restarts an older daemon automatically and migrates its data; there is no downgrade.

Setup lists installed models and, when Ollama is running, optional downloads that fit your machine. Nothing is downloaded without confirmation, and Ren never installs software. `/settings` changes the theme, mascot, animations, keys and mouse; `/model` changes the model.

The workspace respects `NO_COLOR` and falls back to ASCII outside UTF-8 locales. `/quiet`, or `REN_REDUCED_MOTION=1`, keeps the mascot and avatars still.

Answers are shown as rendered Markdown: `ctrl+r` shows them as written, `ctrl+y` copies an answer or a single code block. Each agent has its own little creature, and Team shows what the selected one may do and has done. Click Ren, or press `ctrl+g`, to say hi; while a conversation is on screen the mouse is left to your terminal so you can select text.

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
- Delegation is at most two levels deep, four tasks per run.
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
