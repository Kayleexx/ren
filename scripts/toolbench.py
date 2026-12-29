#!/usr/bin/env python3
import argparse
import json
import pathlib
import signal
import sqlite3
import statistics
import subprocess
import tempfile
import time

from owned import Owned


TURNS, PER_TURN = 25, 8


def chain(work):
    rules = []
    for index in range(TURNS * PER_TURN):
        (work / f"f{index}.txt").write_text(f"evidence {index} " + "x" * 200 + f" end-{index}.\n")

    def turn(number):
        calls = [
            {"id": f"c{index}", "name": "read_file", "arguments": {"path": f"f{index}.txt"}}
            for index in range(number * PER_TURN, (number + 1) * PER_TURN)
        ]
        return {"response": {"finish_reason": "tool_calls", "tool_calls": calls}}

    rules.append({"role": "user", "contains": "go", "reply": turn(0)})
    for number in range(1, TURNS):
        rules.append({"role": "tool", "contains": f"end-{number * PER_TURN - 1}.", "reply": turn(number)})
    rules.append({"role": "tool", "reply": {"response": {"finish_reason": "stop", "content": "done"}}})
    return rules


class Daemon:
    def __init__(self, owned, bindir, base, calls, delay=0):
        self.owned, self.bindir = owned, bindir
        self.work, self.data = base / "work", base / "data"
        self.work.mkdir(parents=True)
        requested = []
        for index in range(calls):
            (self.work / f"f{index}.txt").write_text("a line of evidence\n" * 100)
            requested.append({"id": f"c{index}", "name": "read_file", "arguments": {"path": f"f{index}.txt"}})
        self.script = base / "script.json"
        self.script.write_text(
            json.dumps(
                [
                    {"role": "user", "contains": "go", "reply": {"response": {"finish_reason": "tool_calls", "tool_calls": requested}}},
                    {"role": "tool", "delay_ms": delay, "reply": {"response": {"finish_reason": "stop", "content": "done"}}},
                ]
            )
        )
        self.environment = {
            "PATH": "/usr/bin:/bin",
            "HOME": str(base),
            "REN_DATA_DIR": str(self.data),
            "XDG_CONFIG_HOME": str(base / "config"),
        }
        self.log = (base / "rend.log").open("a")
        self.start()
        self.ren("settings", "--script", str(self.script), "--no-verify")

    def start(self):
        child = self.owned.spawn(
            str(self.bindir / "rend"), "--data-dir", str(self.data), env=self.environment, stdout=self.log, stderr=self.log
        )
        self.pid = child.pid
        deadline = time.monotonic() + 30
        while True:
            if subprocess.run([str(self.bindir / "ren"), "work"], cwd=self.work, env=self.environment, capture_output=True).returncode in (0, 2):
                return
            if time.monotonic() > deadline or child.poll() is not None:
                raise SystemExit("rend did not start")
            time.sleep(0.05)

    def ren(self, *arguments):
        done = subprocess.run(
            [str(self.bindir / "ren"), *arguments], cwd=self.work, env=self.environment, capture_output=True, text=True, timeout=600
        )
        if done.returncode != 0:
            raise SystemExit(f"ren {arguments[0]}: {done.stderr.strip()}")
        return done.stdout

    def rows(self, query):
        database = sqlite3.connect(f"file:{self.data / 'ren.db'}?mode=ro", uri=True, timeout=30)
        found = database.execute(query).fetchall()
        database.close()
        return found

    def wait(self, runs):
        deadline = time.monotonic() + 600
        while True:
            states = dict(self.rows("SELECT status, count(*) FROM runs GROUP BY status"))
            if sum(states.get(name, 0) for name in ("completed", "failed")) >= runs:
                if states.get("failed"):
                    raise SystemExit(f"runs failed: {states}")
                return
            if time.monotonic() > deadline:
                raise SystemExit(f"never finished: {states}")
            time.sleep(0.02)

    def status(self, field):
        for line in pathlib.Path(f"/proc/{self.pid}/status").read_text().splitlines():
            if line.startswith(field):
                return line.split()[1]

    def stop(self):
        self.owned.stop(self.pid)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("bindir", type=pathlib.Path)
    parser.add_argument("--calls", type=int, nargs="*", default=[1, 8, 16])
    parser.add_argument("--operations", type=int, nargs="*", default=[1600, 9600])
    parser.add_argument("--long", type=int, nargs="*", default=[1, 4, 16], help="agents each doing 200 results over 25 turns")
    parser.add_argument("--history", type=int, default=5, help="rounds of 200 runs on one growing database")
    options = parser.parse_args()
    bindir = options.bindir.resolve()
    owned = Owned()
    disk = pathlib.Path(__file__).resolve().parent.parent / "target"
    with tempfile.TemporaryDirectory(prefix="ren-toolbench-", dir=disk) as temporary:
        base = pathlib.Path(temporary)
        for calls in options.calls:
            daemon = Daemon(owned, bindir, base / f"single{calls}", calls)
            times = []
            for number in range(15):
                start = time.monotonic()
                daemon.ren("run", "main", "--", "go")
                times.append((time.monotonic() - start) * 1000)
                daemon.ren("new", f"a{number}", "Reads files.")
            times.sort()
            print(f"{calls:>2} calls a turn: median {statistics.median(times):.1f} ms, slowest {times[-1]:.1f} ms")
            daemon.stop()
        for agents in options.long:
            daemon = Daemon(owned, bindir, base / f"long{agents}", 1)
            daemon.script.write_text(json.dumps(chain(daemon.work)))
            for number in range(agents):
                daemon.ren("new", f"a{number}", "Reads files.")
            start = time.monotonic()
            for number in range(agents):
                daemon.ren("run", f"a{number}", "go", "--detach")
            waited = []
            while True:
                asked = time.monotonic()
                daemon.ren("work")
                waited.append((time.monotonic() - asked) * 1000)
                ended = daemon.rows("SELECT count(*) FROM runs WHERE status IN ('completed', 'failed')")[0][0]
                if ended >= agents:
                    break
                if time.monotonic() - start > 900:
                    raise SystemExit("never finished")
                time.sleep(0.1)
            elapsed = time.monotonic() - start
            done = daemon.rows("SELECT count(*) FROM tool_operations WHERE status = 'succeeded'")[0][0]
            waited.sort()
            print(
                f"long: {agents} agents, {done} results in {elapsed:.2f} s ({done / elapsed:.0f}/s); "
                f"`ren work` while busy median {statistics.median(waited):.1f} ms, p95 {waited[len(waited) * 95 // 100]:.1f} ms"
            )
            daemon.stop()
        for operations in options.operations:
            calls = 8
            daemon = Daemon(owned, bindir, base / f"many{operations}", calls)
            agents = 100
            for number in range(agents):
                daemon.ren("new", f"a{number}", "Reads files.")
            runs = operations // calls
            start = time.monotonic()
            for number in range(runs):
                daemon.ren("run", f"a{number % agents}", "go", "--detach")
            daemon.wait(runs)
            elapsed = time.monotonic() - start
            done = daemon.rows("SELECT count(*) FROM tool_operations WHERE status = 'succeeded'")[0][0]
            size = sum(path.stat().st_size for path in daemon.data.glob("ren.db*"))
            print(
                f"{done} operations, {agents} agents: {elapsed:.2f} s, rss {daemon.status('VmHWM')} KiB peak, "
                f"threads {daemon.status('Threads')}, database {size // 1024} KiB"
            )
            daemon.stop()
        if options.history:
            daemon = Daemon(owned, bindir, base / "history", 8)
            for number in range(100):
                daemon.ren("new", f"a{number}", "Reads files.")
            for round_ in range(options.history):
                start = time.monotonic()
                for number in range(200):
                    daemon.ren("run", f"a{number % 100}", "go", "--detach")
                daemon.wait(200 * (round_ + 1))
                print(f"200 runs after {200 * round_} earlier ones: {time.monotonic() - start:.2f} s")
            daemon.stop()
        daemon = Daemon(owned, bindir, base / "recovery", 8, delay=1500)
        for number in range(20):
            daemon.ren("new", f"a{number}", "Reads files.")
            daemon.ren("run", f"a{number}", "go", "--detach")
        deadline = time.monotonic() + 60
        while not daemon.rows("SELECT 1 FROM tool_operations WHERE status = 'succeeded'"):
            if time.monotonic() > deadline:
                raise SystemExit("no result was recorded")
        time.sleep(0.3)
        owned.stop(daemon.pid, number=signal.SIGKILL)
        before = daemon.rows("SELECT count(*) FROM tool_operations WHERE status = 'succeeded'")[0][0]
        start = time.monotonic()
        daemon.start()
        daemon.wait(20)
        elapsed = time.monotonic() - start
        total = daemon.rows("SELECT count(*) FROM tool_operations")[0][0]
        requests = dict(daemon.rows("SELECT status, count(*) FROM model_invocations GROUP BY status"))
        print(f"killed with {before} of 160 results recorded; all 20 runs done {elapsed:.2f} s after restart; {total} operations recorded; model requests {requests}")
        daemon.stop()
        owned.stop_all()


if __name__ == "__main__":
    main()
