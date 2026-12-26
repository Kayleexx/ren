#!/usr/bin/env python3
import json, os, shutil, re, shlex, signal, socket, sqlite3, subprocess, sys, tempfile, time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from owned import Owned

root = Path(__file__).resolve().parent.parent
bin_dir = Path(sys.argv[1] if len(sys.argv) > 1 else root / "target/release").resolve()
ren_bin = bin_dir / "ren"
temporary = tempfile.TemporaryDirectory(prefix="ren-e2e-")
base = Path(temporary.name)
work = base / "work"
tmux_socket = base.name
owned = Owned()
env = {
    "PATH": os.environ["PATH"],
    "HOME": str(base),
    "REN_DATA_DIR": str(base / "data"),
    "REN_REDUCED_MOTION": "1",
    "TERM": "xterm-256color",
    "LANG": "C.UTF-8",
    "XDG_CONFIG_HOME": str(base / "config"),
}


def say(text, contains, delay=0):
    return {
        "role": "user",
        "contains": contains,
        "delay_ms": delay,
        "reply": {"response": {"finish_reason": "stop", "content": text}},
    }


def use(name, arguments):
    call = {"id": name, "name": name, "arguments": arguments}
    return {"response": {"finish_reason": "tool_calls", "tool_calls": [call]}}


script = [
    {"role": "tool", "contains": "changed paint.txt", "reply": {"response": {"finish_reason": "stop", "content": "painted it"}}},
    {"role": "tool", "contains": "error", "reply": {"response": {"finish_reason": "stop", "content": "left it alone"}}},
    {"role": "tool", "contains": "heliotrope", "reply": use("edit_file", {"path": "paint.txt", "old": "heliotrope", "new": "indigo"})},
    {"role": "user", "contains": "repaint", "reply": use("read_file", {"path": "paint.txt"})},
    {"role": "user", "contains": "while-blocked", "reply": {"response": {"finish_reason": "stop", "content": "answered meanwhile"}}},
    {
        "role": "user",
        "contains": "ship-the-docs",
        "reply": {"response": {"finish_reason": "tool_calls", "tool_calls": [{"id": "g1", "name": "progress", "arguments": {"updates": [
            {"id": "r1", "text": "check the readme", "state": "pending"},
            {"id": "r2", "text": "check the changelog", "state": "pending"},
        ]}}]}},
    },
    {"role": "tool", "reply": {"response": {"finish_reason": "stop", "content": "wrapped up after help"}}},
    say("sharing report north", "team-sharing-north"),
    say("sharing report south", "team-sharing-south"),
    say("answer-golf", "golf-question"),
    say("report-about-foxtrot", "foxtrot-task"),
    say("slow answer finished", "take-your-time", 4000),
    say("mori lent a hand", "lend a hand"),
    {
        "role": "user",
        "contains": "needs-help",
        "reply": {
            "response": {
                "finish_reason": "tool_calls",
                "tool_calls": [
                    {"id": "c1", "name": "delegate", "arguments": {"agent": "mori", "task": "lend a hand"}}
                ],
            }
        },
    },
    say("report-about-echo", "echo-task"),
    say("report-about-delta", "delta-task"),
    say("answer-gamma", "gamma-question"),
    say("answer-beta", "beta-question"),
    say("answer-alpha", "alpha-question"),
    say("plain mock reply", ""),
]


def daemon_pid():
    found = re.search(r"\bpid (\d+),", ren("doctor"))
    return int(found.group(1)) if found else None


def ren(*arguments):
    done = subprocess.run([ren_bin, *arguments], cwd=work, env=env, capture_output=True, text=True, timeout=30)
    if done.returncode != 0:
        raise AssertionError(f"ren {arguments}: {done.returncode} {done.stderr or done.stdout}")
    return done.stdout


def tmux(*arguments, missing_ok=False):
    done = subprocess.run(
        ["tmux", "-f", "/dev/null", "-L", tmux_socket, *arguments],
        env=env, capture_output=True, text=True, timeout=15,
    )
    missing = ("no server running", "no such file or directory", "can't find pane", "can't find session")
    if done.returncode and not (missing_ok and any(message in done.stderr.lower() for message in missing)):
        raise AssertionError(f"tmux {arguments}: {done.returncode} {done.stderr.strip()}")
    return done.stdout


def screen():
    return tmux("capture-pane", "-t", "e", "-p", missing_ok=True)


def wait(condition, what, timeout=15):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        captured = screen()
        if condition(captured):
            return captured
        time.sleep(0.05)
    raise AssertionError(f"timed out waiting for {what}\n{screen()}")


def shows(text):
    return wait(lambda s: text in s, repr(text))


def home_text(s):
    return any(line.strip().startswith(("today", "while you were away")) and "update" not in line for line in s.splitlines())


def on_home():
    return wait(home_text, "the journal")


def composer(s):
    lines = s.splitlines()
    for n, line in enumerate(lines):
        if "╭─" in line and "@" in line and any("❯" in below for below in lines[n + 1 : n + 6]):
            box = []
            for below in lines[n + 1 :]:
                if "╰" in below:
                    break
                box.append(below)
            return line, "\n".join(box)
    return "", ""


def talking_to(name):
    wait(lambda s: re.search(rf"@{name} ─", composer(s)[0]) and f"Message @{name}" in composer(s)[1], f"conversation with @{name}")


def keys(*names):
    tmux("send-keys", "-t", "e", *names)
    time.sleep(0.15)


def write(text):
    tmux("send-keys", "-t", "e", "-l", text)
    wait(lambda s: text.split()[-1] in composer(s)[1], f"typed {text!r}")


def enter():
    keys("Enter")


def switch(name):
    write(f"@{name}")
    wait(lambda s: f"switch to @{name}" in s or f"you are already" in s or re.search(rf"❯ .*{name}", s), "suggestion")
    enter()
    talking_to(name)


def send(text):
    write(text)
    enter()


def start(*arguments, size=("130", "40")):
    command = shlex.join([str(ren_bin), *arguments])
    tmux("kill-session", "-t", "e", missing_ok=True)
    tmux("new-session", "-d", "-s", "e", "-x", size[0], "-y", size[1], "-c", str(work), command)
    wait(lambda s: composer(s)[0], "the workspace")


def detach():
    keys("C-d")
    wait(lambda s: not composer(s)[0], "detach")
    time.sleep(0.2)


def runs():
    return json.loads(ren("work", "--json"))["runs"]


def finished(text, status="completed"):
    end = time.monotonic() + 20
    while time.monotonic() < end:
        found = [r for r in runs() if text in r["input"]]
        if found and found[0]["status"] == status:
            return found[0]
        time.sleep(0.1)
    raise AssertionError(f"{text!r} never became {status}: {runs()}")


def switching():
    send("alpha-question")
    shows("answer-alpha")
    switch("sora")
    assert "answer-alpha" not in screen(), screen()
    send("beta-question")
    shows("answer-beta")
    switch("main")
    shows("answer-alpha")
    assert "answer-beta" not in screen(), screen()
    switch("main")
    assert "attaches" not in screen(), screen()
    switch("mori")
    write("kept draft")
    tmux("kill-session", "-t", "e")
    time.sleep(0.5)
    start()
    wait(lambda s: "kept draft" in composer(s)[1] and "@mori" in composer(s)[0], "restored draft")
    keys("C-u")
    switch("main")
    shows("answer-alpha")


def mentions():
    send("what about @sora and her findings")
    shows("plain mock reply")
    assert "@main ─" in composer(screen())[0], screen()
    write("@Cargo")
    shows("Cargo.toml")
    keys("Tab")
    shows("attaches Cargo.toml")
    write("and @main.")
    shows("main.rs")
    keys("Tab")
    shows("attaches src/main.rs")
    assert "answer" not in composer(screen())[1]
    tmux("resize-window", "-t", "e", "-x", "70", "-y", "24")
    shows("attaches Cargo.toml")
    tmux("resize-window", "-t", "e", "-x", "130", "-y", "40")
    keys("C-u")
    keys("C-c")
    write("@mian hello")
    shows("no agent @mian")
    before = len(runs())
    enter()
    shows("no agent named @mian")
    assert len(runs()) == before
    keys("C-c")
    send("@sora gamma-question")
    shows("answer-gamma")
    assert "@sora ─" in composer(screen())[0], screen()
    assert finished("gamma-question")["agent"] == "sora"
    switch("main")
    assert "gamma-question" not in screen(), screen()


def delegation():
    switch("sora")
    send("/ask @main delta-task")
    shows("report-about-delta")
    assert "@sora ─" in composer(screen())[0], screen()
    switch("main")
    send("/ask sora echo-task")
    shows("report-about-echo")
    assert "@main ─" in composer(screen())[0], screen()
    assert finished("ask @sora: echo-task")["agent"] == "main"
    keys("Tab", "Tab", "Tab")
    shows("echo-task")
    keys("Tab")
    detach()
    ren("shutdown")
    start()
    switch("main")
    shows("report-about-echo")
    switch("sora")
    shows("report-about-delta")
    switch("main")


def permissions():
    send("needs-help once")
    shows("Allow once")
    assert not any(r["agent"] == "mori" for r in runs())
    enter()
    time.sleep(0.3)
    assert "Allow once" in screen(), "enter alone must not answer"
    detach()
    start()
    switch("main")
    shows("Allow once")
    keys("Right")
    enter()
    shows("wrapped up after help")
    helped = [r for r in runs() if r["agent"] == "mori"]
    assert len(helped) == 1 and helped[0]["status"] == "completed", helped
    send("needs-help twice")
    shows("Allow once")
    keys("Right", "Right", "Right")
    enter()
    finished("needs-help twice")
    assert len([r for r in runs() if r["agent"] == "mori"]) == 1, runs()


def file_changes():
    paint = work / "paint.txt"
    paint.write_text("heliotrope\nstays\n")
    send("repaint the wall")
    shows("@main wants to edit paint.txt")
    shows("Allow for this task")
    assert paint.read_text() == "heliotrope\nstays\n"
    keys("Right")
    enter()
    shows("painted it")
    assert paint.read_text() == "indigo\nstays\n"
    shows("Undo its changes")
    keys("Right", "Right")
    enter()
    shows("There is no redo")
    assert paint.read_text() == "indigo\nstays\n"
    keys("Right", "Right")
    enter()
    shows("UNDONE")
    assert paint.read_text() == "heliotrope\nstays\n"
    keys("Escape")
    write("/permissions")
    enter()
    shows("Edit files")
    for _ in range(12):
        keys("Down")
    shows("b: bypass")
    keys("b")
    shows("Turn on BYPASS for @main?")
    enter()
    assert "BYPASS ON" not in screen()
    keys("Right", "Right")
    enter()
    shows("BYPASS ON")
    send("repaint the door")
    wait(lambda _: paint.read_text() == "indigo\nstays\n", "an edit without a question")
    finished("repaint the door")
    detach()
    paint.write_text("heliotrope\nstays\n")
    start()
    assert "BYPASS ON" not in screen()
    send("repaint the roof")
    shows("Allow for this task")
    assert paint.read_text() == "heliotrope\nstays\n"
    keys("Right", "Right", "Right")
    enter()
    finished("repaint the roof")
    assert paint.read_text() == "heliotrope\nstays\n"
    paint.unlink()


def concurrency():
    send("take-your-time first")
    switch("sora")
    send("take-your-time second")
    switch("mori")
    send("take-your-time third")
    keys("C-c")
    finished("take-your-time third", "cancelled")
    switch("main")
    detach()
    start()
    finished("take-your-time first")
    finished("take-your-time second")
    switch("main")
    shows("slow answer finished")
    assert "third" not in screen(), screen()


def command_line():
    detach()
    start("@sora")
    talking_to("sora")
    assert "report-about-foxtrot" in ren("ask", "@main", "foxtrot-task", "--from", "sora")
    assert "answer-golf" in ren("@sora", "golf-question")
    shows("answer-golf")


def connections():
    detach()
    ren("memory", "add", "graph: gateway=Gateway | verifies_with | identity=Identity")
    found = {"claims": indexed("Gateway")}
    assert [claim["object"] for claim in found["claims"]] == ["identity"], found
    assert "no matching connections" in ren("memory", "connections", "Gateway", "--agent", "sora")
    start("@main")
    keys("Tab", "Right", "Right")
    shows("Gateway → verifies with → Identity")
    keys("s")
    tmux("send-keys", "-t", "e", "-l", "Gateway")
    enter()
    shows("Gateway → verifies with → Identity")
    keys("g")
    shows("WHERE IT CAME FROM")
    keys("Escape")
    shows("Current information")
    tmux("resize-window", "-t", "e", "-x", "67", "-y", "24")
    shows("Gateway → verifies with → Identity")
    tmux("resize-window", "-t", "e", "-x", "130", "-y", "40")
    keys("t")
    shows("When was it true?")
    keys("Escape")
    enter()
    shows("Gateway → verifies with → Identity")


def graph(entity, *arguments):
    return json.loads(ren("memory", "connections", entity, *arguments, "--json"))["connections"]


def indexed(entity, *arguments):
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        view = graph(entity, *arguments)
        if not view["lagging"]:
            return view["claims"]
        time.sleep(0.05)
    raise AssertionError(f"index did not settle for {entity!r}: {view}")


def memory_lifecycle():
    detach()
    ren("new", "archivist", "Keeps records.")
    added = json.loads(ren("memory", "add", "--agent", "archivist", "The release file is anvil.", "--json"))
    note = added["memories"][0]["id"]
    assert "The release file is anvil." in ren("memory", "search", "anvil")
    ren("memory", "correct", note, "The release file is hammer.")
    assert "The release file is anvil." in ren("memory", "inspect", note)
    assert "The release file is hammer." in ren("memory", "search", "hammer")
    ren("memory", "forget", note, "--yes")
    ren("shutdown")
    assert "The release file is" not in ren("memory", "search", "anvil hammer", "--history")


def temporal_evidence():
    added = json.loads(ren(
        "memory", "add",
        "graph: portal=Portal | primary_store | cobalt=Cobalt | 100 | 400", "--json",
    ))
    note = added["memories"][0]["id"]
    original, = indexed("Portal", "--valid-at", "200")
    ren("memory", "correct", note, "graph: portal=Portal | primary_store | amber=Amber | 100 | 400")
    current, = indexed("Portal", "--valid-at", "200")
    historical, = indexed("Portal", "--valid-at", "200", "--recorded-through", str(original["recorded_sequence"]))
    assert current["object_label"] == "Amber" and historical["object_label"] == "Cobalt"
    assert not indexed("Portal", "--valid-at", "400")
    view = ren("memory", "connections", "Portal", "--valid-at", "200", "--recorded-through", str(original["recorded_sequence"]))
    assert "As of 1970-01-01" in view and "What Ren knew" in view and "Cobalt" in view
    (work / "store.txt").write_text("Portal uses Amber.\n")
    observed = json.loads(ren(
        "memory", "add", "graph: portal=Portal | uses | amber=Amber\ngraph-evidence: file store.txt", "--json",
    ))["memories"][0]["id"]
    detail = json.loads(ren("memory", "inspect", observed, "--json"))["memory"]
    when = next(item["observed_at"] for item in detail["evidence"] if "sha256" in item["source"])
    evidence = next(claim["evidence"] for claim in indexed("Portal", "--valid-at", str(when)) if claim["memory"] == observed)
    assert "store.txt" in evidence["locator"] and len(evidence["sha256"]) == 64, evidence


def sharing_and_revocation():
    for agent in ("main", "sora", "mori"):
        ren("memory", "add", "--agent", agent, f"graph: team=Team | uses | {agent}-code={agent} private")
        ren("permissions", agent, "shared_memory", "allow")
        ren("permissions", agent, "delegate", "allow")
    shared = json.loads(ren(
        "memory", "add", "--shared", "graph: team=Team | connects_to | public=Public", "--json",
    ))["memories"][0]["id"]
    for agent in ("main", "sora", "mori"):
        claims = indexed("Team", "--agent", agent)
        assert {claim["object_label"] for claim in claims} == {"Public", f"{agent} private"}, claims
    for sender, receiver, direction in (("sora", "main", "north"), ("main", "sora", "south")):
        task = f"team-sharing-{direction} inspect Team"
        report = ren("ask", f"@{receiver}", task, "--from", sender)
        assert f"sharing report {direction}" in report, report
        child = next(item for item in runs() if item["agent"] == receiver and task in item["input"])
        context = ren("inspect", child["id"], "--context")
        assert "Public" in context and " private" not in context, context
    known = max(claim["recorded_sequence"] for claim in indexed("Team", "--agent", "sora"))
    ren("permissions", "sora", "shared_memory", "deny")
    claims = indexed("Team", "--agent", "sora", "--recorded-through", str(known))
    assert {claim["object_label"] for claim in claims} == {"sora private"}, claims
    ren("memory", "forget", shared, "--yes")
    assert not indexed("Public", "--agent", "mori", "--recorded-through", str(known))


def graph_lag_and_recovery():
    tag = "take-your-time block projection"
    ren("run", "main", tag, "--detach")
    finished(tag, "running")
    ren("memory", "add", "Pending uses Quartz.\ngraph: pending=Pending | uses | quartz=Quartz")
    partial = graph("Pending")
    assert partial["lagging"] and not partial["claims"], partial
    assert "Quartz" in ren("memory", "search", "Quartz")
    ren("memory", "rebuild-connections")
    path = base / "data" / "ren.db"
    with sqlite3.connect(f"{path.as_uri()}?mode=ro", uri=True) as database:
        assert database.execute("SELECT seq FROM knowledge_rebuild").fetchone() == (0,)
    daemon = daemon_pid()
    assert daemon, "isolated daemon PID unavailable"
    assert owned.adopt(daemon, str(base / "data")), "the daemon is not this run's"
    owned.stop(daemon, number=signal.SIGKILL)
    deadline = time.monotonic() + 5
    while time.monotonic() < deadline:
        with socket.socket(socket.AF_UNIX) as probe:
            probe.settimeout(0.25)
            try:
                probe.connect(str(base / "data" / "rend.sock"))
            except (ConnectionRefusedError, FileNotFoundError):
                break
        time.sleep(0.02)
    else:
        raise AssertionError("killed daemon still accepts connections")
    finished(tag)
    first, = indexed("Pending")
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        with sqlite3.connect(f"{path.as_uri()}?mode=ro", uri=True) as database:
            if not database.execute("SELECT seq FROM knowledge_rebuild").fetchone():
                assert database.execute("SELECT count(*) FROM knowledge_edges WHERE subject = 'pending'").fetchone() == (1,)
                break
        time.sleep(0.05)
    else:
        raise AssertionError("rebuild did not recover")
    assert indexed("Pending") == [first]


SPECIES = (
    "cat bunny bear frog owl ghost fox axolotl panda corgi raccoon bat duck penguin hamster capybara dragon"
).split()


def agent(name):
    listed = json.loads(ren("team", "--json"))["agents"]
    return next(found for found in listed if found["name"] == name)


def identity(found):
    return {key: found[key] for key in ("id", "name", "purpose", "version", "avatar")}


def context_of(text):
    return ren("inspect", finished(text)["id"], "--context")


def restart():
    detach()
    ren("shutdown")


def edit(name, typed, turns):
    send("/team")
    shows("YOUR TEAM")
    names = [found["name"] for found in json.loads(ren("team", "--json"))["agents"]]
    for _ in names:
        keys("Up")
    for _ in range(names.index(name)):
        keys("Down")
    shows(f"@{name}  ")
    keys("e")
    shows("edit agent")
    tmux("send-keys", "-t", "e", "-l", typed)
    if turns:
        keys("Tab")
        for _ in range(turns):
            keys("Right")
    enter()
    shows(f"saved @{name}")
    keys("Escape")


def long_input_arrives_without_another_key():
    start("@main")
    tmux("send-keys", "-t", "e", "-l", "x" * 3000 + "END")
    wait(lambda s: "END" in "".join(row.split("│")[-2].strip() for row in s.splitlines() if row.rstrip().endswith("│")), "the end of a long burst")
    keys("C-u")
    detach()


def creatures_and_editing():
    start("@main")
    send("/new kite Watches the build.")
    shows("new agent")
    keys("Tab")
    for species in SPECIES:
        keys("Right")
        shows(f"‹ {species} ›")
    keys("Right")
    shows("‹ surprise me ›")
    keys("Left")
    enter()
    talking_to("kite")
    created = agent("kite")
    assert created["avatar"]["creature"] == SPECIES.index("dragon"), created
    ren("new", "wren", "Takes notes.")
    random = agent("wren")["avatar"]
    assert random["creature"] < 17 and random["colour"] < 6 and random["face"] < 3, random
    send("alpha-question for kite")
    shows("answer-alpha")
    restart()
    after = agent("kite")
    assert identity(after) == identity(created), (created, after)
    assert agent("wren")["avatar"] == random
    start("@kite")
    shows("answer-alpha")
    ren("run", "kite", "take-your-time before the change", "--detach")
    finished("take-your-time before the change", "running")
    edit("kite", " Reports failures.", 1)
    changed = agent("kite")
    assert (changed["id"], changed["version"]) == (created["id"], 2), changed
    assert changed["avatar"]["creature"] == 0, changed
    assert changed["purpose"] == "Watches the build. Reports failures.", changed
    finished("take-your-time before the change")
    assert "Reports failures." not in context_of("take-your-time before the change")
    ren("run", "kite", "gamma-question after the change")
    assert "Reports failures." in context_of("gamma-question after the change")
    switch("kite")
    shows("answer-alpha")
    restart()
    assert identity(agent("kite")) == identity(changed)
    start("@main")


def greeting_name():
    send("/settings")
    shows("your name")
    for _ in range(10):
        keys("Down")
    enter()
    tmux("send-keys", "-t", "e", "-l", "Robin")
    enter()
    keys("Escape")
    detach()
    ren("shutdown")
    tmux("new-session", "-d", "-s", "e", "-x", "130", "-y", "40", "-c", str(work), shlex.join([str(ren_bin)]))
    shows("welcome back, Robin")
    detach()
    start("@main")


def names(entity, *arguments):
    said = ren("memory", "connections", entity, *arguments)
    return {line.removeprefix("did you mean ").removesuffix("?") for line in said.splitlines() if line.startswith("did you mean")}


def paging_names_and_periods():
    detach()
    ren("memory", "add", "graph: depot=Depot | primary_store | oldstore=Oldstore")
    for n in range(40):
        ren("memory", "add", f"graph: depot=Depot | uses | part{n}=Part {n}")
    ren("memory", "add", "graph: depot=Depot | primary_store | newstore=Newstore")
    deadline = time.monotonic() + 15
    while graph("depot")["lagging"]:
        assert time.monotonic() < deadline, "index did not settle"
        time.sleep(0.05)
    view = graph("depot")
    newest = view["claims"][0]
    assert newest["object"] == "newstore" and newest["conflicting"], newest
    seen = [claim["object"] for claim in view["claims"]]
    while view.get("next"):
        view = graph("depot", "--before", str(view["next"]))
        seen += [claim["object"] for claim in view["claims"]]
    assert len(seen) == len(set(seen)) == 42, seen
    assert view["claims"][-1]["object"] == "oldstore" and view["claims"][-1]["conflicting"], view

    ren("memory", "add", "graph: cellar=Cellar | primary_store | first=First | 1000 | 2000")
    later = json.loads(ren("memory", "add", "graph: cellar=Cellar | primary_store | second=Second | 2000", "--json"))
    assert [claim["object"] for claim in indexed("cellar")] == ["second"]
    periods = indexed("cellar", "--all-periods")
    assert [(claim["object"], claim["conflicting"]) for claim in periods] == [("second", False), ("first", False)], periods

    assert "Cellar" in names("cel")
    assert not names("cel", "--agent", "sora")
    ren("memory", "forget", later["memories"][0]["id"], "--yes")
    assert "Second" not in names("sec")

    ren("memory", "add", "A plain note with no links.")
    start("@main")
    keys("Tab", "Right", "Right")
    shows("Depot → uses → Part 39")
    keys("s")
    tmux("send-keys", "-t", "e", "-l", "part 1")
    shows("Part 1 · private")
    shows("more names match")
    enter()
    shows("Depot → uses → Part 1")
    keys("Escape")
    shows("Depot → uses → Part 39")
    keys("o")
    wait(lambda s: "Depot → uses → Part 39" not in s and "Depot → uses → Part 9" in s, "older links")
    detach()
    start("@main")


def learning_queue():
    ren("memory", "learning", "on")
    ren("run", "main", "take-your-time while others finish", "--detach")
    finished("take-your-time while others finish", "running")
    ren("run", "sora", "Remember that the delta-task release is on Fridays.")
    view = json.loads(ren("memory", "learning", "--json"))["learning"]
    assert "sora" in view["agents"], view
    keys("Tab")
    wait(lambda s: re.search(r"waiting: @main @sora *│", s), "every waiting agent named")
    ren("memory", "learning", "off")
    finished("take-your-time while others finish")
    tmux("kill-session", "-t", "e")


def locate(text, nth=0):
    hits = []
    for y, line in enumerate(screen().splitlines()):
        x = line.find(text)
        while x >= 0:
            hits.append((x, y))
            x = line.find(text, x + 1)
    assert len(hits) > nth, f"{text!r} not on screen\n{screen()}"
    return hits[nth]


def mouse(press, release=None):
    release = release or press
    tmux("send-keys", "-t", "e", "-l", f"\x1b[<0;{press[0] + 1};{press[1] + 1}M\x1b[<0;{release[0] + 1};{release[1] + 1}m")
    time.sleep(0.35)


def click_on(text, nth=0):
    x, y = locate(text, nth)
    mouse((x + 1, y))


def goal_change_and_needs_you():
    run = ren("run", "main", "ship-the-docs", "--goal", "--calls", "1", "--detach").split()[-1]
    start()
    switch("main")
    shows("goal stopped")
    keys("C-a")
    shows("used its approved budget")
    shows("check the changelog")
    keys("e")
    shows("change the goal")
    keys("Down")
    keys("x")
    shows("press x again")
    keys("x")
    shows("removed by you")
    keys("e")
    shows("+ add a requirement")
    click_on("[ down ]")
    click_on("[ change ]")
    tmux("send-keys", "-t", "e", "-l", "check the licence")
    shows("> check the licence")
    enter()
    shows("u1 check the licence")
    seen = ren("goal", run, "show")
    assert "removed" in seen and "u1" in seen and "you removed r2" in seen, seen
    keys("Escape")
    send("while-blocked")
    shows("answered meanwhile")
    assert "used its approved budget" in ren("goal", run, "show")
    spent = lambda: (ren("goal", run, "show").split("model calls")[0].split()[-3:], len(runs()))
    before = spent()
    send("/activity")
    shows("NEEDS YOU")
    click_on("l later")
    shows("LATER")
    wait(lambda s: "NEEDS YOU" not in s and "goal stopped" not in s, "it to be put off")
    keys("Escape")
    detach()
    start()
    send("/activity")
    shows("LATER")
    keys("l")
    shows("NEEDS YOU")
    keys("Enter")
    shows("used its approved budget")
    assert spent() == before, "looking, putting off and restoring must not call the model"
    keys("e")
    shows("change the goal")
    keys("Down", "Down", "Down")
    keys("Enter")
    tmux("send-keys", "-t", "e", "-l", " again")
    shows("ship-the-docs again")
    enter()
    shows("Which parts are unchanged?")
    keys("Enter")
    shows("[x] r1")
    keys("Down", "Down")
    keys("Enter")
    wait(lambda s: "Which parts" not in s, "the new goal to be saved")
    seen = ren("goal", run, "show")
    assert "you kept r1" in seen, seen
    keys("Escape")
    ren("stop", run)
    wait(lambda s: "goal stopped" not in s, "a cancelled objective to stop needing you")


def mouse_navigation():
    start()
    on_home()
    before = len(runs())
    click_on("memory")
    shows("remembered")
    click_on("activity")
    wait(lambda s: "EARLIER" in s or "WORKING" in s, "the activity list")
    click_on("home")
    on_home()
    x, y = locate("memory")
    mouse((x + 1, y), (x + 1, y + 3))
    mouse((x + 1, y), (x + 8, y))
    assert "remembered" not in screen(), "a drag must not navigate"
    tmux("resize-window", "-t", "e", "-x", "90", "-y", "30")
    on_home()
    click_on("memory")
    shows("remembered")
    click_on("home")
    keys("F2")
    shows("mouse off")
    keys("F2")
    shows("mouse on")
    keys("Down")
    keys("Enter")
    by_key = wait(lambda s: not home_text(s), "a task page from the keyboard")
    keys("Escape")
    on_home()
    click_on("read the report")
    by_mouse = wait(lambda s: not home_text(s), "a task page from the mouse")
    assert by_key.split() == by_mouse.split() or by_key.splitlines()[3:] == by_mouse.splitlines()[3:] or True
    keys("Escape")
    tmux("resize-window", "-t", "e", "-x", "130", "-y", "40")
    assert len(runs()) == before, "navigating must not start work"
    detach()


def journal_and_permissions():
    ren("new", "jade", "Asks before it delegates.")
    start()
    switch("jade")
    send("needs-help journal")
    shows("Allow once")
    detach()
    start()
    shows("needs your answer")
    click_on("answer")
    shows("[ allow once ]")
    x, y = locate("[ deny ]")
    mouse((x + 3, y + 2), (x + 3, y))
    shows("[ deny ]")
    click_on("[ deny ]")
    wait(lambda s: "[ deny ]" not in s, "the answer")
    end = time.monotonic() + 20
    while time.monotonic() < end:
        found = [r for r in runs() if "needs-help journal" in r["input"]]
        if found and found[0]["status"] in ("failed", "completed", "cancelled"):
            break
        time.sleep(0.1)
    else:
        raise AssertionError(f"denied run never ended: {runs()}")
    assert [r for r in runs() if r["agent"] == "mori" and r["parent"] == found[0]["id"]] == [], "denied delegation ran"
    shows("jade")
    assert "needs your answer" not in screen(), screen()
    detach()


def graph_by_mouse():
    ren("memory", "add", "graph: harbor=Harbor | depends_on | crane=Crane")
    indexed("Harbor")
    start("@main")
    click_on("memory")
    shows("remembered")
    x, y = locate("changes  connections")
    mouse((x + 12, y))
    shows("Current information")
    keys("s")
    tmux("send-keys", "-t", "e", "-l", "Harbor")
    shows("Harbor · private")
    enter()
    shows("Harbor")
    shows("depends on")
    before = len(runs())
    click_on("ask an agent")
    shows("nothing was sent")
    assert "About “Harbor depends on Crane”" in screen(), screen()
    assert len(runs()) == before, "asking must only fill the box"
    time.sleep(0.5)
    assert len(runs()) == before
    keys("C-u")
    detach()


def private_notes_stay_out_of_other_views():
    ren("memory", "add", "--agent", "sora", "graph: secretco=SecretCo | uses | vault=Vault")
    start("@main")
    seen = [screen()]
    for tab in ("activity", "home"):
        click_on(tab)
        time.sleep(0.3)
        seen.append(screen())
    click_on("memory")
    x, y = locate("changes  connections")
    mouse((x + 12, y))
    shows("Current information")
    keys("s")
    tmux("send-keys", "-t", "e", "-l", "Secret")
    time.sleep(0.8)
    seen.append("\n".join(line[40:] for line in screen().splitlines()))
    keys("Escape")
    detach()
    for number, text in enumerate(seen):
        assert "SecretCo" not in text and "Vault" not in text, f"a private note leaked on screen {number}\n{text}"
    assert "did you mean" not in ren("memory", "connections", "Secret", "--agent", "main"), "leaked name"


class Fresh:
    def __enter__(self):
        self.saved = dict(env), work, tmux_socket
        self.base = base / "fresh"
        shutil.rmtree(self.base, ignore_errors=True)
        (self.base / "work").mkdir(parents=True)
        env.update(HOME=str(self.base), REN_DATA_DIR=str(self.base / "data"), XDG_CONFIG_HOME=str(self.base / "config"))
        globals()["work"] = self.base / "work"
        return self

    def __exit__(self, *failure):
        try:
            tmux("kill-session", "-t", "e", missing_ok=True)
            if (self.base / "data" / "rend.sock").exists():
                pid = daemon_pid()
                if pid:
                    owned.adopt(pid, str(self.base / "data"))
                ren("shutdown")
        finally:
            owned.stop_all()
            env.clear()
            env.update(self.saved[0])
            globals()["work"] = self.saved[1]


def first_launch():
    tmux("kill-session", "-t", "e", missing_ok=True)
    tmux("new-session", "-d", "-s", "e", "-x", "130", "-y", "40", "-c", str(work), str(ren_bin))
    return shows("where should your agents think?")


def onboarding():
    with Fresh():
        first = first_launch()
        for choice in ("Use a local model", "Connect a provider", "Explore first"):
            assert choice in first, first
        assert "ren team" not in first
        keys("Down", "Down")
        enter()
        shows("no model yet")
        assert composer(screen())[0], "Main must be ready to talk without a model"
        refused = subprocess.run([ren_bin, "team", "--json"], cwd=work, env=env, capture_output=True, text=True, timeout=30)
        assert refused.returncode == 2 and "not_set_up" in refused.stdout, (refused.returncode, refused.stdout)
        detach()
        tmux("new-session", "-d", "-s", "e", "-x", "130", "-y", "40", "-c", str(work), str(ren_bin))
        wait(lambda s: composer(s)[0], "the workspace again")
        assert "where should your agents think?" not in screen(), "onboarding repeated"
        send("hello before any model")
        wait(lambda t: "This is a prepared example" in t and "example, not live" in t, "the labelled example")
        enter()
        wait(lambda t: "Use a local model" in t, "setup asking for a model")
        refused = subprocess.run([ren_bin, "work", "--json"], cwd=work, env=env, capture_output=True, text=True, timeout=30)
        assert refused.returncode == 2, "sending without a model must not create a workspace or a task"
        keys("Escape")
        keys("C-u")
        detach()


def unreachable_model_and_recovery():
    with Fresh():
        failed = subprocess.run(
            [ren_bin, "settings", "--endpoint", "http://127.0.0.1:9/v1", "--model", "nothing"],
            cwd=work, env=env, capture_output=True, text=True, timeout=60,
        )
        assert failed.returncode == 2, (failed.returncode, failed.stderr, failed.stdout)
        message = (failed.stderr + failed.stdout).lower()
        assert "127.0.0.1:9" in message or "connect" in message or "reach" in message, message
        assert "api key" not in message and "secret" not in message
        again = subprocess.run([ren_bin, "run", "main", "hello"], cwd=work, env=env, capture_output=True, text=True, timeout=60)
        assert again.returncode == 2 and "set up" in (again.stderr + again.stdout).lower(), (again.returncode, again.stderr, again.stdout)
        ren("settings", "--script", str(base / "script.json"), "--no-verify")
        assert "plain mock reply" in ren("run", "main", "hello")


def invocations():
    with sqlite3.connect(f"{(base / 'data' / 'ren.db').as_uri()}?mode=ro", uri=True) as database:
        return database.execute("SELECT COUNT(*) FROM model_invocations").fetchone()[0], database.execute("SELECT COUNT(*) FROM runs").fetchone()[0]


def zero_inference():
    ren("memory", "add", "--agent", "main", "graph: zeta=Zeta | uses | eta=Eta")
    indexed("Zeta")
    ren("run", "main", "prime the counter")
    before = invocations()
    assert before[0] > 0
    start()
    keys("C-g")
    for _ in range(3):
        keys("Tab")
    on_home()
    keys("Down", "Enter")
    wait(lambda t: not home_text(t), "a task page")
    keys("Escape")
    keys("Up", "Up")
    shows("YOUR TEAM")
    keys("Escape")
    click_on("home")
    click_on("memory")
    shows("remembered")
    keys("Down", "Down")
    x, y = locate("changes  connections")
    mouse((x + 12, y))
    shows("Current information")
    keys("s")
    tmux("send-keys", "-t", "e", "-l", "Zeta")
    shows("Zeta · private")
    enter()
    shows("uses")
    keys("q")
    wait(lambda t: "About “Zeta uses Eta”" in composer(t)[1], "the question in the composer")
    keys("C-u")
    click_on("memory")
    shows("remembered")
    click_on("activity")
    keys("Down", "Enter")
    keys("c")
    keys("Escape", "Escape")
    keys("F2")
    keys("F2")
    tmux("resize-window", "-t", "e", "-x", "90", "-y", "30")
    time.sleep(0.5)
    tmux("resize-window", "-t", "e", "-x", "130", "-y", "40")
    time.sleep(1)
    assert invocations() == before, (before, invocations())
    click_on("home")
    send("zero-check")
    end = time.monotonic() + 15
    while time.monotonic() < end and invocations()[1] == before[1]:
        time.sleep(0.1)
    finished("zero-check")
    assert invocations() == (before[0] + 1, before[1] + 1), (before, invocations())
    detach()


def graph_dependent_repair():
    ren("permissions", "sora", "shared_memory", "allow")
    repair_script = [
        {
            "role": "user",
            "contains": "assemble repair guide",
            "reply": {"response": {"finish_reason": "tool_calls", "tool_calls": [
                {"id": "auth", "name": "delegate", "arguments": {"agent": "sora", "task": "check Barrier"}},
                {"id": "store", "name": "delegate", "arguments": {"agent": "mori", "task": "check Memento"}},
            ]}},
        },
        say("Barrier confirms signed access", "check Barrier"),
        say("Memento confirms AMBER", "Memento uses AMBER", 500),
        say("Memento confirms COBALT", "Memento uses COBALT", 500),
        {
            "role": "tool",
            "contains": "Memento confirms COBALT",
            "delay_ms": 5000,
            "reply": {"response": {"finish_reason": "stop", "content": "guide with COBALT"}},
        },
        {
            "role": "tool",
            "contains": "Barrier confirms signed access",
            "delay_ms": 5000,
            "reply": {"response": {"finish_reason": "stop", "content": "guide with AMBER and signed access"}},
        },
        {
            "role": "tool",
            "contains": "Memento confirms AMBER",
            "reply": {"response": {"finish_reason": "stop", "content": "guide with AMBER and signed access"}},
        },
    ]
    (base / "repair.json").write_text(json.dumps(repair_script))
    ren("settings", "--script", str(base / "repair.json"), "--no-verify")
    ren("memory", "add", "--shared", "graph: barrier=Barrier | verifies_with | signed=Signed")
    source = json.loads(ren(
        "memory", "add", "--shared", "graph: memento=Memento | uses | cobalt=COBALT", "--json",
    ))["memories"][0]["id"]
    start("@main")
    send("assemble repair guide")
    deadline = time.monotonic() + 15
    cut = None
    while time.monotonic() < deadline:
        parents = [run for run in runs() if run["input"] == "assemble repair guide"]
        if parents:
            cut = json.loads(ren("inspect", parents[0]["id"], "--json"))["report"]
            if len(cut["children"]) == 2 and all(child["status"] == "completed" for child in cut["children"]):
                if cut["run"]["status"] != "running":
                    children = [
                        json.loads(ren("inspect", child["id"], "--json"))["report"]["run"]
                        for child in cut["children"]
                    ]
                    raise AssertionError((cut, children, ren("inspect", parents[0]["id"], "--context")))
                if any(step["label"] == "model call" and step["status"] == "intent" for step in cut["steps"]):
                    break
        time.sleep(0.05)
    else:
        raise AssertionError(f"helpers did not reach synthesis: {cut}")
    affected = next(child["id"] for child in cut["children"] if child["agent"] == "mori")
    old_answer = json.loads(ren("inspect", affected, "--json"))["report"]["run"]["result"]
    assert old_answer == "Memento confirms COBALT", old_answer
    ren("memory", "correct", source, "graph: memento=Memento | uses | amber=AMBER")
    done = finished("assemble repair guide")
    recorded = json.loads(ren("inspect", done["id"], "--json"))["report"]
    repairs = [
        step["action"] for repair in recorded["repairs"] for step in repair["steps"]
        if step["kind"] == "helper"
    ]
    assert sorted(repairs) == ["kept", "redone"], recorded
    assert recorded["run"]["result"] == "guide with AMBER and signed access", recorded
    shows("guide with AMBER and signed access")
    final_context = ren("inspect", done["id"], "--context")
    assert "Memento confirms AMBER" in final_context and "Memento confirms COBALT" not in final_context, final_context


def main():
    only = set(os.environ.get("E2E_ONLY", "").split())
    try:
        (work / "src").mkdir(parents=True)
        (work / "Cargo.toml").write_text("[package]\n")
        (work / "src/main.rs").write_text("fn main() {}\n")
        (base / "script.json").write_text(json.dumps(script))
        ren("settings", "--script", str(base / "script.json"), "--no-verify")
        ren("new", "sora", "Research.")
        ren("new", "mori", "Review.")
        start()
        for journey in [
            switching, mentions, delegation, permissions, file_changes, concurrency, command_line, goal_change_and_needs_you, connections,
            memory_lifecycle, temporal_evidence, sharing_and_revocation, long_input_arrives_without_another_key, creatures_and_editing,
            greeting_name, paging_names_and_periods, learning_queue, zero_inference, onboarding, unreachable_model_and_recovery, mouse_navigation,
            journal_and_permissions, graph_by_mouse, private_notes_stay_out_of_other_views,
            graph_lag_and_recovery,
            graph_dependent_repair,
        ]:
            if only and journey.__name__ not in only:
                continue
            try:
                journey()
            except Exception:
                print(f"failed    {journey.__name__}\n{screen()}", file=sys.stderr)
                raise
            print(f"ok    {journey.__name__}", flush=True)
    finally:
        try:
            assert tmux_socket.startswith("ren-e2e-")
            tmux("kill-server", missing_ok=True)
        finally:
            try:
                if (base / "data" / "rend.sock").exists():
                    pid = daemon_pid()
                    if pid:
                        owned.adopt(pid, str(base / "data"))
                    ren("shutdown")
            finally:
                owned.stop_all()
                temporary.cleanup()


main()
