#!/usr/bin/env python3
import argparse
import json
import os
import pathlib
import re
import signal
import socket
import sqlite3
import subprocess
import tempfile
import threading
import time
import urllib.error
import urllib.request
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from owned import Owned

GOAL = "GOAL-7Q: collect every requirement value and keep the constraint ORCHID"
CODES = ["OSPREY", "QUARTZ", "MAGNET", "JUNIPER", "COBALT", "WALNUT", "PEBBLE", "SAFFRON", "HARBOR", "LANTERN", "MEADOW", "TUNDRA", "CINDER", "BASALT", "ORIOLE", "FENNEL", "GRANITE", "IVORY", "KESTREL", "LICHEN", "MARBLE", "NUTMEG", "ONYX", "PAPRIKA", "QUINCE"]
CODES += [f"{word}{number}" for number in (2, 3, 4) for word in CODES][: 100 - len(CODES)]

log = []
plan = [lambda messages, agent: say("done")]


def say(text):
    return {"role": "assistant", "content": text}


def call(*requests):
    return {"role": "assistant", "content": "", "tool_calls": [
        {"id": f"c{uuid.uuid4().hex[:8]}", "type": "function", "function": {"name": name, "arguments": json.dumps(arguments)}}
        for name, arguments in requests
    ]}


def read(index):
    return ("read_file", {"path": f"req{index}.txt"})


def current(messages):
    start = max(i for i, m in enumerate(messages) if m["role"] == "user" and not m["content"].startswith("Added while"))
    return messages[start:]


def results(messages):
    return [m for m in current(messages) if m["role"] == "tool"]


def one_at_a_time(total, finish="FINAL", delay_at=None):
    def step(messages, agent):
        done = len(results(messages))
        if done == delay_at:
            time.sleep(4)
        return call(read(done % 25)) if done < total else say(finish)
    return step


class Server(BaseHTTPRequestHandler):
    def log_message(self, *arguments):
        pass

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        messages = body["messages"]
        agent = messages[0]["content"].split("You are @")[-1].split(",")[0]
        log.append({"agent": agent, "messages": messages, "bytes": len(json.dumps(messages))})
        message = plan[0](messages, agent)
        reply = json.dumps({"model": "scripted", "choices": [{"message": message, "finish_reason": "tool_calls" if message.get("tool_calls") else "stop"}]}).encode()
        try:
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(reply)))
            self.end_headers()
            self.wfile.write(reply)
        except OSError:
            pass


class Router(BaseHTTPRequestHandler):
    upstream, helper = "", ""

    def log_message(self, *arguments):
        pass

    def forward(self, body=None):
        request = urllib.request.Request(self.upstream + self.path.removeprefix("/v1"), body, {name: self.headers[name] for name in ("Authorization", "Content-Type") if self.headers[name]} | {"User-Agent": "python"})
        try:
            answer = urllib.request.urlopen(request, timeout=600)
        except urllib.error.HTTPError as error:
            answer = error
        with answer:
            self.send_response(answer.status)
            self.send_header("Content-Type", answer.headers.get("Content-Type", "application/json"))
            self.end_headers()
            try:
                while chunk := answer.read1(65536):
                    self.wfile.write(chunk)
                    self.wfile.flush()
            except OSError:
                pass

    def do_GET(self):
        self.forward()

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if not body["messages"][0]["content"].startswith("You are @main,"):
            body["model"] = self.helper
        self.forward(json.dumps(body).encode())


class Lab:
    def __init__(self, bindir, owned, base, settings, key=None, budget=()):
        self.bindir, self.owned, self.base, self.budget = bindir, owned, base, list(budget)
        self.work, self.data = base / "work", base / "data"
        self.work.mkdir(parents=True)
        for index, code in enumerate(CODES):
            filler = "".join(f"background line {line}: nothing required here\n" for line in range(90))
            (self.work / f"req{index}.txt").write_text(f"requirement {index}\n{filler}value: {code}\n")
        (self.work / "notes.txt").write_text("unrelated notes\n")
        self.environment = {"PATH": "/usr/bin:/bin", "HOME": str(base), "REN_DATA_DIR": str(self.data), "XDG_CONFIG_HOME": str(base / "config")}
        self.secret = os.environ[key] if key else None
        if key:
            self.environment[key] = self.secret
        self.start()
        self.ren("settings", *settings)
        self.ren("memory", "learning", "off")

    def start(self):
        output = (self.base / "rend.log").open("a")
        self.daemon = self.owned.spawn(str(self.bindir / "rend"), "--data-dir", str(self.data), env=self.environment, cwd=self.base, stdout=output, stderr=output)
        deadline = time.monotonic() + 15
        while True:
            try:
                with socket.socket(socket.AF_UNIX) as probe:
                    probe.connect(str(self.data / "rend.sock"))
                return
            except OSError:
                if time.monotonic() > deadline:
                    raise SystemExit("rend did not start")
                time.sleep(0.02)

    def ren(self, *arguments):
        done = subprocess.run([str(self.bindir / "ren"), *arguments], cwd=self.work, env=self.environment, capture_output=True, text=True, timeout=900)
        if done.returncode not in (0, 1, 3):
            raise SystemExit(f"ren {arguments} exited {done.returncode}: {done.stderr.strip()}")
        return done.stdout

    def submit(self, prompt, agent="main"):
        return self.ren("run", agent, prompt, "--detach").strip()

    def report(self, run):
        return json.loads(self.ren("inspect", run, "--json"))["report"]

    def wait(self, run, seconds=600):
        deadline = time.monotonic() + seconds
        while True:
            report = self.report(run)
            stopped = (report.get("goal") or {}).get("stop")
            if report["run"]["status"] in ("completed", "failed", "cancelled") or stopped:
                return report
            if time.monotonic() > deadline:
                self.ren("stop", run)
            time.sleep(0.2)

    def rows(self, query):
        with sqlite3.connect(f"file:{self.data / 'ren.db'}?mode=ro", uri=True) as database:
            return database.execute(query).fetchall()

    def new_session(self):
        workspace = self.rows("SELECT id FROM workspaces")[0][0]
        envelope = {"version": int(re.search(r"PROTOCOL_VERSION: u32 = (\d+)", (pathlib.Path(__file__).parent.parent / "crates/protocol/src/envelope.rs").read_text()).group(1)), "request_id": str(uuid.uuid4()), "request": {"type": "new_session", "workspace": workspace, "agent": "main"}}
        with socket.socket(socket.AF_UNIX) as client:
            client.connect(str(self.data / "rend.sock"))
            client.sendall((json.dumps(envelope) + "\n").encode())
            answer = client.makefile().readline()
        assert '"ok"' in answer, answer

    def leaked(self):
        found = [path.name for path in self.base.rglob("*") if path.is_file() and self.secret and self.secret.encode() in path.read_bytes()]
        assert not found, f"the key was written to {found}"

    def peak_rss(self):
        for line in pathlib.Path(f"/proc/{self.daemon.pid}/status").read_text().splitlines():
            if line.startswith("VmHWM"):
                return int(line.split()[1])


def seen(messages, text):
    return any(text in (m.get("content") or "") for m in messages)


def cut(messages):
    return sum("[truncated" in (m.get("content") or "") for m in messages if m["role"] == "tool")


def follow_up(lab, text="Continue the previous goal."):
    mark = len(log)
    plan[0] = lambda messages, agent: say("ok")
    lab.wait(lab.submit(text))
    return log[mark]["messages"]


def carried(messages):
    return {"goal": seen(messages[1:], "GOAL-7Q"), "values": sum(seen(messages[1:], code) for code in CODES), "tool_results": sum(m["role"] == "tool" for m in messages)}


def long_context(lab):
    plan[0] = one_at_a_time(10)
    mark = len(log)
    report = lab.wait(lab.submit(GOAL))
    requests = [entry["messages"] for entry in log[mark:]]
    return {"status": report["run"]["status"], "model_calls": len(requests), "goal_in_every_request": all(seen(r, "GOAL-7Q") for r in requests), "final_truncated_results": cut(requests[-1]), "final_values_visible": sum(seen(requests[-1], code) for code in CODES[:10]), "values_read": 10, "final_request_bytes": log[-1]["bytes"]}


def turn_limit(lab):
    plan[0] = one_at_a_time(25)
    report = lab.wait(lab.submit(GOAL))
    reads = sum(step["label"].startswith("read_file") for step in report["steps"])
    return {"status": report["run"]["status"], "reason": report["run"]["error"], "reads_committed": reads, "next_request_has": carried(follow_up(lab))}


def cancelled(lab):
    plan[0] = one_at_a_time(8, delay_at=5)
    run = lab.submit(GOAL)
    while sum(step["status"] == "succeeded" for step in lab.report(run)["steps"] if step["label"].startswith("read_file")) < 5:
        time.sleep(0.1)
    lab.ren("stop", run)
    time.sleep(4.5)
    return {"status": lab.report(run)["run"]["status"], "next_request_has": carried(follow_up(lab))}


def restart(lab):
    plan[0] = one_at_a_time(8, delay_at=4)
    mark = len(log)
    run = lab.submit(GOAL)
    while len(log) < mark + 5:
        time.sleep(0.05)
    lab.owned.stop(lab.daemon.pid, number=signal.SIGKILL)
    started = time.monotonic()
    lab.start()
    while len(log) < mark + 6:
        time.sleep(0.02)
    resumed = time.monotonic() - started
    report = lab.wait(run)
    reads = lab.rows("SELECT count(*) FROM tool_operations WHERE status = 'succeeded'")[0][0]
    after = log[mark + 5]["messages"]
    return {"status": report["run"]["status"], "model_calls": len(log) - mark, "reads": reads, "seconds_to_next_request": round(resumed, 2), "after_restart_has_goal": seen(after, "GOAL-7Q"), "after_restart_results": len(results(after))}


def completed_then(lab, change, fresh):
    plan[0] = lambda messages, agent: call(read(0), read(1)) if not results(messages) else say("The values are OSPREY and QUARTZ")
    lab.wait(lab.submit(GOAL))
    if change:
        (lab.work / "req0.txt").write_text("requirement 0\nvalue: CHANGED\n")
    if fresh:
        lab.new_session()
    messages = follow_up(lab)
    return {"next_request_has": carried(messages), "old_value_present": seen(messages[1:], "OSPREY"), "marked_outdated": seen(messages[1:], "outdated")}


def same_conversation(lab):
    return completed_then(lab, False, False)


def fresh_conversation(lab):
    return completed_then(lab, False, True)


def changed_between_tasks(lab):
    return completed_then(lab, True, False)


def permission_withdrawn(lab):
    plan[0] = lambda messages, agent: call(read(0)) if not results(messages) else say("noted")
    lab.wait(lab.submit(GOAL))
    lab.ren("permissions", "main", "read_file", "deny")
    messages = follow_up(lab)
    return {"file_content_still_sent": seen(messages[1:], "OSPREY")}


def changed_during(lab, path):
    plan[0] = one_at_a_time(3, delay_at=3)
    mark = len(log)
    run = lab.submit(GOAL)
    while len(log) < mark + 4:
        time.sleep(0.05)
    (lab.work / path).write_text("value: CHANGED\n")
    report = lab.wait(run)
    return {"status": report["run"]["status"], "model_calls": len(log) - mark, "repairs": len(report["repairs"]), "wasted_calls": report["spent"]["wasted_calls"]}


def read_file_changed(lab):
    return changed_during(lab, "req1.txt")


def unrelated_file_changed(lab):
    return changed_during(lab, "notes.txt")


def helpers_then_stopped(lab):
    for name in ("sora", "mori"):
        lab.ren("new", name, "Reads one requirement.")
    lab.ren("permissions", "main", "delegate", "allow")

    def step(messages, agent):
        if agent != "main":
            index = 0 if agent == "sora" else 1
            return call(read(index)) if not results(messages) else say(f"report: {CODES[index]}")
        if not results(messages):
            return call(("delegate", {"agent": "sora", "task": "read req0"}), ("delegate", {"agent": "mori", "task": "read req1"}))
        time.sleep(4)
        return say("synthesis")

    plan[0] = step
    mark = len(log)
    run = lab.submit(GOAL)
    while not any(entry["agent"] == "main" and len(results(entry["messages"])) == 2 for entry in log[mark:]):
        time.sleep(0.05)
    lab.ren("stop", run)
    time.sleep(4.5)
    finished = lab.rows("SELECT count(*) FROM runs WHERE parent_run IS NOT NULL AND status = 'completed'")[0][0]
    return {"helper_reports_committed": finished, "next_request_has": carried(follow_up(lab))}


SCENARIOS = [long_context, turn_limit, cancelled, restart, same_conversation, fresh_conversation, changed_between_tasks, permission_withdrawn, read_file_changed, unrelated_file_changed, helpers_then_stopped]


def cached(lab, run):
    return lab.rows(f"""WITH RECURSIVE tree (id) AS (SELECT '{run}'
        UNION ALL SELECT r.id FROM runs r JOIN tree t ON r.parent_run = t.id)
        SELECT coalesce(sum(json_extract(i.response_json, '$.usage.cached_input_tokens')), 0),
               coalesce(sum(json_extract(i.response_json, '$.usage.input_tokens')), 0),
               coalesce(sum(json_extract(i.response_json, '$.usage.output_tokens')), 0), count(i.id)
        FROM tree JOIN tasks t ON t.run_id = tree.id JOIN attempts a ON a.task_id = t.id
        JOIN model_invocations i ON i.attempt_id = a.id""")[0]


def answered(lab, run, expected):
    report = lab.wait(run, 1800)
    cache, reported, output, calls = cached(lab, run)
    objective = report.get("goal") or {}
    extra = {"tree_calls": calls, "reported_input": reported, "cached_input": cache, "output": output}
    try:
        history, largest = lab.rows(f"""SELECT
            (SELECT coalesce(sum(tokens), 0) FROM session_messages WHERE run_id = '{run}'),
            (SELECT coalesce(max(total), 0) FROM (SELECT sum(b.tokens) AS total FROM context_blocks b
                JOIN model_invocations i ON i.id = b.invocation_id JOIN attempts a ON a.id = i.attempt_id
                JOIN tasks t ON t.id = a.task_id WHERE t.run_id = '{run}' GROUP BY b.invocation_id))""")[0]
        extra |= {"history_tokens": history, "largest_request": largest}
    except sqlite3.OperationalError:
        pass
    if objective:
        extra |= {"objective_tokens": objective["spent"]["tokens"], "stop": objective.get("stop"),
                  "requirements": [(r["state"], r.get("support")) for r in objective["requirements"]],
                  "helpers": len(objective["helpers"])}
    answer = report["run"].get("result") or ""
    labels = [step["label"] for step in report["steps"] if step["label"].startswith("read_file")]
    stop = objective.get("stop_detail") or objective.get("stop")
    return {"status": f"stopped ({stop})" if stop else report["run"]["status"], "covered": sum(code in answer for code in expected), "required": len(expected), "model_calls": report["spent"]["model_calls"], "tokens": report["spent"]["tokens"], "reads": len(labels), "repeated_reads": len(labels) - len(set(labels)), "reason": report["run"]["error"], "answer": answer[:220], "failed_calls": [step["label"][:60] for step in report["steps"] if step["status"] == "failed"][:6], **extra}


def task(count):
    files = ", ".join(f"req{index}.txt" for index in range(count))
    return f"Each of these files ends with a line 'value: WORD': {files}. Read them and list every WORD. Do not stop until you have all {count}."


def several_requirements(lab):
    return answered(lab, lab.submit(task(6)), CODES[:6])


def near_budget(lab):
    return answered(lab, lab.submit(task(16)), CODES[:16])


def past_turn_limit(lab):
    prompt = task(24) + " Call read_file for exactly one file in each reply."
    return answered(lab, lab.submit(prompt), CODES[:24])


def stopped_then_continue(lab):
    first = lab.submit(task(8) + " Call read_file for exactly one file in each reply.")
    while True:
        report = lab.report(first)
        done = sum(step["status"] == "succeeded" for step in report["steps"])
        if done >= 4 or report["run"]["status"] not in ("queued", "running"):
            break
        time.sleep(0.2)
    lab.ren("stop", first)
    result = answered(lab, lab.submit("Continue the task I gave you before and give me the complete list."), CODES[:8])
    return {"reads_before_stop": done, **result}


def turn_limit_then_continue(lab):
    lab.wait(lab.submit(task(24) + " Call read_file for exactly one file in each reply."))
    return answered(lab, lab.submit("continue"), CODES[:24])


def unrelated_after_stop(lab):
    first = lab.submit(task(8) + " Call read_file for exactly one file in each reply.")
    while sum(step["status"] == "succeeded" for step in lab.report(first)["steps"]) < 3 and lab.report(first)["run"]["status"] in ("queued", "running"):
        time.sleep(0.2)
    lab.ren("stop", first)
    result = answered(lab, lab.submit("What is 17 times 23? Answer with the number only."), ["391"])
    return result


def three_positions(lab):
    lines = [f"filler row {line}: nothing to report in this row" for line in range(900)]
    lines[1], lines[450], lines[898] = "first value: OSPREY", "second value: QUARTZ", "third value: MAGNET"
    (lab.work / "long.txt").write_text("\n".join(lines))
    return answered(lab, lab.submit("long.txt holds a first, second and third value. Report all three words."), CODES[:3])


def files(count):
    def case(lab):
        return answered(lab, lab.submit(task(count)), CODES[:count])
    case.__name__ = f"files{count}"
    return case


def goal(count, helpers=False, one=False):
    def case(lab):
        prompt = task(count) + (" Call read_file for exactly one file in each reply." if one else "")
        if helpers:
            for name in ("h1", "h2"):
                lab.ren("new", name, "Reads files and reports exactly what they say.")
            lab.ren("permissions", "main", "delegate", "allow")
            prompt += " Split the files between @h1 and @h2 and ask each for the words in its files."
        run = lab.ren("run", "main", "--goal", "--budget", "standard", *lab.budget, "--detach", "--", prompt).strip()
        return answered(lab, run, CODES[:count])
    case.__name__ = f"goal{count}" + ("_helpers" if helpers else "") + ("_one" if one else "")
    return case


def goal_reviewed(lab):
    lab.ren("new", "checker", "Checks statements against their sources.")
    lab.ren("permissions", "main", "delegate", "allow")
    run = lab.ren("run", "main", "--goal", "--review", "--budget", "standard", *lab.budget, "--detach", "--", task(8) + " Record one requirement for each file.").strip()
    return answered(lab, run, CODES[:8])


def goal_killed(lab):
    prompt = task(24) + " Call read_file for exactly one file in each reply."
    run = lab.ren("run", "main", "--goal", "--budget", "standard", *lab.budget, "--detach", "--", prompt).strip()
    finished = "SELECT arguments_json FROM tool_operations WHERE tool = 'read_file' AND status = 'succeeded'"
    deadline = time.monotonic() + 1800
    while len(lab.rows(finished)) < 6 and time.monotonic() < deadline:
        report = lab.report(run)
        if report["run"]["status"] not in ("queued", "running") or report["goal"].get("stop"):
            return {**answered(lab, run, CODES[:24]), "reads_before_kill": None}
        time.sleep(0.2)
    before = [row[0] for row in lab.rows(finished)]
    lab.owned.stop(lab.daemon.pid, number=signal.SIGKILL)
    lab.start()
    result = answered(lab, run, CODES[:24])
    after = [row[0] for row in lab.rows(finished)]
    return {**result, "reads_before_kill": len(before), "reread_after_kill": sum(after.count(path) > 1 for path in before)}


SIZES = [goal_killed, goal_reviewed, files(16), files(24), files(48), goal(16), goal(24), goal(48), goal(48, one=True), goal(48, helpers=True), goal(24, one=True), goal(100)]

REAL = [several_requirements, near_budget, past_turn_limit, turn_limit_then_continue, stopped_then_continue, unrelated_after_stop, three_positions]


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("bindir", type=pathlib.Path)
    parser.add_argument("--model")
    parser.add_argument("--endpoint")
    parser.add_argument("--helper-model", help="model of every agent but main, through a local router")
    parser.add_argument("--key-env", help="environment variable holding the key of a hosted endpoint")
    parser.add_argument("--context-tokens", type=int)
    parser.add_argument("--max-output-tokens", type=int)
    parser.add_argument("--tokens", type=int, help="token budget of each objective")
    parser.add_argument("--trials", type=int, default=1)
    parser.add_argument("--save", type=pathlib.Path, help="keep a copy of each case's database here")
    parser.add_argument("--case", action="append")
    options = parser.parse_args()
    bindir = options.bindir.resolve()
    owned = Owned()
    server = ThreadingHTTPServer(("127.0.0.1", 0), Server)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    if options.model:
        cases, settings = REAL + SIZES, ["--model", options.model]
        if options.helper_model:
            Router.upstream, Router.helper = options.endpoint, options.helper_model
            router = ThreadingHTTPServer(("127.0.0.1", 0), Router)
            threading.Thread(target=router.serve_forever, daemon=True).start()
            options.endpoint = f"http://127.0.0.1:{router.server_port}/v1"
        if options.endpoint:
            settings += ["--endpoint", options.endpoint]
        for flag, value in (("--api-key-env", options.key_env), ("--context-tokens", options.context_tokens), ("--max-output-tokens", options.max_output_tokens)):
            if value:
                settings += [flag, str(value)]
    else:
        cases = SCENARIOS
        settings = ["--model", "scripted", "--endpoint", f"http://127.0.0.1:{server.server_port}/v1", "--context-tokens", "8192", "--max-output-tokens", "1024", "--no-verify", "--no-stream"]
    with tempfile.TemporaryDirectory(prefix="ren-continuity-") as temporary:
        try:
            for case in cases:
                if options.case and case.__name__ not in options.case:
                    continue
                for trial in range(options.trials):
                    log.clear()
                    lab = Lab(bindir, owned, pathlib.Path(temporary) / f"{case.__name__}{trial}", settings, options.key_env, ["--tokens", str(options.tokens)] if options.tokens else [])
                    started = time.monotonic()
                    result = case(lab)
                    print(json.dumps({"case": case.__name__, **result, "seconds": round(time.monotonic() - started, 1), "rend_peak_kib": lab.peak_rss()}), flush=True)
                    owned.stop(lab.daemon.pid)
                    lab.leaked()
                    if options.save:
                        options.save.mkdir(parents=True, exist_ok=True)
                        with sqlite3.connect(lab.data / "ren.db") as database, sqlite3.connect(options.save / f"{case.__name__}{trial}.db") as copy:
                            database.backup(copy)
        finally:
            owned.stop_all()
            server.shutdown()


if __name__ == "__main__":
    main()
