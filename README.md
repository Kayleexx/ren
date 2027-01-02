# Ren

Ren runs AI agents on your own computer. You talk to them in your terminal, and they keep working after you close it.

Each agent has a name, a purpose, its own memory and its own history. It can ask other agents for help, work on a big goal for hours, and tell you when it needs you.

Ren is written in Rust and runs on Linux. It is early software: useful today, and still changing.

## What it does

- **Keeps working.** A small background program, `rend`, does the work. Close the window and it carries on. If `rend` stops, open Ren again and unfinished tasks resume.
- **Lets you review changes first.** Agents work on a draft. You see one review at the end, apply it or discard it, and can undo it.
- **Runs several agents on one task.** They share one budget, each helper works on its own copy, and you review the combined result. Close to the limit, they stop using tools and answer with what they have; the answer says it was cut short, and `continue` carries on.
- **Runs commands and your tests in a locked box,** with no network.
- **Remembers** facts, methods and past tasks, each with where it came from.
- **Tells you when an answer stops being true,** because a file or page it relied on changed.
- **Uses local or online models.** Ollama or LM Studio with no key, or Anthropic, OpenAI, Gemini, DeepSeek, OpenRouter, Groq, Mistral, or any OpenAI-compatible server.

Agents **cannot** log in to sites or fill in forms. There is no HTTP API or SDK.

## Install

You need Rust (`rustup` picks the right version). For commands and tests you also need [bubblewrap](https://github.com/containers/bubblewrap).

```sh
git clone https://github.com/Kayleexx/ren.git
cd ren
cargo build --release
mkdir -p ~/.cargo/bin
install -m 755 target/release/ren target/release/rend ~/.cargo/bin/
```

Then start it in a project folder:

```sh
cd ~/some/project
ren
```

The first screen asks where your agents should think: a local model, a provider (with a key, or in beta a ChatGPT or Claude plan), or "explore first", which lets you look around without a model. With an online model, your messages and any file an agent reads are sent to that provider.

`rend` starts by itself. `ren shutdown` stops it.

## Using Ren

**Home** shows your agents and what happened while you were away. **Memory** and **Activity** appear once there is something in them (`/memory`, `/activity`). `tab` moves between them.

Letters you type are always text. Shortcuts use `alt`, and the bottom of each screen shows the ones that work there. `?` shows the keys, `ctrl+k` finds anything, `/` in an empty message box shows the actions, and the mouse works.

### Talk to agents

- Type and press `enter`. `alt+enter` starts a new line.
- `@` adds a file; `@file#10-40` sends only those lines.
- `/new sora Help me research storage` makes an agent.
- `@sora` switches to it. `@sora check the tests` switches and sends.
- `/ask @sora read the config` hands part of your work to Sora; the report comes back to your chat.
- `/team` shows your agents, what each may use and what it remembers.
- A message sent while a task runs waits its turn. `/now <message>` pauses the task, answers you, then carries on.
- `ctrl+c` stops the task. `ctrl+d` closes the screen; the work keeps running.
- `/chats` starts a new conversation or brings back an old one.

### Big jobs

Just type what you want. A question gets an answer; anything bigger is a job, and every job follows the same rules:

- It is saved as it goes. Close the window or restart, and it carries on.
- A busy or unreachable model is waited for: Ren says **waiting for the model**, shows how long it has waited and resumes by itself. `ctrl+c` stops it. After an hour without an answer the task stops with its work kept; `wait_for_busy_minutes` in `config.toml` changes that.
- It ends in one review. If it runs out of time or budget, or gets stuck, it says why, keeps the work for you to review, and **continue** picks it up.

Ask for more than one thing and Ren lists each part in your own words, then says which were not done. When a step keeps failing, Ren starts it again with a clean slate, then has the agent try another way, then sets it aside and finishes the rest. It stops after a few tries and offers **Try those again**. The task page lists each one, who is helping and how much is used. Each item says how far it can be trusted: **Checked** (you pressed `t`, "my test checks this part", and every test command passed), **Has a source** (Ren found what the agent cited) or **Model says so**. The agent can add items but cannot drop or reword one; you can. A job with parts left waits for your review.

### Review changes

Unless you allow it (below), a task does not write into your files: it works on a draft, and your editor sees nothing until you apply. Choose **Review changes** under the answer, or press `ctrl+a`:

- **Apply** writes the changes. **Undo its changes**, under the answer, takes them back. If you have edited a file since, Ren shows you the change and then takes out only its own lines, keeping yours. Where you both changed the same lines, it leaves the file as it is. You can also open the task with `ctrl+l` and press `alt+z`.
- **Look** shows each file's change (`←` `→`); `o` shows the test output.
- **Ask for changes** keeps them waiting while you tell the agent what to fix.
- **Discard** drops them.

Nothing is chosen for you. `←` `→` picks, `enter` confirms, `esc` decides later.

A task that stopped part way offers **Apply unfinished** instead (`ren apply <id> --partial`). A test pass belongs to the exact changes it ran on: if they or your test commands change, it reads **Not checked**.

If you changed the same file meanwhile, both changes are kept when they are on different lines, and the tests run again on the result. If you both changed the same line, pick **Discard and let the agent redo it** or **Keep mine**. If you change a file after opening the review, Ren asks you to look again. If another program has a file open for writing, nothing is written; close it and apply again.

**Helpers** each work on their own copy of the changes, merged line by line as they go. Where two changed the same lines, the later change is not applied: the agent is told to redo it, and the review lists what is still left out. Your test commands run on the combined changes; with none, the review says they were not tested together. The review also says when a helper did not finish. **never** for editing files, running commands or downloading packages also binds the helpers that agent asks.

In `/permissions`, **Edit files** has three settings for each agent:

- **ask me** (the default): you review everything.
- **without asking**: changes are written into your project when the task ends, without a review. The whole task still waits for you instead if it deletes or moves a file, makes a risky change (build files, settings files, scripts, new text that looks like a secret, very large changes; a line that already holds a key is never edited), has read web pages (in this task or in an earlier turn still in view), met a change of yours or of another agent, or had a helper fail with no passing test.
- **never**: the agent changes no files.

`ren permissions` calls these `ask`, `allow` and `deny`.

With **Edit files** chosen there, `alt+b` turns on **BYPASS**, which writes everything into your project without a review, risky files included. It warns first, shows a red label, and ends when you close the window, switch agent or start a new conversation.

Ren never edits files outside the project, inside `.git`, or that it recognises as holding secrets. It cannot recognise every one.

### How changes are checked

Every result reads **Tests pass**, **Done**, **Not checked** with the reason, **Not finished** with what is missing, or **Didn't work** with what failed. **Done** means the only tests still failing are ones that failed before the task, and it names them; if your request names one of them or speaks of a failing test, it reads **Didn't work** instead. Chat, review, lists and the command line all say the same one.

You set nothing up. Ren runs your project's own tests in the locked box (from a `Makefile`, `package.json`, `Cargo.toml`, `go.mod` or Python test files). A change that can be started as a program is also started, to see that it does not crash. To use a different command, choose **test check** in `/settings`; to require more, type `lint: ruff check .` there (up to four more).

**Tests pass** means:

- the tests pass with the change;
- for a fix or feature, a new or changed test fails without it;
- for each function, option, export or condition the change removed, some test fails when it is put back.

Ren also makes a value, comparison or number in the new code wrong. If the tests still pass, the result reads **Tests pass, 1 part not tested** and names the line.

In a Python project, a second model call that sees only your request and the function names writes tests with awkward inputs (empty, zero, wrong type and so on). The result lists what was tried for each part, and what your request left open.

If one of these is missing, Ren first sends the work back to the agent once, to restore what was removed or add the test. After that it says **Not checked** and names it. A project with no tests gets a small one.

Your old tests are also run on the new code, and a few changed files are broken on purpose to find ones no test loads.

### Commands

Agents can run commands, such as a build or a code generator, on your project plus the task's changes so far. What they change joins the review. Each command starts fresh, so ignored files and build folders such as `dist/` do not last.

There is no network unless the agent asks to download packages. Ren asks you first, and then only PyPI, npm and crates.io can be reached. While the question waits, the agent carries on with what does not need the answer. **Run commands** and **Download packages** in `/permissions` change this.

If you save a file while a command is changing it, both changes are kept when they are on different lines; otherwise your file stays and the command's change is listed in the review.

**The box** used for tests and commands has no network and no home folder, and keeps nothing you did not review. It can use programs installed for the whole computer, and Rust from your home folder; tools installed only with `nvm` or `pyenv` are not there. Password and key files such as `.env` read as empty. It stops after 10 minutes, or when less than 2 GB of disk is free; until then a command may use most of your free space, which is given back when it ends. It limits processes, any one file to 4 GB, and (when systemd allows) memory.

Commands need bubblewrap 0.11 or newer. Tests also work on older versions, on a copy of the project. Ubuntu 24.04 blocks such boxes by default; `ren doctor` shows how to allow them. Without a box, nothing is run.

### Keep an answer honest

Under a finished answer that read a file, choose **Tell me if this changes**. Finished jobs with parts are kept by themselves. Ren watches what the answer read and says:

- **quotes unchanged**: the lines it quoted are still there. This does not prove the answer right.
- **no longer true**: a quoted line is gone.
- **files changed since**: what it read is different now, and Ren cannot say whether the answer still holds.
- **nothing to compare**: the answer gave Ren nothing to check.

No model is called for this. `alt+r` on the task redoes it; `alt+a` lets it redo itself with a local model, at most 3 times a day.

`ren check` does the same from the shell and exits 3 if an answer is no longer true. The last two pass unless you add `--strict`. To stop a push that breaks one, save this as `.git/hooks/pre-push` and make it executable:

```sh
#!/bin/sh
exec ren check
```

### Memory

Open **Memory** to search, add (`alt+a`), correct (`alt+e`), share (`alt+p`) or forget (`alt+f`) notes. A note saves itself only when it uses your own words; anything taken from a file or thought up by a model is a suggestion you accept (`alt+y`) or reject (`alt+n`). Ren also keeps a short record of each task you ask for. A note or record made after reading a web page or a secret keeps the ask-first rule below in every chat that uses it.

**Automatic learning** is off until you turn it on with `alt+l`. Ren says first which model it uses and who pays.

### Models, web and settings

- `/model` changes the model. A key you type is kept in your desktop keyring (needs `secret-tool`), never in Ren's files.
- **Beta:** a ChatGPT plan (**Connect a provider**, **ChatGPT plan**) or a Claude plan through Claude Code (run `claude auth login` first). Neither has been tried with a real plan yet. Ren never switches to a paid key without asking.
- To give agents web search, open `/settings`, choose **web search**, and type `tavily` (with `TAVILY_API_KEY` set) or your SearXNG address. Every search is shown under the task. Pasted links work without this.
- `/settings` also changes the look, the cat, the keys and the mouse. `/status` shows what is running.

## From the shell

```sh
ren "which database does this project use?"   # ask main
ren @sora "compare the options in docs/"      # ask another agent
ren run main "survey the docs" --detach       # start it and get your shell back
ren work                                      # recent tasks
ren inspect <id>                              # what a task did (the full id from `work`)
ren apply <id>                                # write its changes (--keep-mine)
ren discard <id>                              # or drop them
ren check                                     # check kept answers
ren doctor                                    # check the installation
ren shutdown                                  # stop the background program
```

`ren --help` lists the rest. `--json` gives output other programs can read.

## Privacy and safety

- Agents read inside the folder you started in. For anything outside it they ask first, unless you typed its path. Hidden folders, and folders that hold your home folder, are never opened.
- A web address you typed or a search returned is opened. Any other address is asked about first. Addresses on your computer or private network are refused.
- Once a chat has read a web page, downloaded a package, seen a masked secret or used a note made from any of these, every web search and package download asks you, even if you allowed it before. So after one download in a chat, the next one asks again, and neither question offers "always". BYPASS does not answer them.
- Commands and tests cannot reach Ren's background program or its data.
- A search or address is not sent if it holds a key or password Ren knows by its shape, anything that starts like a known key (`sk-`, `ghp_`, `AKIA` and so on, then 16 or more letters or digits), or a long piece copied from a file. A package download command that holds one is not run.
- Hidden files, `.env`, `.pem`, `.key`, SSH keys, `credentials` files and settings files with `secret` in the name are never read. Other files, `token.txt` or `passwords.txt` included, are read, and Ren masks the keys and passwords it recognises in them and in what tests and commands print. It goes by how they look, so **it will miss some**. Keep real secrets out of the folder if it matters.
- With a local model and web search off, nothing leaves your machine except pages you ask for or approve.

## Your data

Everything is in `~/.local/share/ren`; `--data-dir` or `REN_DATA_DIR` moves it.

Ren saves a backup once an hour when something changed, keeps a few, and offers the newest good one if its data is damaged. The three newest damaged files are kept beside it. If Ren is stopped while restoring, it finishes at the next start. Backups are on the same drive, so keep your own copy elsewhere. Deleting a task (`alt+x`) or forgetting a note also replaces Ren's backups with one without it.

A new version may upgrade the database, and older versions then refuse to open it. A copy named `before-schema-<new>-was-<old>.db` is saved first. To go back, copy it to `ren.db` in a new private folder and start the old version with `--data-dir`.

## Limits

**What a result means**

- **Tests pass** means the tests noticed the change, not that the change is right. Tests only see what they test, and code written to fake a result can fool them. Read the change.
- ✓ means the agent answered, not that the answer is correct. Ren does not check facts.
- Removed behaviour is found by reading the code (Python, JavaScript, TypeScript, Rust and Go best). Behaviour changed without removing anything is only caught by a test.
- When failures are compared before and after, a renamed test counts as a new one.
- A test that fails only now and then can make a pass or a failure mean nothing.
- When Ren checks a server that does not say how big its context is, it assumes 16,000 tokens for one on this computer and 32,000 for one elsewhere. With too little, a model re-reads the same files. Set the real size with `ren settings --model NAME --endpoint URL --context-tokens N`, adding `--api-key-env VAR` if the server needs a key.
- A small local model can repeat a step Ren has refused until the task runs out of time, even after its work passes the tests.
- A model server at an address on this computer counts as local: Ren sends it your work, and may redo or learn with it, without asking about cost. If that server passes requests to an online service, Ren cannot tell.
- Ren lists the tests a task changed, renamed or removed; it does not judge them from their text. It runs your old tests on the new code instead, which does not prove the change is right. Old tests inside a source file can be put back only for Rust, and only when reading the file shows that doing so cannot change what they mean; otherwise the result is **Not checked**. If the old tests no longer even start with the new code, the result says that. A task that edited an existing test file is never called Checked.

**What can slip through**

- Ren recognises secrets by how they look. One written in an unusual way can be read, printed by your tests or commands, sent to your model provider, and does not start the ask-first rule.
- Short, reworded or encoded pieces of a file can leave in a web search or address.
- A web page can mislead a model.
- A new note replaces an old one by itself only when one number or similar value changed and the rest of the words match. Otherwise both stay.
- A program already running as you can talk to `rend` directly.
- A rule is an instruction the model can ignore. Use permissions for what must not happen.
- A website you said yes to receives whatever the agent puts in its addresses for the rest of that task.
- Whatever an agent reads goes to your model provider.

**Agents and commands**

- Helpers go two levels deep. They merge line by line, so two changes that fit together as text can still break each other; the tests are what catch that.
- A task's unapplied changes may take 500 MiB, and one command may change up to 100,000 files and folders. What does not fit is listed. A command cannot make your files runnable or change the permissions of the ones you have; it is told so.
- A diff over 1 MiB is shown in part, and lines are not compared when a file's old and new text pass 16 MiB together. Very large drafts are held in memory while you review and apply them.
- Downloads from PyPI, npm and crates.io were tried by hand once, not in the automated tests. The box has no `uv`, and `pip` only in a virtual environment the command makes.

**Other**

- Linux only.
- A model server that is busy, failing or cutting replies off is tried again, with longer waits, until you stop the task, it reaches a limit or the wait limit passes. Each try may cost tokens.
- If Ren stops while applying or undoing, it finishes when it starts again and tells you which files it left alone.
- Saved data was once found damaged during heavy testing, and the cause is not known. If Ren meets damage it says so and offers the last saved copy if there is one, keeping the damaged file.
- Ren stores everything through one thread, so with many busy agents each write waits its turn.
- Pages that need a browser or a login cannot be read.
- File search skips ignored files and stops at 200,000 files or 8 seconds.
- Memory search matches words, not meaning.
- Power cuts are tested on ext4 and btrfs in a virtual machine only. A drive that says data is saved too early can lose the last work.

## Working on Ren

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Longer checks, run by hand after `cargo build --release`, each with `python3 scripts/<name> target/release`:

- `bench.py`: CPU, memory and screen output while idle and while helpers work.
- `chaos.py`: kills `rend` at each step of a goal and checks nothing is lost or repeated.
- `continuity.py`: what a task still knows after a long run, a stop, a restart or a changed file.
- `toolbench.py`: how long tool calls take as tasks and history grow.
- `toolcalls.py` (add `--model NAME`): whether a real Ollama model uses the tools correctly.
- `power.py` (no folder argument): cuts a virtual machine's power mid-write and checks the database; needs QEMU.

`ren` is the screen and commands; it talks over a socket to `rend`, which does the work and stores it in `ren.db`.

| Crate | What it holds |
|---|---|
| `protocol` | Messages between `ren` and `rend` |
| `daemon` | `rend`: the socket and its clients |
| `core` | Scheduling, the agent loop, models, tools, storage |
| `cli` | The `ren` command and terminal screen |

Ren is licensed under [Apache 2.0](LICENSE).
