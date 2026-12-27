# Ren

Ren runs AI agents on your own computer. You talk to them in your terminal, and they keep working after you close it.

An agent in Ren is not a single chat. It has a name, a purpose, its own memory and its own history. It can ask other agents for help (they share one budget with it), work on a big goal for hours, and tell you only when it needs you.

Ren is written in Rust. It runs on Linux. It is early software: useful today, and still changing.

## What Ren does

- **Keeps working.** A small background program (`rend`) does the work. Close the window and it carries on. If that program is killed, open Ren again (or press `ctrl+r`) and unfinished tasks carry on, without repeating steps already recorded.
- **Gives you several agents.** `main` is there from the start. Make more, each with its own job.
- **Remembers.** Facts, methods and past tasks, each with where it came from. You can search, correct and forget them.
- **Learns only if you say so.** Turned on, it looks back over finished tasks and suggests what to remember. It is off at first and spends nothing until you turn it on.
- **Finishes big jobs.** Give it a goal and a budget. It breaks the goal into parts, uses helpers, and says which parts have something to show for them and which were not checked.
- **Asks before acting.** Permissions are set per agent and per tool.
- **Runs commands in a locked box.** Builds and scripts run with no network, and what they change waits for your review.
- **Runs your tests on its changes,** if you give it a test command. It is off until you do.
- **Redoes only what went stale.** If a file or note a task relied on changes before the answer is accepted, the affected steps run again.
- **Tells you when a finished answer stops being true.** It notices by itself when a file or web page the answer relied on changes, without using a model. One key redoes it, or it can redo itself.
- **Looks things up on the web** when you give it a link, or when you have told it which search service to use.
- **Works with models on your computer or online.** Ollama or LM Studio with no key, or Anthropic, OpenAI, Gemini, DeepSeek, OpenRouter, Groq, Mistral, or any OpenAI-compatible server.

### What it cannot do yet

Agents can read your project and web pages, and prepare changes to your project's files: edits, new files, moves and deletes. They can run commands, in a locked box. They **cannot** log in to sites or fill in forms. There is no HTTP API or SDK yet.

## Install

You need Rust (`rustup` picks the right version by itself).

```sh
git clone https://github.com/Kayleexx/ren.git
cd ren
cargo build --release
mkdir -p ~/.cargo/bin
install -m 755 target/release/ren target/release/rend ~/.cargo/bin/
```

Then go to any project folder and start it:

```sh
cd ~/some/project
ren
```

The first screen asks where your agents should think: a local model, a provider (with a key, or, in beta, a ChatGPT or Claude plan), or "explore first". Ren never installs a model server, and downloads a model only when you say yes.

With an online model, your messages, the conversation and any file an agent reads are sent to that provider.

No model yet? Pick "explore first" to look around. Sending a message then shows an example prepared in advance, clearly marked as not live, and keeps your text until you choose a model.

The first start also starts `rend`, the background program, and says so. `ren shutdown` stops it.

## Using Ren

Just run `ren` in your project folder. Everything below happens inside that screen.

You start on **Home**. **Memory** and **Activity** show up at the top once there is something in them. To see them now, type `/memory` or `/activity`, or turn on **show all** in `/settings`. `tab` moves between them.

| Place | What you see |
|---|---|
| **Home** | Your agents, what each is doing, and what happened while you were away |
| **Memory** | What is remembered, how it changed, and how facts connect |
| **Activity** | Every task, its steps, its helpers and what it cost |

Letters you type are always text, on every screen. Shortcuts use `alt` with a letter, such as `alt+s`; the bottom of each screen shows the ones that work there. (On a Mac, turn on "Use Option as Meta key" in your terminal, or click them.) Press `?` any time to see the keys. Press `ctrl+k` to find anything: actions, agents, tasks, notes, files. It also lists every `alt` shortcut that works on the screen you are on, so you never have to remember one. Type `/` in an empty message box to see the main actions, and keep typing to find any other. The mouse works too.

### Talk to an agent

1. Type your question and press `enter`.
2. `alt+enter` starts a new line. `ctrl+e` opens your own editor.
3. To add a file, type `@` and pick it. Add `#10-40` to send only those lines.
4. Type `@sora` to switch to another agent, or `@sora check the tests` to switch and send.
5. `ctrl+c` stops the running task. `ctrl+d` closes the screen and the work keeps running.

If you send a message while a task is working, it waits its turn. To get an answer sooner, type `/now <message>`. The task pauses at its next step, answers you, then carries on. The quick answer is told what the paused task was doing, so you can ask how far it has got. If a message is already waiting, `/now` alone moves it up.

`/chats` starts a new conversation (first row) or brings back an old one.

### Make and manage agents

- `/new sora Help me research storage` creates an agent.
- Press `↑` on Home (or type `/team`) to see your team: what each one is doing, what it may use and what it remembers. There, `enter` talks, `alt+t` shows tasks, `alt+m` memory, `alt+p` permissions, `alt+e` edits, `+` adds one.
- `ctrl+t` (or `/sidebar`) opens a side list of agents next to your chat. `/switch` picks another one.
- `/ask @sora read the config` gives part of your work to Sora. The report comes back to your chat.

### Give it a big job

1. Type `/goal` and what you want.
2. Read the card: it says how much the goal may use, and that its changes are written when it finishes and its test check passes. Deletes and risky files still wait for you. Pick a size with `left` and `right`, then press `enter`.
3. Watch it on the task page. It lists what must be true, who is helping, and how much budget is used.

On the task page, `alt+p` pauses or resumes, `alt+r` doubles the budget, `alt+e` changes the goal, `alt+s` stops it and `alt+y` confirms the result. Changing one part keeps the work done on the others.

It stops and asks you when it is finished, out of budget or time, waiting for permission, or no longer making progress. With a model on this computer, the limits can rise up to four times while parts keep getting finished. A budget counts words read and written, not money. The card shows an estimate of the most it can cost only when your provider publishes the price.

### Check its changes with your tests

Open `/settings`, choose **test check** and type the one command that tests this project, such as `python3 -m unittest` or `cargo test`. It is off until you do, and only you can change it.

From then on, a task that changes files works like this, before you apply anything:

1. Before the first change, Ren runs your command once, so tests that were already failing are not blamed on the agent.
2. When the agent says it has finished, Ren runs it again.
3. If something newly fails, Ren sends the real output back to the agent, at most two times (once if only old failures remain). A command that fails once and passes once is called flaky, never passed.
4. A pass is then tested. Your old tests and test settings are put back and run on the new code. A test that must fail is slipped in, to see that it is noticed (Python, Jest, Go and Rust; other commands say "not checked against tampering"). Up to five changed files are broken on purpose, to name those no test loads.

The task then ends with one of these:

- **Finished**, your command **passed**, with how many tests ran. It says nothing about what your tests do not cover.
- **Not working yet**: the command still fails.
- **Finished, not checked**: the command could not run, ran no tests or fewer than before, your old tests fail on the new code, or a test that must fail passed. Ren names the changed test files so you can read them.

The review and the result line show what the command said.

The command runs in a closed box made with [bubblewrap](https://github.com/containers/bubblewrap):

- No network, and no home folder.
- It sees your project, but whatever it writes is thrown away afterwards.
- It can use programs installed for the whole computer, and Rust from your home folder. Tools installed only in your home folder in other ways, such as with `nvm` or `pyenv`, are not there, and the result is **not checked**. Anything your tests download must already be on disk.
- Files that usually hold passwords or keys, such as `.env`, `.npmrc` and Git's own settings file, read as empty, and so do other dot files (not common tool settings) and files named like `api_token.txt`. A secret written anywhere else in the project can be read by your tests, and what they print goes back to the model. If your tests need a hidden file, they will fail here.
- It stops after 10 minutes, after writing about 4 GB, and is limited to 512 processes. A 4 GB memory limit applies only when systemd can set one for your user; otherwise there is none.

It needs **bubblewrap** and a system that lets ordinary users make sandboxes. Below version 0.11 Ren copies the project into the box, which is slower. Ubuntu 24.04 blocks such sandboxes by default; `ren doctor` shows how to allow it. When the box cannot be made, Ren does not run your command at all and says **not checked**.

A pass means your command succeeded, not that the change is right. The code under test is the agent's, so code written to fake a result could fool it. Read the change.

### Commands

Agents can run commands, such as a build or a code generator. Each one runs in the same closed box as your test command, on your project plus the task's changes so far. What it changes joins the review, so your files stay as they are. Each command starts fresh: files your project ignores, such as build output, are gone afterwards.

There is no network unless the agent asks to download packages. Ren asks you first, and then only the Python (PyPI), JavaScript (npm) and Rust (crates.io) registries can be reached. **Run commands** and **Download packages** in `/permissions` change this. Commands need bubblewrap 0.11 or newer.

### Check that an answer still holds

Finished goals are kept for you. Under any other finished answer that read a file, choose **Tell me if this changes**: press `→` then `enter` on the newest one, or click it. A task's page in **Activity** does the same with `alt+k`.

Ren watches what the answer read: files right away, web pages about once an hour. It says one of three things:

- **quotes unchanged**: everything the answer read is unchanged, or every line it quotes is still in the same place.
- **no longer true**: a line it quotes is gone.
- **can't verify**: Ren can't tell. The words are still in the file but somewhere else, the answer quotes nothing Ren can compare, or the file can't be read.

An ordinary answer is compared by the lines it quotes in `code` or "quotes", or by the values in it if it is JSON. No model is called, so noticing costs nothing. **Quotes unchanged** is about the quoted lines only: it does not mean the answer is still right, that it was right in the first place, or that a statement without a quote was checked.

When a kept answer changes, **Check again** appears under it. With an empty message box, `enter` starts it for the newest one; it puts the question back in the message box, and nothing is sent until you press `enter` again.

On the task page of a result that is no longer true:

- `alt+r` does it again. The new result replaces the broken one.
- `alt+a` lets it redo by itself from now on. This only uses a model on your computer, at most 3 times a day for one result, and stops if a redo does not finish.

### Check before you push, or in CI

`ren check` compares kept answers with the files and exits 3 if one is **no longer true**, or 1 if a file can no longer be read. Anything else Ren **can't verify** is listed but passes. Use `ren check --strict` to fail on that too, and when nothing is kept. No model is called.

To stop a push that breaks a kept answer, save this as `.git/hooks/pre-push` and run `chmod +x` on it. `git push --no-verify` skips it.

```sh
#!/bin/sh
exec ren check
```

It checks your folder as it is now, including changes you have not committed. In a second clone or worktree that you have not set up, it stops the push and says so.

Kept answers live on the computer where you asked, for that one folder. A hosted CI runner has none, so use your own machine as a self-hosted runner. Clone the project there once, ask and keep your questions in that clone, then run this on every push:

```yaml
name: kept answers
on: push
jobs:
  check:
    runs-on: self-hosted
    steps:
      - run: git -C "$HOME/ci/my-project" pull --ff-only
      - run: ren --workspace "$HOME/ci/my-project" check --strict
```

### When an agent needs you

Ren tells you at the bottom of the screen. Press `ctrl+a` to answer.

- Pick **Yes**, **Always yes** or **No** with `←` `→` and press `enter`, or click one. `esc` decides later.
- `/activity` lists what needs you, what is running and what finished. Type to search. `alt+l` puts something off.
- `/permissions` shows and changes what each agent may do. On a folder outside the project, `alt+a` goes back to asking you.

### Review changes

A task never writes straight into your files. It works on a copy of what it changes, and you see one review at the end. Your editor and your own test runs do not see the changes until you apply them.

When it is done, choose **Review changes** under the answer, or press `ctrl+a`. You see the files, the test result and what ran, with:

- **Apply** writes the changes. **Undo its changes** takes them back.
- **Look** shows each file's change (`←` `→`), and `o` shows the test output.
- **Ask for changes** leaves them waiting while you tell the agent what to fix.
- **Discard** drops them. Your files stay as they were.

Nothing is chosen for you; `esc` decides later. If you changed the same file meanwhile, both changes are kept when they are on different lines, and the tests run again on the result. If you change a file after you opened the review, Ren does not apply it: it asks you to look again. When you both changed the same line, pick **Let the agent redo it** or **Keep mine**.

Helpers can change files too, without separate copies of your project. They all work on the same task's changes. An agent that tries to change something another has changed since it read it is told so and reads it again. You review the combined result once, and your test command runs on it. The review says when one agent replaced or deleted what another wrote, or when a helper did not finish.

In `/permissions`, **Edit files** has these settings for each agent:

- **ask me** (the default): you review everything.
- **without asking**: changes are written when the task ends. A task with a delete, a move or a risky change (build files, settings, scripts, anything that looks like a secret, very large changes, or a task that has read web pages) waits for you instead, all of it. So does a task during which you edited a file it was working on, where two agents tried to change the same thing, or where a helper failed with no passing test.
- **never**: the agent does not change files.
- `alt+b` turns on **BYPASS**, which writes everything by itself. It shows a warning first and a red label the whole time. It ends when you close the window, switch agent or start a new conversation, and Ren never remembers it.

Whatever you choose, Ren never edits files outside the project, inside `.git`, or that it recognises as holding passwords or keys. It cannot recognise every one.

**Undo its changes** (`alt+z` when the task is open) shows what will go back and what will be left alone because you changed it, and asks first. If a newer task changed the same file, it names that task so you can undo it first.

### Look at past work

Open **Activity** (or press `ctrl+l` from a chat).

- `/` searches your tasks.
- `enter` opens one. `alt+d` switches between the answer, the steps and technical details. `alt+c` lists everything the model was given, with long parts shortened.
- `alt+u` carries on a task that failed or was stopped.
- `alt+x` deletes a finished task for good, after asking: what you asked, the answer, its steps and helpers, and notes that came only from it. Ren then makes a new backup without it and removes the older ones. If that fails, Ren tells you and tries again later. Your project files stay as they are. An online model may keep its own copy.

A task ends with one clear line, such as **Answered**, **Finished, not checked**, **Not working yet**, **Stuck**, **Nothing changed**, **Stopped** or **Undone**, with which files changed. Under it, **Ran** lists the commands Ren actually ran for the task, or **Ran nothing**, whatever the answer says. A task's page shows each change and what the last test run printed. Without a test command, Ren does not check that a change works.

### Memory

Open **Memory** with `tab`.

- Type to search. `alt+a` adds a note.
- Open a note with `enter`: `alt+e` corrects it, `alt+f` forgets it, `alt+p` shares it or makes it private, `alt+g` shows where it was used.
- `left` and `right` switch between **remembered**, **changes** and **connections**.
- Suggestions wait for you: `alt+y` accepts, `alt+n` rejects. A rejected or forgotten note is not saved again unless you say it again.
- A note saves itself only when it uses your own words. Anything taken from a file or thought up by the model is a suggestion.
- If a note came from a file and the file no longer says it, it shows **source changed** and is not used until the file says it again.
- A new note that only changes a number ("the garage is 520 cm" after "the garage is 500 cm") takes the place of the old one. If you word it differently, both stay; forget the old one yourself.

#### Automatic learning

Learning is **off** until you turn it on. Before anything is spent, Ren says which model it uses and who pays.

- `alt+l` turns it on or off. Turned on, Ren reads each finished task again and writes down facts worth keeping. When nothing else is running it also tidies up its notes.
- `alt+d` tidies up now. `alt+shift+d` goes through all older tasks; press it again to stop.
- Online models stop at about 15,000 words a day (20,000 "tokens", the unit providers charge by). Change it with `ren memory learning --limit 50000`, in tokens.

A note belongs to one agent unless you share it. Forgetting also makes a new backup without it and removes the older ones. The task it came from keeps its own text until you delete that task. Backups you made yourself are not touched.

**Connections** draws how things relate. Press `alt+a` and write a line like this:

```text
graph: gateway=Gateway | depends_on | identity=Identity
```

You can use `uses`, `depends_on`, `verifies_with`, `part_of`, `replaces`, `connects_to` and `primary_store`. A search typed with `/` on the notes also narrows this view; `esc` shows everything again.

### Models and settings

- `/model` changes the model. The one you use now comes first, then the ones you used before, then those that can read files and act. **Show more** lists the rest. Type to search all of them, or type a model's exact name. Prices are shown only when the provider publishes them. If a goal needs a price Ren does not have yet, it looks it up by itself in the background. A key you type is kept in your computer's password store (the desktop keyring; needs `secret-tool`). Ren never writes a key to its own files.
- **Beta:** to use your ChatGPT subscription instead of a key, choose **Connect a provider**, then **ChatGPT plan**, on the first screen or later with `/model`. This needs a running desktop keyring. You sign in on OpenAI's own page. At your plan's limit Ren stops and says so; it never switches to a paid key. It has only been tested with a stand-in server so far.
- **Beta:** to use your Claude plan, install Claude Code, run `claude auth login`, then choose **Connect a provider** and **Claude Code**. Ren starts the app you installed and never sees its sign-in. If the app would use a paid API key instead of your plan, Ren says so and asks first. Only Ren's own tools can be used, so review and undo work as usual. It has not been tried with a real plan yet.
- `/settings` changes the look, the cat, the keys and the mouse.
- Web pages: paste a link and the agent can read it. To let it search too, open `/settings`, choose **web search**, and type `tavily` (with `TAVILY_API_KEY` set) or your SearXNG address. Agents then search by themselves, and every search is listed under the task. Search words leave your computer. `/permissions` turns web access off per agent.
- `/status` shows what is running and how much memory it uses; `alt+u` there hides or shows the live gauge. `/shutdown` stops the background program.

To select text with the mouse, hold `shift`, or press `f2` to turn mouse capture off. `ctrl+y` copies an answer or a code block.

## From the shell (optional)

For quick questions without opening the screen:

```sh
ren "which database does this project use?"   # ask main
ren @sora "compare the options in docs/"      # ask another agent
ren run main "survey the docs" --detach       # start it and get your shell back
ren work                                      # recent tasks
ren inspect <id>                              # what a task did
ren apply <id>                                # write a task's changes (--keep-mine)
ren discard <id>                              # or drop them
ren continue <id>                             # watch a task, or carry on a failed one
ren goal <id> show                            # a goal's parts and budget
ren check --keep <id>                         # keep a finished result checked (--off to stop)
ren check                                     # exits 3 if a kept result broke, 1 if it cannot be read
ren memory dream                              # tidy up memory now (--deep, --stop)
ren doctor                                    # check the installation, your disk type and which server gets your key
ren shutdown                                  # stop the background program
```

`ren --help` lists the rest. Add `--json` for output other programs can read.

## Privacy and safety

- Agents read inside the folder you started in. The first time you use a folder, Ren asks before setting it up. A second clone or worktree counts as its own folder.
- For a folder outside it, they ask you first, unless you typed its path in your message. **Yes** covers the one file or folder shown, for that task. If it changes to something else while Ren waits, Ren asks again.
- An address you typed or a search returned is opened. Any other address, including a link on a page, is asked about first: this one, this whole site for the task, or no. Addresses on your own computer or private network are refused.
- A search or address is not sent if it holds something that looks like a key or password, or a long piece copied from a file the agent read. Short pieces, or text that is scrambled or encoded, can get through.
- Hidden files such as `.env`, settings files named for secrets (`prod.env`, `secrets.yaml`), key files and links out of the folder are never read.
- Ren looks for keys, tokens and passwords in the files agents read and shows the model `*` instead. It goes by how they are written, so **it will miss some**, such as a password that is an ordinary word in a sentence. Keep real secrets out of the folder if it matters. Values in the folder's `.env`, credential and key files are also masked wherever they are copied (three folders deep).
- If you type something that looks like a key or password, Ren holds the message and asks before sending it. It cannot recognise every one.
- With a local model and web search off, nothing leaves your machine except pages you ask it to open or say yes to.

## Your data

Everything is in `~/.local/share/ren`. Use `--data-dir` or `REN_DATA_DIR` to keep it somewhere else.

A new version may upgrade the database, and older versions will then refuse to open it. Before upgrading, Ren saves a copy next to it named `before-schema-<new>-was-<old>.db`.

To go back, run `ren shutdown`, copy that file to `ren.db` inside a **new** private folder, and start the old version with `--data-dir` pointing there. Anything created after the upgrade stays only in the upgraded folder.

Once an hour, if something changed, Ren also saves a backup there. It checks each new backup before it removes an old one. It keeps the newest three, and the last one of up to three earlier days. Each one is as big as your data. Together they stay under 2 GB, but the newest is always kept, even if it is bigger. When Ren starts, it checks its data. If the file is damaged, `ren` says so, shows when the newest good backup was made and what you would lose, and offers to bring it back. Nothing is replaced until you say yes.

- What happened after that backup was made is missing. Work that was unfinished in it is stopped, so nothing runs twice.
- The damaged file is kept as `damaged-<number>.db`. It is erased the next time you delete a task or forget a note, because it may still hold that text.
- The backups are on the same drive. If the drive itself fails, they go with it, so keep your own copy of the folder somewhere else.

## Limits

- Linux only.
- A review with more than 2,000 files or 500 MB can only be looked at or discarded.
- A web page is judged by its text; pages that need a browser or a login cannot be read.
- Folders on network drives are checked only when you ask.
- Helpers can go two levels deep.
- File search skips what `.gitignore` excludes, covers up to 200,000 files and stops after 8 seconds.
- Memory search matches words, not meaning.
- Ren does not check facts. Answers are only as good as the model.
- The test check runs one command per project. It cannot install anything.
- A command's changes to files over 10 MB, or to more than 200 MB or 20,000 files at once, are not kept. A file it makes runnable is not made runnable in your project.
- Package downloads are tested against a stand-in, not the real registries.
- A test you rename counts as a new one, so it may be reported as newly failing.
- A task you stop keeps what it had prepared. Look before you apply it.
- A note in your own words is not proven true, and a reworded copy of a rejected note can be suggested again.
- Files read by searching are not rechecked for notes, only files read directly.
- A rule is an instruction the model can ignore. Use permissions for anything that must not happen.
- Power cuts are tested only on **ext4** and **btrfs**, in a virtual machine, not on real drives. On any other kind of disk, `ren doctor` warns you.
- Ren trusts the drive when it says something is saved. Some drives say so too early. If the power fails then, the last work, an apply or an undo can be lost or half done.

## Working on Ren

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

### How it fits together

```
ren (screen and commands)  --  rend.sock  --  rend (background program)
                                                |
                          scheduler -> agent loop -> model provider
                                |            |
                            ren.db      tools
```

| Crate | What it holds |
|---|---|
| `protocol` | The messages `ren` and `rend` exchange |
| `daemon` | `rend`: the socket and its clients |
| `core` | Everything that does the work |
| `cli` | The `ren` command and the terminal screen |

Inside `crates/core/src`:

- `storage/` is the only code that touches the database. Each change is one transaction, and published migrations are never edited.
- `scheduler.rs` picks which task runs next. A task holds a claim, so after a crash it resumes once and steps already recorded are not repeated.
- `harness.rs` is the loop: build the context, call the model, check the reply, run tools, save.
- `model/` has one interface, `ModelProvider`, with OpenAI-style, Anthropic, ChatGPT-plan and Claude Code implementations. `tests/providers.rs` runs the same checks against each supported provider with a fake server.
- `tool/` reads files inside the workspace and nowhere else unless you allow a folder. It writes only inside the workspace.
- `watch.rs` and `kept.rs` notice when a saved answer stops being true, without calling a model.

Ren is licensed under [Apache 2.0](LICENSE).
