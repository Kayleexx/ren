#!/usr/bin/env python3
import argparse
import concurrent.futures
import json
import os
import pathlib
import random
import re
import signal
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from continuity import CODES, Lab, call
from owned import Owned

OWN, HELPERS = 8, {"sora": 8, "kai": 9}
TOTAL = OWN + len(HELPERS)


def tool(name, **arguments):
    return call((name, arguments))


def settle(index, contains=None):
    update = {"id": f"r{index}", "state": "done", "evidence": [f"value: {CODES[index]}"], "note": f"value: {CODES[index]}"}
    if contains:
        update["check"] = {"path": f"req{index}.txt", "contains": contains}
    return update


def text(messages):
    return "\n".join(str(m.get("content") or "") + json.dumps(m.get("tool_calls") or "") for m in messages)


def helper(messages):
    index = int(re.search(r"look into req(\d+)\.txt", text(messages)).group(1))
    if f"value: {CODES[index]}" in text(messages):
        return {"role": "assistant", "content": f"req{index}.txt says value: {CODES[index]}"}
    return tool("read_file", path=f"req{index}.txt")


def coordinator(messages):
    everything, status = text(messages[1:]), messages[-1]["content"]
    if "No requirements recorded" in status:
        return tool("progress", updates=[{"id": f"r{k}", "state": "pending", "text": f"the word in req{k}.txt"} for k in range(TOTAL)])
    pending = [int(k) for k in re.findall(r"- r(\d+) \[pending", status)]
    if not pending:
        return {"role": "assistant", "content": "ALL " + " ".join(CODES[:TOTAL])}
    for name, index in HELPERS.items():
        if index in pending and f"look into req{index}.txt" not in everything:
            return tool("delegate", agent=name, task=f"look into req{index}.txt and report its value")
    known = [k for k in pending if f"value: {CODES[k]}" in everything]
    if 1 in known and "did not pass" not in status and "contains \\\"WRONG" not in everything:
        return tool("progress", updates=[settle(1, "WRONG")])
    unread = [k for k in pending if k < OWN and k not in known]
    if known and (len(known) >= 3 or not unread):
        return tool("progress", updates=[settle(k, f"value: {CODES[k]}") for k in known])
    if unread:
        return tool("read_file", path=f"req{unread[0]}.txt")
    return {"role": "assistant", "content": "waiting for reports"}


class World:
    def __init__(self, kill_at=None, late=False, seed=0, faults=True):
        self.lock, self.count, self.used = threading.Lock(), 0, 0
        self.kill_at, self.late, self.faults = kill_at, late, faults
        self.random, self.fire = random.Random(seed), threading.Event()
        world = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *arguments):
                pass

            def do_POST(self):
                body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                try:
                    world.answer(self, body["messages"])
                except OSError:
                    pass

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def answer(self, http, messages):
        with self.lock:
            self.count += 1
            number = self.count
        if number == self.kill_at and not self.late:
            self.fire.set()
            time.sleep(1)
            raise OSError
        if self.faults and number in (4, 5, 13):
            http.send_response(429)
            http.send_header("Retry-After", "1")
            http.send_header("Content-Length", "0")
            http.end_headers()
        else:
            main = messages[0]["content"].startswith("You are @main,")
            message = coordinator(messages) if main else helper(messages)
            usage = {"prompt_tokens": len(json.dumps(messages)) // 4, "completion_tokens": 50}
            with self.lock:
                self.used += sum(usage.values())
            if self.faults and number == 11:
                raise OSError
            reply = json.dumps({"model": "scripted", "choices": [{"message": message, "finish_reason": "tool_calls" if message.get("tool_calls") else "stop"}], "usage": usage}).encode()
            http.send_response(200)
            http.send_header("Content-Type", "application/json")
            http.send_header("Content-Length", str(len(reply)))
            http.end_headers()
            http.wfile.write(reply[: len(reply) // 2] if self.faults and number == 9 else reply)
            http.wfile.flush()
            if self.faults and number == 9:
                http.close_connection = True
        if number == self.kill_at:
            time.sleep(self.random.uniform(0, 0.012))
            self.fire.set()


def trial(bindir, owned, base, kill_at=None, late=False, seed=0, kills=1, faults=True):
    world = World(kill_at, late, seed, faults)
    lab = Lab(bindir, owned, base, ["--model", "scripted", "--endpoint", f"http://127.0.0.1:{world.server.server_port}/v1", "--context-tokens", "32768", "--max-output-tokens", "1024", "--no-verify", "--no-stream"])
    for name in HELPERS:
        lab.ren("new", name, "helps")
    lab.ren("permissions", "main", "delegate", "allow")
    run = lab.ren("run", "main", "--goal", "--budget", "standard", "--detach", "--", "find every word").strip()
    recovery = None
    try:
        for _ in range(kills if kill_at else 0):
            if not world.fire.wait(20):
                break
            owned.stop(lab.daemon.pid, number=signal.SIGKILL)
            world.fire.clear()
            world.kill_at = world.count + 2
            before, began = world.count, time.monotonic()
            lab.start()
            while world.count == before and time.monotonic() - began < 3:
                time.sleep(0.005)
            if world.count > before:
                recovery = round(time.monotonic() - began, 3)
        world.kill_at = None
        report = lab.wait(run, 60)
        lab.ren("objective", run, "show")
        problems, objective = [], report["objective"]
        check = lambda fine, what: fine or problems.append(what)
        check(report["run"]["status"] == "completed" and all(code in (report["run"]["result"] or "") for code in CODES[:TOTAL]), f"ended {report['run']['status']} {objective.get('stop')} {objective.get('stop_detail')} {report['run']['error']}")
        check(all(r["state"] == "done" and r["support"] in ("checked", "current") for r in objective["requirements"]) and len(objective["requirements"]) == TOTAL, f"requirements {[(r['id'], r['state'], r.get('support')) for r in objective['requirements']]}")
        check(len(objective["helpers"]) == len(HELPERS), f"{len(objective['helpers'])} helpers")
        reads = dict(lab.rows("SELECT arguments_json, count(*) FROM tool_operations WHERE tool = 'read_file' AND status = 'succeeded' GROUP BY 1"))
        check(len(reads) == TOTAL and set(reads.values()) == {1}, f"reads {reads}")
        left = lab.rows("SELECT (SELECT count(*) FROM model_invocations WHERE status = 'intent'), (SELECT count(*) FROM tool_operations WHERE status = 'intent'), (SELECT count(*) FROM attempts WHERE status = 'running'), (SELECT count(*) FROM tasks WHERE lease_until IS NOT NULL AND status = 'running')")[0]
        check(left == (0, 0, 0, 0), f"left open {left}")
        wrong = lab.rows("SELECT count(*) FROM model_invocations WHERE status = 'completed' AND reserved != json_extract(response_json, '$.usage.input_tokens') + json_extract(response_json, '$.usage.output_tokens')")[0][0]
        check(wrong == 0, f"{wrong} replies charged differently from their reported usage")
        spent, stored = objective["spent"]["tokens"], lab.rows("SELECT sum(reserved) FROM model_invocations")[0][0]
        check(spent == stored and spent >= world.used, f"spent {spent}, stored {stored}, the server counted {world.used}")
        return {"kill_at": kill_at, "late": late, "ok": not problems, "problems": problems, "requests": world.count, "recovery_s": recovery, "tokens": spent, "server_tokens": world.used, "uncertain": objective["spent"]["uncertain_tokens"], "recoveries": report["recoveries"]}
    finally:
        owned.stop(lab.daemon.pid)
        world.server.shutdown()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("bindir", type=pathlib.Path)
    parser.add_argument("--workers", type=int, default=6)
    parser.add_argument("--rounds", type=int, default=1)
    options = parser.parse_args()
    owned, bindir = Owned(), options.bindir.resolve()
    with tempfile.TemporaryDirectory(prefix="ren-chaos-") as temporary:
        base = pathlib.Path(temporary)
        try:
            plain = trial(bindir, owned, base / "plain", faults=False)
            faulty = trial(bindir, owned, base / "faulty")
            print(json.dumps(plain), json.dumps(faulty), sep="\n", flush=True)
            jobs = [(at, late, seed, 1) for seed in range(options.rounds) for at in range(1, faulty["requests"] + 1) for late in (False, True)] + [(3, True, seed, 9) for seed in range(options.rounds)]
            with concurrent.futures.ThreadPoolExecutor(options.workers) as pool:
                results = list(pool.map(lambda job: trial(bindir, owned, base / "-".join(map(str, job)), *job), jobs))
        finally:
            owned.stop_all()
    for result in results:
        if not result["ok"]:
            print(json.dumps(result))
    times = sorted(r["recovery_s"] for r in results if r["recovery_s"] is not None)
    print(json.dumps({"kills": len(results), "failed": sum(not r["ok"] for r in results), "recovery_s": {"median": times[len(times) // 2], "max": times[-1]}, "extra_requests_max": max(r["requests"] for r in results) - faulty["requests"]}))
    sys.exit(any(not r["ok"] for r in results + [plain, faulty]))


if __name__ == "__main__":
    main()
