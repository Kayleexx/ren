# Ren

Ren is a local-first runtime for long-lived AI agents, written in Rust. The goal is agents that remember, keep working after you close the terminal, and redo only the affected work when something they relied on changes.

## Status

Early, but you can run agents: ask questions about the files in a folder, using a local model or a hosted provider.

What works today:

- A background daemon (`rend`, started automatically) that keeps agents, conversations and tasks in SQLite. Close the terminal and work continues; if the daemon is killed, unfinished tasks resume without repeating recorded steps.
- Several agents working at once, and delegation to your other agents: an agent asks first, then waits without holding a slot while they work.
- Detached tasks, cancellation, per-agent tool permissions that take effect immediately, and an inbox of what happened while you were away.
- A `main` agent in every workspace, plus your own agents (a name and a purpose).
- Memory that lasts across conversations: facts, methods and a record of past tasks, each with its source and history, which you can search, correct and forget.
- Scoped connections between remembered facts. Explore their evidence, when they applied, and what Ren had recorded at an earlier point.
- A terminal workspace with Home, Memory and Activity (`tab` moves between them; Team is one key away with `t` on Home). Home shows your agents and a journal of what really happened, each entry with its own action. `ctrl+k` finds actions, agents, conversations, tasks, notes and files.
- Attaching a file to a question with `@path` or `@path#10-40`, shown before you send it.
- Handing a task to another agent yourself, with its report shown in the conversation you asked from.
- Objectives for bigger jobs: approve a budget once and an agent keeps going until the work is done, with a list of what must be true, helpers working alongside it, and progress you can pause, raise or confirm.
- Conversations you can search, resume, rename and archive.
- A view of what each task was given, and a check that it was still current when the answer was accepted; if not, only the affected steps are redone.
- Read-only tools: list, read and search files inside the workspace, arithmetic and SHA-256. Agents cannot write files, run commands or browse the web.
- Local inference with Ollama or LM Studio (no API key), or a hosted provider: Anthropic, OpenAI, Google Gemini, DeepSeek, OpenRouter, Groq, Mistral or your own OpenAI-compatible endpoint. Only the wire formats are tested, against a local stand-in; no hosted provider has been exercised with a real key yet.

Writing files, running commands and the HTTP API are still planned.

## Quick start

Linux only. `rustup` picks up the pinned toolchain.

```sh
cargo build --release
export PATH="$PWD/target/release:$PATH"
cd ~/some/project
ren                      # pick a model, then talk to @main
```

Setup offers three ways in: use a local model, connect a provider, or explore first without either. Exploring is remembered, so the next launch opens the workspace straight away; `/model` sets a model up whenever you want one. Ren never installs servers, and downloads a model only when you confirm it. With a hosted model, your prompts, conversation history and any file the agent reads are sent to that provider.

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

## In the workspace

- **Home:** Ren opens on your agents, what each is doing and what happened while you were away. `left`/`right` choose one, `enter` opens it, `/home` brings you back.
- **Talk to another agent:** `@sora` on its own switches to Sora. `@sora check the tests` switches and sends that there. A name later in a message is only a mention. The line above the message box says who will receive it before you press `enter`, and a name that matches nobody sends nothing.
- **Bigger jobs:** `/goal <what you want>` opens a card with three budgets (quick, standard, large); `left`/`right` choose, `enter` starts. The agent records what must be true, can hand parts to other agents, and keeps working without being told to continue. A long request with several steps suggests `/goal` above the message box. The task page shows each requirement, which agents help, and how much of the budget is used; `p` pauses or resumes, `r` doubles the budget, `y` confirms a finished result.
- **Ask another agent:** `/ask @sora read Cargo.toml` hands over the task and stays in this conversation (`/ask sora` alone lets you write it next). The report appears here, marked outdated if what it read later changes. From a shell: `ren ask @sora "check the tests"`; `ren @sora` opens Sora.
- **Permissions:** a question appears where the work stopped. `left`/`right` choose, `enter` confirms; nothing is chosen for you.
- **Write:** `alt+enter` adds a line, `ctrl+left`/`right` move by word, `shift` selects, `ctrl+p`/`n` bring back earlier messages, `ctrl+e` opens `$EDITOR`. Drafts are kept per agent, also after you close Ren.
- **Attach:** type `@` and pick a file (agents are listed first; write `@./name` for a file named like an agent). Add `#10-40` for lines. Up to five files and 32 KiB; they are sent with that message only.
- **Actions:** `/` in an empty message lists them as you type.
- **Find:** `ctrl+k`, then type. `tab` narrows to one kind of result. `/sessions` lists conversations (`ctrl+e` rename, `ctrl+x` archive).
- **Activity:** every task, running ones first. A task shows its answer, the helpers it asked, and after a change which steps were kept, run again or thrown away. `ctrl+l` jumps there from a conversation; `/` searches.
- **Context:** `c` on a task, or `/context`, shows exactly what the model was given, split into instructions, conversation, memory and results.
- **Sidebar:** off by default. On a wide terminal `ctrl+t` shows your agents and their creatures, with helpers nested under them, how full the context is, and the CPU and memory of Ren and its daemon (`/usage` hides the last part).
- **Steps:** `ctrl+o` moves through the tool steps in a conversation; `enter` opens one to see its inputs.
- **Memory:** notes are listed by kind; each shows its full text, where it came from, how it changed and which tasks were given it. `left`/`right` switch between remembered, changes and connections.
- **Agents:** in Team, arrows choose an agent, `enter` talks or inspects, `t` tasks, `m` notes, `p` permissions, `s` stop, `e` edit. Editing changes an agent's purpose or creature and keeps its memory and conversations; tasks already submitted keep the old purpose. A new agent gets a random creature unless you pick one.

`?` lists every key. For shell completion, load the output of `ren completions bash` (or `zsh`, `fish`).

## Following up

```sh
ren run sora "survey the docs" --detach   # prints the task id once saved
ren resume <id>                           # attach to it; nothing is repeated
ren inspect <id>                          # steps, delegated work, open questions
ren inspect <id> --context                # what the model was given, why, and what has changed since
ren stop <id>                             # cancels it and what it delegated
ren approve <question>                    # or: deny, resolve <question> happened
ren permissions main read_file deny       # allow, ask or deny, per agent and tool
```

Without a terminal, a task that needs an answer exits with status 3 and says how to answer; nothing is approved by itself. In the workspace, `ctrl+a` answers.

A task that was stopped or failed is not restarted by itself, and later messages do not see it. To pick it up, send `continue` (or `/continue`, `resume`, `keep going`, `carry on`, `go on`, or a message starting `continue the task`) to continue the latest one, or choose any of them with `u` on its task page or `ren continue <id>`. The same agent then gets the original request, why it stopped, the file reads and searches it had finished (as many as fit the model's context), run again now, and any helper reports that still hold, in that task's own conversation and only while permissions still allow it. An ordinary task does not track which parts of a request are done; an objective does.

### Objectives

```sh
ren run main --goal -- "audit every module and list what each exports"
ren run main --goal --budget large --helpers 2 --deadline 120 -- "..."
ren objective <id> show                    # requirements, helpers, budget, time
ren objective <id> pause                   # stops at the next step; resume carries on
ren objective <id> raise --tokens 8000000  # only you can raise a budget
ren objective <id> revise "a new goal" --keep r1,r2   # kept parts are not checked again
ren objective <id> add "one more requirement"
ren objective <id> change r2 "what it should say instead"
ren objective <id> remove r3              # left out, not counted as done
ren objective <id> confirm
```

An objective has no turn limit. It stops for the user only when it is done, paused, out of its approved tokens, model calls, working time or deadline, waiting for a permission, or when it stops getting anywhere: it keeps repeating steps or answers it already gave, or many turns in a row add no new evidence (new thinking is given more room, and more still after steady progress). The reason is shown, and you can resume it. The budget is shared by the agent and every helper it starts: before each model call Ren sets aside what the call could cost, so helpers working at once cannot overspend, and a call cut off after it started stays charged. Working time counts only while something runs; waiting for you, for a permission or after a pause does not count.

You can change a goal while it is being worked on, from the commands above or with `e` on its task page. Changing or removing one requirement keeps the work on the others, stops a helper that was only working on it, and makes the agent write its answer again. A reply written for an earlier version is not accepted. Earlier wording is kept and shown. A new goal text makes every requirement need recording again.

An objective that stopped on its budget, deadline, a lack of progress or an unavailable model is listed with permission requests under what needs you (`ctrl+a`, `/inbox`). `settings` can make finished work quiet, so only failures and things that need you are announced. Choosing to always allow a tool also answers the other requests waiting for that tool from the same agent.

An agent keeps answering while earlier work is waiting for you, a helper or its model, is paused or out of budget, and a working objective makes room for a new message between its steps. To get an answer while a task is still working, send `/now <message>` (or `ren run <agent> --now <message>`): the task pauses at its next step, the message is answered, and the task carries on without that exchange. A plain message waits its turn. A new message never continues or changes that work; answer it from `/inbox`, `continue` it, or change it with `ren objective`. In the inbox `l` puts a question or stopped objective off (and brings it back), and `x` dismisses finished-work news. Putting something off never answers it.

A requirement can wait for others: the task page shows `waits for r1`. It cannot be marked done or handed to a helper until they are done, and it is reopened if they are changed or redone.

The agent lists requirements with the `progress` tool and marks each done only by citing the tool calls or helper reports that show it. Ren shows how far each is supported: said done with nothing cited, evidence cited, evidence still current when the answer was accepted, or checked by Ren itself (a file must contain a given text). The objective cannot finish while a requirement is pending, a check fails or a helper is still working. Helpers' reports arrive as messages while the agent keeps working, and a helper can ask its own helper the same way; it can stop a helper it no longer needs. Asking a helper the same thing again reuses its report while nothing it relied on has changed. Model agreement is never shown as verification. If you ask for a review (`tab` on the card, `--review`), another agent checks the requirements against the cited evidence before the objective finishes; its report is shown as advice and paid from the same budget.

Budgets count tokens, not money. Where a provider lists prices that cover every charge (OpenRouter), the task page shows the most the objective can cost: its tokens at the highest listed rate. Otherwise cost is shown as unknown. Cached input still counts as input. Usage a provider did not report is estimated and labelled as such. With Anthropic, Ren marks the stable start of each request for prompt caching; this is tested against the API format only, not a live account.

Ordinary tasks have no turn limit either; they keep 400,000 tokens and 20 minutes of working time and stop the same way when they stop getting anywhere.

Answers from earlier tasks that fit in the model's context are rechecked against the files they read, each file once; a changed one is marked outdated and its old tool results are not sent again. The model is also told that earlier answers may be out of date. Denying a tool also withholds earlier answers, and notes written by an agent, that used it, until it is allowed again.

`ren shutdown` (or `/shutdown` in the workspace) stops the daemon. Unfinished tasks resume when it next starts. After an upgrade the next command replaces an idle daemon from the older build and migrates its data; if it still has unfinished tasks, Ren says so and `ren shutdown` replaces it when you are ready. `ren doctor` shows both builds. There is no downgrade. The daemon also stops by itself if its data directory is deleted.

Setup lists installed models and, when Ollama is running, optional downloads that fit your machine. Nothing is downloaded without confirmation, and Ren never installs software. `/settings` changes the theme, mascot, animations, keys, mouse and the optional name Ren greets you by; `/model` changes the model.

The workspace respects `NO_COLOR` and falls back to ASCII outside UTF-8 locales. `/quiet`, or `REN_REDUCED_MOTION=1`, keeps the mascot and avatars still.

Answers are shown as rendered Markdown: `ctrl+r` shows them as written, `ctrl+y` copies an answer or a single code block. Each agent has its own little creature, and Team shows what the selected one may do and has done. Click Ren, or press `ctrl+g`, to say hi. The mouse is optional: a click acts when you release it on the same spot, every click has a key, and holding shift while dragging selects text in your terminal. `f2` (or the footer label) turns mouse capture off and on.

Data lives in `~/.local/share/ren` (override with `--data-dir` or `REN_DATA_DIR`). An optional `~/.config/ren/config.toml` can hold a `[model]` section, applied with `ren settings --from-config`:

```toml
[model]
provider = "openai-compatible"
name = "local-model"
endpoint = "http://localhost:1234/v1"
server = "lm-studio"
```

## Memory

```sh
ren memory                                   # what is remembered
ren memory search "staging"                  # add --history for old wording
ren memory add --rule "Never edit vendor/"   # every agent must follow it
ren memory inspect <id>                      # sources, history, which tasks got it
ren memory correct <id> "new wording"
ren memory forget <id> --yes
ren memory learning off
```

Notes are private to one agent unless you share them, and an agent reads shared notes only if you allow it (`ren permissions sora shared_memory allow`). Only you can make a rule. Relevant notes are added to what the model is sent, so with a hosted model they leave your machine.

With a local model, Ren also learns from finished conversations when nothing else is running. This is off for hosted models until you turn it on, since it costs tokens. A note is used only if it quotes words you or a tool actually said; the rest wait for you to accept or reject. Small models sometimes write poor notes, so look now and then.

Forgetting erases the note, its index entry and what was derived from it, and the tasks that carried it are never sent to a model again. Your task history, including the history inside upgrade copies, and backups you make yourself still hold what was said.

### Connections

Use **Connections** in Memory to follow relationships, see competing claims and open their source notes. Without a search it opens on the newest links and `o` shows older ones. Press `/` and type the start of a name to get suggestions, `t` to choose when it was true or what Ren knew, `h` to read every period side by side, the arrow keys to select, Enter to follow, Esc to go back, or `g` for the source note. Plain memory search stays available while connections update or when a query reaches its work limit.

When learning is enabled, clear statements such as “Gateway uses SQLite” can appear for review in **Memory** with the original quote. Accept a proposal to add the connection to that agent’s private memory. Ren reuses the conversation’s learning call for supported wording and can recognize simple statements without inference. Each learning pass can propose up to two connections. Ren keeps ambiguous names separate, and ordinary notes remain searchable even when Ren could not extract a relationship.

```sh
ren memory add 'graph: gateway=Gateway | verifies_with | identity=Identity'
ren memory connections Gateway
ren memory connections Gateway --all-periods
ren memory connections Gateway --valid-at 1797206400000 --recorded-through 24
ren memory rebuild-connections
```

Keys such as `gateway` identify entities within one scope. The text after `=` is a display name and searchable alias. Give unrelated entities different keys, even when they have the same name. The supported relationships are `uses`, `depends_on`, `verifies_with`, `part_of`, `replaces`, `connects_to`, and `primary_store`. The last is single-valued within a scope at a given time. Competing values remain visible with their sources.

Append `| from_ms | until_ms` to a relationship if you know its valid interval, in Unix milliseconds. The end is exclusive. Use `*` for an open end. Omit the dates when the validity is unknown. The recorded sequence is Ren's ordering of note revisions. Pass it to a historical query to ask what Ren had recorded by then. If you omit valid time, the query checks validity now and may include claims with unknown dates. Corrections keep earlier versions and forget removes their derived connections. Ren flags a disagreement only when two notes give the same thing different primary stores for overlapping times. Connections have no environment field, so give each environment its own name, such as `prod-db` and `staging-db`.

Paste a multiline fact or pass it as one shell argument to record a point observation. A file snapshot captures its SHA-256 under the workspace read rules. Git evidence requires a full local commit ID in a repository at the workspace root and a regular tracked file. Ren stores the commit, blob and byte hash. Both kinds of snapshot are historical evidence and require an explicit valid time to retrieve. Agent queries about live workspace state can read the file through the existing permission-checked tools.

```sh
ren memory add $'graph: service=Service | primary_store | sqlite=SQLite\ngraph-evidence: file storage.toml'
```

### Credentials in your files

When an agent reads or searches a file, keys, tokens, private keys and passwords that match a known shape are replaced with `*` before the model sees them. Hidden files such as `.env` and key files are not readable at all. This cannot recognise every secret, so keep real credentials out of the folder if it matters.

### Before upgrading

This release upgrades the database, and older releases refuse to open it afterwards. Just before upgrading, `rend` saves a private copy beside the database, named `before-schema-15-was-12.db` for a database at schema 12. Forgetting a note erases it from these copies too, and keeps the rest. A raw copy of the live database file can miss changes still in the WAL file.

To go back, stop the daemon with `ren shutdown`, copy the saved file to `ren.db` in a **new** private directory, and run the previous `ren` and `rend` pair with `--data-dir` pointing there. Keep the upgraded directory: everything added after the upgrade (tasks, notes, goals, agents, permissions and settings changes) exists only there and will not appear in the restored one.

If something a task was given changes before its answer is accepted (a note it could read, a file it read, or what a helper relied on), Ren re-runs the searches and file reads the task made and compares what they return. It keeps the model turns, tool results and finished helpers that are still valid and redoes the rest from the earliest turn that used something stale, at most three times. A rule or decision added meanwhile is simply appended. A note the agent saved during a discarded step is set aside for you to accept or reject. Work after a step that may already have had an outside effect is never repeated. `ren inspect <task>` lists what was kept, refreshed or discarded, with token counts. This checks that the answer used current information, not that it is correct.

## Resources

Ren adapts to the machine by itself: it runs fewer things at once when memory is tight and says when a task is waiting for memory. `ren doctor` shows what it sees. It never changes your model server or switches models.

When a model asks for several things at once, reading, listing, searching and calculating run side by side, a few at a time. Saving or recalling a note and asking another agent keep their place in the order. Each result is saved as it arrives, so a restart repeats only what had not finished. One reply may run 16 tool calls; further ones are answered with an error so the model can ask again. When a task outgrows the model's context, Ren replaces older file reads and searches in one batch with a line saying how to get them again, and once even those do not fit, leaves out the oldest steps and says so; the request, the objective, its requirements and cited evidence stay. Between batches the start of the request stays the same, so a server's prompt cache keeps working. If a single result is still too big, it loses its middle; the start and end are kept and the cut is marked. Ren estimates sizes generously, more so for numbers and encoded data, because Ollama silently drops messages that do not fit; unusually dense text could still exceed the estimate. A tool call is given up after 15 seconds, and if every tool slot is held by one that never returns, later calls fail with that reason until it does. A task waiting out a provider's rate limit lets other tasks start. Memory pressure is judged by how much of the machine's memory is free, so small machines and containers are not treated as always full. Under pressure, learning from conversations and updating Connections pause and resume by themselves, which can take a minute or two after memory frees up. If a local Ollama model uses its turn and says nothing, the retry asks it to answer without extended thinking.

## Limits

- Hidden files, symlinks and key or credential files are never read.
- Delegation is at most two levels deep. An ordinary task asks at most four helpers; an objective may ask any number over time, two to four at once by default.
- The current conversation of an agent is shared by all terminals. Conversations can be archived, not deleted.
- Search matches words as typed; it looks at the latest results only and does not build an index of your files.
- Answers are only as good as the model; Ren does not check facts.
- A memory search for a word that very many notes contain slows as they grow (about 0.2 s at 100,000 matching notes), and other saves wait for it.
- Memory search matches words, not meaning. Changes to files a note came from are not detected.
- A rule is an instruction to the model, which can ignore it. Use permissions for anything that must not happen.
- Process crashes are covered; power loss is untested.

## Development

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo test --release -p cli --test agents performance -- --ignored --nocapture
cargo build --release --workspace && scripts/e2e.py                  # real terminal, needs tmux
scripts/bench.py target/release                                      # what the workspace costs while open
scripts/toolbench.py target/release                                  # tool batches, many agents, recovery
scripts/chaos.py target/release                                      # kill the daemon at every model request
scripts/toolcalls.py target/release                                  # how well a local model calls tools
REN_REAL_MODEL=qwen3.5:4b cargo test --release -p cli --test agents real_model -- --ignored --nocapture
cargo test --release -p runtime tool_commits_under_mixed_load -- --ignored --nocapture
cargo test --release -p runtime graph_scale_and_contention -- --ignored --nocapture
cargo test --release -p runtime graph_annotation_extraction_cost -- --ignored --nocapture
cargo test --release -p runtime --test scheduler thousand -- --ignored --nocapture
scripts/continuity.py target/release --model qwen3.5:4b --case goal48     # objectives with a local model
```

The real-model checks need Ollama with that model installed and download nothing.

No license has been chosen yet, so all rights are reserved.
