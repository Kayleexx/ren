#!/usr/bin/env python3
import json, os, re, shutil, subprocess, sys, tempfile, time
from pathlib import Path

root = Path(__file__).resolve().parent.parent
bin_dir = Path(sys.argv[1] if len(sys.argv) > 1 else root / "target/release").resolve()
ren_bin = bin_dir / "ren"
base = Path(tempfile.mkdtemp(prefix="ren-e2e-"))
work = base / "work"
socket = f"ren-e2e-{os.getpid()}"
env = {
    "PATH": os.environ["PATH"],
    "HOME": str(base),
    "REN_DATA_DIR": str(base / "data"),
    "REN_REDUCED_MOTION": "1",
    "TERM": "xterm-256color",
    "LANG": "C.UTF-8",
}


def say(text, contains, delay=0):
    return {
        "role": "user",
        "contains": contains,
        "delay_ms": delay,
        "reply": {"response": {"finish_reason": "stop", "content": text}},
    }


script = [
    {"role": "tool", "reply": {"response": {"finish_reason": "stop", "content": "wrapped up after help"}}},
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


def ren(*arguments):
    done = subprocess.run([ren_bin, *arguments], cwd=work, env=env, capture_output=True, text=True, timeout=30)
    if done.returncode != 0:
        raise AssertionError(f"ren {arguments}: {done.returncode} {done.stderr}")
    return done.stdout


def tmux(*arguments):
    return subprocess.run(["tmux", "-L", socket, *arguments], env=env, capture_output=True, text=True).stdout


def screen():
    return tmux("capture-pane", "-t", "e", "-p")


def wait(condition, what, timeout=15):
    end = time.time() + timeout
    while time.time() < end:
        if condition(screen()):
            return screen()
        time.sleep(0.05)
    raise AssertionError(f"timed out waiting for {what}\n{screen()}")


def shows(text):
    return wait(lambda s: text in s, repr(text))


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
    command = " ".join([str(ren_bin), *arguments])
    tmux("new-session", "-d", "-s", "e", "-x", size[0], "-y", size[1], "-c", str(work), command)
    wait(lambda s: composer(s)[0], "the workspace")


def detach():
    keys("C-d")
    wait(lambda s: not composer(s)[0], "detach")
    time.sleep(0.2)


def runs():
    return json.loads(ren("work", "--json"))["runs"]


def run_of(text):
    return next(r for r in runs() if text in r["input"])


def finished(text, status="completed"):
    end = time.time() + 20
    while time.time() < end:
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


def main():
    (work / "src").mkdir(parents=True)
    (work / "Cargo.toml").write_text("[package]\n")
    (work / "src/main.rs").write_text("fn main() {}\n")
    (base / "script.json").write_text(json.dumps(script))
    ren("settings", "--script", str(base / "script.json"), "--no-verify")
    ren("new", "sora", "Research.")
    ren("new", "mori", "Review.")
    failed = 0
    try:
        start()
        for journey in [switching, mentions, delegation, permissions, concurrency, command_line]:
            try:
                journey()
                print(f"ok    {journey.__name__}", flush=True)
            except Exception as error:
                failed += 1
                print(f"FAIL  {journey.__name__}: {error}", flush=True)
                break
    finally:
        tmux("kill-server")
        subprocess.run([ren_bin, "shutdown"], cwd=work, env=env, capture_output=True)
        shutil.rmtree(base, ignore_errors=True)
    sys.exit(1 if failed else 0)


main()
