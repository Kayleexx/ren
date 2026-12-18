#!/usr/bin/env python3
import argparse
import json
import pathlib
import sqlite3
import subprocess
import tempfile
import time

from owned import Owned

FILES = ["alpha", "bravo", "cedar", "delta", "ember", "flint", "grove", "harbor", "iris", "juniper"]

CODES = ["OSPREY", "QUARTZ", "MAGNET", "JUNIPER", "COBALT", "WALNUT", "PEBBLE", "SAFFRON"]
CASES = [
    ("one read", "Read team.txt and tell me the team name.", ["read_file"], ["Falcon"]),
    (
        "three reads",
        "Read f0.txt, f1.txt and f2.txt. Reply with the three words they contain.",
        ["read_file"],
        FILES[:3],
    ),
    (
        "ten reads at once",
        "Read all ten files f0.txt to f9.txt, calling read_file for all of them in one reply. "
        "Then list the ten words.",
        ["read_file"],
        FILES,
    ),
    ("search", "Search the files for the word codename and tell me the codename.", ["search_files"], ["AMBER"]),
    ("list", "List the files in this folder. Is there a file called team.txt?", ["list_files"], ["team.txt"]),
    ("calculate", "Use the calculate tool to work out 4817 * 293.", ["calculate"], ["1411381", "1,411,381"]),
    (
        "mixed",
        "Read team.txt and calculate 12 * 12. Give me both results.",
        ["read_file", "calculate"],
        ["Falcon", "144"],
    ),
    ("remember", "Remember that our deploy day is Thursday.", ["remember"], []),
    (
        "eight long files",
        "Read g0.txt to g7.txt, calling read_file for all eight in one reply. "
        "The last line of each file holds a code. List the eight codes.",
        ["read_file"],
        [f"Q{index}{index}7" for index in range(8)],
    ),
    (
        "eight number files",
        "Read n0.txt to n7.txt in full, calling read_file for all eight in one reply "
        "without offset or limit. The first line of each file holds a code word. "
        "List the eight code words.",
        ["read_file"],
        CODES,
    ),
]


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("bindir", type=pathlib.Path)
    parser.add_argument("--model", default="qwen3.5:4b")
    parser.add_argument("--trials", type=int, default=3)
    parser.add_argument("--case", action="append")
    options = parser.parse_args()
    bindir = options.bindir.resolve()
    owned = Owned()
    with tempfile.TemporaryDirectory(prefix="ren-toolcalls-") as temporary:
        base = pathlib.Path(temporary)
        work, data = base / "work", base / "data"
        work.mkdir()
        (work / "team.txt").write_text("The team name is Falcon.\n")
        (work / "release.txt").write_text("The release codename is AMBER.\n")
        for index, word in enumerate(FILES):
            (work / f"f{index}.txt").write_text(f"{word}\n")
        for index in range(8):
            filler = "".join(f"entry {line}: nothing to report here\n" for line in range(220))
            (work / f"g{index}.txt").write_text(f"{filler}code: Q{index}{index}7\n")
            numbers = "".join(f"{line},{line * 7919 % 100000},{line * 104729 % 100000}\n" for line in range(700))
            (work / f"n{index}.txt").write_text(f"code: {CODES[index]}\n{numbers}")
        environment = {
            "PATH": "/usr/bin:/bin",
            "HOME": str(base),
            "REN_DATA_DIR": str(data),
            "XDG_CONFIG_HOME": str(base / "config"),
        }

        def ren(*arguments):
            done = subprocess.run(
                [str(bindir / "ren"), *arguments],
                cwd=work,
                env=environment,
                capture_output=True,
                text=True,
                timeout=900,
            )
            if done.returncode not in (0, 1):
                raise SystemExit(f"ren {arguments[0]}: {done.stderr.strip()}")
            return done.stdout

        log = (base / "rend.log").open("w")
        owned.spawn(str(bindir / "rend"), "--data-dir", str(data), env=environment, stdout=log, stderr=log)
        deadline = time.monotonic() + 10
        while not (data / "rend.sock").exists():
            if time.monotonic() > deadline:
                raise SystemExit("rend did not start")
            time.sleep(0.05)
        ren("settings", "--model", options.model)
        ren("memory", "learning", "off")
        rows = []
        for number, (name, prompt, tools, expected) in enumerate(CASES):
            if options.case and name not in options.case:
                continue
            for trial in range(options.trials):
                agent = f"t{number}x{trial}"
                ren("new", agent, "Answers questions about the files.")
                started = time.monotonic()
                run = ren("run", agent, prompt, "--detach").strip()
                while True:
                    report = json.loads(ren("inspect", run, "--json"))["report"]
                    status = report["run"]["status"]
                    if status in ("completed", "failed", "cancelled", "waiting"):
                        break
                    if time.monotonic() - started > 600:
                        ren("stop", run)
                    time.sleep(1)
                answer = report["run"].get("result") or ""
                labels = [step["label"] for step in report["steps"]]
                used = all(any(label.startswith(tool) for label in labels) for tool in tools)
                right = not expected or (
                    any(word in answer for word in expected)
                    if name == "calculate"
                    else all(word.lower() in answer.lower() for word in expected)
                )
                spent = report["spent"]
                rows.append(
                    {
                        "case": name,
                        "ok": status == "completed" and used and right,
                        "status": status,
                        "used": used,
                        "right": right,
                        "seconds": round(time.monotonic() - started, 1),
                        "calls": len(labels),
                        "failed_calls": [step["label"][:90] for step in report["steps"] if step["status"] == "failed"],
                        "reads": sum(label.startswith("read_file") for label in labels),
                        "distinct_reads": len({label for label in labels if label.startswith("read_file")}),
                        "model_calls": spent["model_calls"],
                        "wasted_calls": spent["wasted_calls"],
                        "tokens": spent["tokens"],
                        "wasted_tokens": spent["wasted_tokens"],
                        "error": report["run"].get("error"),
                        "agent": agent,
                    }
                )
                print(json.dumps(rows[-1]), flush=True)
        database = sqlite3.connect(data / "ren.db")
        outcomes = dict(database.execute("SELECT status, count(*) FROM model_invocations GROUP BY status"))
        reported = [0, 0]
        for (response,) in database.execute("SELECT response_json FROM model_invocations WHERE response_json IS NOT NULL"):
            usage = json.loads(response).get("usage") or {}
            reported[0] += usage.get("input_tokens") or 0
            reported[1] += usage.get("output_tokens") or 0
        estimated, matched = database.execute(
            "SELECT coalesce(sum(b.tokens), 0), coalesce(sum(json_extract(i.response_json, '$.usage.input_tokens')), 0) "
            "FROM model_invocations i JOIN (SELECT invocation_id, sum(tokens) AS tokens FROM context_blocks "
            "GROUP BY invocation_id) b ON b.invocation_id = i.id WHERE i.status = 'completed'"
        ).fetchone()
        database.close()
        print(f"input tokens of completed requests: estimated {estimated}, reported {matched}")
        print(
            f"passed {sum(row['ok'] for row in rows)}/{len(rows)}; model requests {outcomes}; "
            f"reported tokens in {reported[0]} out {reported[1]}"
        )
        owned.stop_all()


if __name__ == "__main__":
    main()
