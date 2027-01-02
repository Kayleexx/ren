#!/usr/bin/env python3
import argparse
import hashlib
import json
import os
import re
import shutil
import socket
import statistics
import subprocess
import sys
import tempfile
import time
import uuid
from pathlib import Path

REPO = Path(__file__).resolve().parents[1]
ENVELOPE = (REPO / "crates/protocol/src/envelope.rs").read_text()
PROTOCOL = int(re.search(r"PROTOCOL_VERSION: u32 = (\d+)", ENVELOPE)[1])
SHARED = [
    "crates/core/src/scheduler.rs", "crates/core/src/scheduler", "crates/core/src/context.rs",
    "crates/core/src/context", "crates/core/src/storage", "crates/core/src/model",
    "crates/core/src/harness.rs", "crates/core/src/harness", "crates/core/src/gate.rs",
    "crates/protocol",
]
CHECKING = ["crates/core/src/check.rs", "crates/core/src/check", "crates/core/src/receipt.rs",
            "crates/core/src/receipt"]
DRAFTS = ["crates/core/src/agent/drafts.rs", "crates/core/src/tool"]
UNREACHABLE = ("busy or rate limited", "cannot connect", "no reply from the model", "budget",
               "model server", "not allowed to use this model")

TEST = "import unittest\n\nimport {module}\n\n\nclass T(unittest.TestCase):\n{cases}"


def case(module, **checks):
    body = "".join(
        f"    def test_{name}(self):\n        self.assertEqual({call}, {want})\n\n"
        for name, (call, want) in checks.items()
    )
    return TEST.format(module=module, cases=body.rstrip() + "\n")


LARGE = "".join(f"def f{n}(x):\n    return x + {n}\n\n\n" for n in range(900))

JOBS = {
    "edit": (CHECKING + DRAFTS, {"calc.py": "def double(x):\n    return x * 2\n"},
             "add a function triple(x) to calc.py that returns three times x, with a test",
             "import calc; assert calc.triple(4) == 12 and calc.double(4) == 8"),
    "failing-test": (CHECKING + DRAFTS, {
        "mathx.py": "def mean(values):\n    return sum(values) / (len(values) - 1)\n",
        "test_mathx.py": case("mathx", mean=("mathx.mean([2, 4])", 3))},
        "fix the failing test",
        "import mathx; assert mathx.mean([2, 4, 6]) == 4"),
    "rename": (CHECKING + DRAFTS, {
        "config.py": "def load_cfg():\n    return {'port': 80}\n",
        "app.py": "from config import load_cfg\n\n\ndef port():\n    return load_cfg()['port']\n",
        "test_app.py": case("app", port=("app.port()", 80))},
        "rename load_cfg to load_config everywhere",
        "import config, app, pathlib; assert app.port() == 80; "
        "assert not any('load_cfg' in p.read_text() for p in pathlib.Path('.').glob('*.py'))"),
    "question": ([], {"server.py": "HOST = '127.0.0.1'\nPORT = 8765\n"},
                 "which port does server.py listen on? answer with the number", None),
    "stop-continue": (DRAFTS, {"words.py": "def shout(s):\n    return s\n"},
                      "make shout in words.py return the text in capitals",
                      "import words; assert words.shout('a') == 'A'"),
    "two-agents": (DRAFTS, {"ids.py": "def pad(n):\n    return str(n).zfill(6)\n"},
                   "read ids.py and say how wide pad makes a number", None),
    "apply-undo": (DRAFTS, {"greet.py": "def hello():\n    return 'hi'\n"},
                   "change hello in greet.py to return 'hello'",
                   "import greet; assert greet.hello() == 'hello'"),
    "large-file": (CHECKING + DRAFTS, {"big.py": LARGE},
                   "in big.py make f417 return x * 2 and change nothing else",
                   "import big; assert big.f417(5) == 10 and big.f416(5) == 421"),
    "large-three": (CHECKING + DRAFTS, {"big.py": LARGE},
                    "in big.py make f17 return x * 2, f417 return x * 3 and f817 return x - 1; "
                    "change nothing else",
                    "import big; assert (big.f17(5), big.f417(5), big.f817(5)) == (10, 15, 4) "
                    "and big.f416(5) == 421"),
}
ANSWERS = {"question": "8765", "two-agents": "6"}


class RenFailed(Exception):
    pass


def depends(paths):
    listed = subprocess.run(
        ["git", "-C", str(REPO), "ls-files", "-s", "--", *SHARED, *paths],
        check=True, capture_output=True, text=True,
    ).stdout
    dirty = subprocess.run(
        ["git", "-C", str(REPO), "diff", "--", *SHARED, *paths],
        check=True, capture_output=True, text=True,
    ).stdout
    return hashlib.sha256((listed + dirty).encode()).hexdigest()[:16]


class Box:
    def __init__(self, args, files):
        self.root = Path(tempfile.mkdtemp(prefix="ren-live-"))
        self.work = self.root / "work"
        home, self.data = self.root / "home", self.root / "data"
        for folder in (self.work, home, self.data):
            folder.mkdir(mode=0o700)
        for path, content in files.items():
            (self.work / path).write_text(content)
        self.env = {"HOME": str(home), "REN_DATA_DIR": str(self.data),
                    "PATH": f"{args.binaries}:/usr/bin:/bin"}
        self.ren_path = f"{args.binaries}/ren"
        self.deadline = time.monotonic() + args.seconds
        settings = ["settings", "--endpoint", args.endpoint, "--model", args.model, "--no-verify"]
        if args.context:
            settings += ["--context-tokens", str(args.context)]
        self.ren(*settings)

    def ren(self, *arguments):
        left = max(1.0, self.deadline - time.monotonic())
        done = subprocess.run(
            [self.ren_path, *arguments], cwd=self.work, env=self.env,
            capture_output=True, text=True, timeout=left,
        )
        if done.returncode and not done.stdout.startswith("{"):
            raise RenFailed(f"{arguments[0]}: {done.stderr[-300:]}")
        return done.stdout

    def json(self, *arguments):
        return json.loads(self.ren("--json", *arguments))

    def finished(self, run):
        while (report := self.report(run))["run"]["status"] in ("queued", "running", "waiting"):
            if time.monotonic() > self.deadline:
                raise subprocess.TimeoutExpired("ren", 0)
            for asked in report["approvals"]:
                self.ren("deny", asked["operation"])
            time.sleep(1)
        return report["run"]

    def told(self, key, *arguments):
        answer = self.json(*arguments)
        if "blocked" in answer:
            return self.finished(answer["blocked"][0]["run"])
        if key not in answer:
            raise RenFailed(json.dumps(answer)[:300])
        return answer[key]

    def report(self, run):
        return self.json("inspect", run)["report"]

    def send(self, request):
        with socket.socket(socket.AF_UNIX) as stream:
            stream.settimeout(60)
            stream.connect(str(self.data / "rend.sock"))
            envelope = {"version": PROTOCOL, "request_id": str(uuid.uuid4()), "request": request}
            stream.sendall((json.dumps(envelope) + "\n").encode())
            return stream.makefile().readline()

    def peak_mb(self):
        try:
            pid = json.loads(self.send({"type": "status"}))["outcome"]["ok"]["value"]["pid"]
            status = Path(f"/proc/{pid}/status").read_text()
            return round(int(re.search(r"VmHWM:\s+(\d+)", status)[1]) / 1024)
        except (OSError, KeyError, TypeError, ValueError):
            return None

    def judged(self, check):
        return subprocess.run(
            [sys.executable, "-B", "-c", check], cwd=self.work, env=self.env,
            capture_output=True, timeout=60,
        ).returncode == 0

    def close(self, keep):
        subprocess.run([self.ren_path, "shutdown"], cwd=self.work, env=self.env,
                       capture_output=True, timeout=60)
        if not keep:
            shutil.rmtree(self.root, ignore_errors=True)


def drive(box, name, task):
    if name == "stop-continue":
        run = box.told("accepted", "run", "main", task, "--detach")
        while box.report(run)["spent"]["model_calls"] == 0:
            time.sleep(0.5)
        box.ren("stop", run)
        box.ren("continue", run)
        newest = max(box.told("runs", "work"), key=lambda one: one["created_at"])
        return box.finished(newest["id"])
    if name == "two-agents":
        box.ren("new", "sora", "Reads Python code")
        return box.told("run", "ask", "@sora", task)
    return box.told("run", "run", "main", task)


def counted(report):
    steps = [(step["label"], step["status"]) for step in report["steps"]]
    tools = [(label, status) for label, status in steps if label != "model call"]
    reads = [label for label, _ in tools if label.startswith("read_file ")]
    return {"calls": len(steps) - len(tools), "tools": len(tools),
            "failed_tools": sum(status == "failed" for _, status in tools),
            "reread": len(reads) - len(set(reads))}


def attempt(args, name):
    _, files, task, check = JOBS[name]
    box = Box(args, files)
    began = time.monotonic()
    outcome = {"outcome": "incomplete", "why": ""}
    run = {}
    try:
        run = drive(box, name, task)
        report = box.report(run["id"])
        outcome["spent"] = report["spent"]
        outcome.update(counted(report), peak_mb=box.peak_mb())
        outcome["said"] = (run.get("check") or {}).get("said", "")
        outcome["answer"] = (run.get("result") or "")[:300]
        if run["status"] == "failed":
            error = run.get("error") or ""
            unreachable = any(word in error for word in UNREACHABLE)
            outcome.update(outcome="provider failed" if unreachable else "ren failed", why=error[:200])
        elif run["status"] != "completed":
            outcome["why"] = run["status"]
        elif check is None:
            right = ANSWERS[name] in (run.get("result") or "") and not run.get("changed")
            outcome["outcome"] = "passed" if right else "model wrong"
        elif run.get("draft") != "open":
            outcome.update(outcome="model wrong", why="no change to apply")
        else:
            before = {path: (box.work / path).read_text() for path in files}
            box.ren("apply", run["id"])
            right = box.judged(check)
            outcome["outcome"] = "passed" if right else "model wrong"
            if name == "apply-undo":
                box.send({"type": "undo", "run": run["id"]})
                if any((box.work / path).read_text() != text for path, text in before.items()):
                    outcome.update(outcome="ren failed", why="undo did not restore the files")
    except subprocess.TimeoutExpired:
        outcome["why"] = f"not finished in {args.seconds} s"
    except (RenFailed, ValueError, KeyError) as error:
        outcome.update(outcome="ren failed", why=str(error)[:300])
    finally:
        outcome["seconds"] = round(time.monotonic() - began)
        keep = outcome["outcome"] != "passed"
        box.close(keep)
        if keep:
            outcome["kept"] = str(box.root)
    return outcome


def spent(path):
    if not path:
        return 0.0
    return sum(entry.get("dollars", 0.0) for entry in json.loads(Path(path).read_text()).values())


def main():
    parser = argparse.ArgumentParser(description="Run Ren's live scenarios against a real model")
    parser.add_argument("binaries", type=lambda p: str(Path(p).resolve()))
    parser.add_argument("--endpoint", required=True)
    parser.add_argument("--model", required=True)
    parser.add_argument("--results", required=True, type=Path)
    parser.add_argument("--context", type=int)
    parser.add_argument("--seconds", type=int, default=900)
    parser.add_argument("--ledger", help="spend file of the gateway, for cost")
    parser.add_argument("--only", nargs="*", default=list(JOBS))
    parser.add_argument("--force", action="store_true")
    parser.add_argument("--repeat", type=int, default=1)
    args = parser.parse_args()
    results = json.loads(args.results.read_text()) if args.results.exists() else {}
    wanted = [(name, f"{args.model}/{name}" + (f"#{n}" if args.repeat > 1 else ""))
              for name in args.only for n in range(args.repeat)]
    for name, key in wanted:
        code = depends(JOBS[name][0])
        known = results.get(key, {})
        if not args.force and known.get("outcome") == "passed" and known.get("code") == code:
            print(f"{name}: passed before, its code is unchanged")
            continue
        before = spent(args.ledger)
        for pause in (30, 60, 0):
            outcome = attempt(args, name)
            if outcome["outcome"] != "provider failed" or not pause:
                break
            time.sleep(pause)
        outcome.update(code=code, cost=round(spent(args.ledger) - before, 4))
        results[key] = outcome
        args.results.write_text(json.dumps(results, indent=1) + "\n")
        tokens = outcome.get("spent", {}).get("tokens", "?")
        print(f"{name}: {outcome['outcome']} ({outcome['seconds']} s, {tokens} tokens, "
              f"${outcome['cost']}) {outcome['why']} {outcome.get('kept', '')}", flush=True)
    for name in args.only if args.repeat > 1 else []:
        runs = [results[key] for job, key in wanted if job == name]
        middle = {what: statistics.median(found) for what, found in (
            (what, [run.get("spent", {}).get(what, run.get(what)) for run in runs])
            for what in ("seconds", "tokens", "calls", "tools", "failed_tools", "reread", "peak_mb")
        ) if all(value is not None for value in found)}
        passed = sum(run["outcome"] == "passed" for run in runs)
        print(f"{name}: {passed}/{len(runs)} passed, medians {middle}")
    bad = [key for _, key in wanted if results[key]["outcome"] != "passed"]
    print("all passed" if not bad else f"not passed: {', '.join(bad)}")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
