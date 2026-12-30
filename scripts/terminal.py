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
    {"role": "tool", "contains": "noted", "reply": use("edit_file", {"path": "paint.txt", "old": "heliotrope", "new": "indigo"})},
    {"role": "tool", "contains": "heliotrope", "reply": use("note_decision", {"choices": [
        {"choice": "indigo, not violet", "why": "no shade was given", "unclear": True, "files": ["paint.txt"]}]})},
    {"role": "tool", "contains": "vermilion", "reply": use("edit_file", {"path": "paint.txt", "old": "vermilion", "new": "indigo"})},
    {"role": "user", "contains": "repaint", "reply": use("read_file", {"path": "paint.txt"})},
    {"role": "user", "contains": "while-blocked", "reply": {"response": {"finish_reason": "stop", "content": "answered meanwhile"}}},
    {"role": "user", "contains": "zero-check", "reply": {"response": {"finish_reason": "stop", "content": "plain mock reply"}}},
    {
        "role": "user",
        "contains": "ship-the-docs",
        "times": 1,
        "reply": {"response": {"finish_reason": "tool_calls", "tool_calls": [{"id": "g1", "name": "progress", "arguments": {"updates": [
            {"id": "r1", "text": "check the readme", "state": "pending"},
            {"id": "r2", "text": "check the changelog", "state": "pending"},
        ]}}]}},
    },
    {"role": "tool", "reply": {"response": {"finish_reason": "stop", "content": "wrapped up after help"}}},
    say("wrapped up", "ship-the-docs", 3000),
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


def damaged_database():
    with Fresh() as fresh:
        ren("settings", "--script", str(base / "script.json"), "--no-verify")
        ren("run", "main", "alpha-question")
        ren("shutdown")
        saved = fresh.base / "data" / "ren.db"
        database = sqlite3.connect(saved)
        copy = saved.with_name(f"backup-{int(time.time())}.db")
        database.execute("VACUUM INTO ?", (str(copy),))
        database.execute("PRAGMA wal_checkpoint(TRUNCATE)")
        database.close()
        copy.chmod(0o600)
        ren("run", "main", "beta-question")
        ren("shutdown")
        sqlite3.connect(saved).execute("PRAGMA wal_checkpoint(TRUNCATE)")
        with saved.open("r+b") as file:
            for page in range(1, saved.stat().st_size // 4096):
                file.seek(page * 4096)
                file.write(b"\xa5" * 512)
        broken = saved.read_bytes()
        refused = subprocess.run([ren_bin, "work"], cwd=work, env=env, capture_output=True, text=True, timeout=30)
        assert refused.returncode == 1 and "bring back the copy from" in refused.stderr, (refused.returncode, refused.stderr)
        for answer, text in (("n", "Nothing was changed."), ("y", "alpha-question")):
            tmux("kill-session", "-t", "e", missing_ok=True)
            tmux("new-session", "-d", "-s", "e", "-x", "130", "-y", "40", "-c", str(work), "sh")
            keys(str(ren_bin), "Enter")
            shows("Bring that copy back? [y/N]")
            keys(answer, "Enter")
            shows(text)
            if answer == "n":
                assert saved.read_bytes() == broken, "saying no changed the damaged file"
        assert "beta-question" not in screen()
        detach()
        kept = list(saved.parent.glob("damaged-*.db"))
        assert len(kept) == 1 and kept[0].read_bytes() == broken, kept
