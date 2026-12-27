#!/usr/bin/env python3
import argparse
import concurrent.futures
import hashlib
import json
import os
import pathlib
import re
import shutil
import sqlite3
import subprocess
import sys
import tempfile

HERE = pathlib.Path(__file__).resolve().parent
MIGRATIONS = HERE.parent / "crates/core/src/storage/migrations"
PROTOCOL = re.search(r"PROTOCOL_VERSION: u32 = (\d+)", (HERE.parent / "crates/protocol/src/envelope.rs").read_text())[1]
JOBS = 1000
UNDONE = 14
FILLER = "".join(f"line {n} {'stays as it is ' * 7}\n" for n in range(150))


def creates(job):
    return job % 3 == 0


def use(name, arguments):
    call = {"id": name, "name": name, "arguments": arguments}
    return {"response": {"finish_reason": "tool_calls", "tool_calls": [call]}}


def model():
    edits = [job for job in range(1, JOBS) if not creates(job)]
    rules = [
        {"role": "tool", "contains": f"word {was:03}", "reply": use("edit_file", {"path": "a.txt", "old": f"word {was:03}", "new": f"word {job:03}"})}
        for was, job in zip([0, *edits], edits)
    ]
    rules.append({"role": "tool", "reply": {"response": {"finish_reason": "stop", "content": "done"}}})
    for job in reversed(range(JOBS)):
        make = use("create_file", {"path": f"n{job:03}.txt", "content": f"new {job:03}\n{FILLER}"})
        rules.append({"role": "user", "contains": f"job {job:03}.", "reply": make if creates(job) else use("read_file", {"path": "a.txt"})})
    return json.dumps(rules)


def initramfs(base, bindir):
    root = base / "root"
    (root / "bin").mkdir(parents=True)
    subprocess.run(["cc", "-O2", "-static", "-o", root / "init", HERE / "power/guest.c"], check=True)
    for name in ("ren", "rend"):
        binary = bindir / name
        shutil.copy2(binary, root / "bin" / name)
        for library in re.findall(r"(?<=\s)/\S+", subprocess.check_output(["ldd", binary], text=True)):
            place = root / library.lstrip("/")
            place.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(library, place)
    (root / "etc/ssl/certs").mkdir(parents=True)
    shutil.copy("/etc/ssl/certs/ca-certificates.crt", root / "etc/ssl/certs/ca-certificates.crt")
    module = pathlib.Path(f"/usr/lib/modules/{os.uname().release}/kernel/drivers/virtio/virtio_mmio.ko.zst")
    subprocess.run(["zstd", "-qdo", root / "virtio_mmio.ko", module], check=True)
    names = "\n".join(str(p.relative_to(root)) for p in sorted(root.rglob("*")))
    archive = base / "initramfs"
    with archive.open("wb") as out:
        subprocess.run(["cpio", "-o", "-H", "newc", "--quiet"], cwd=root, input=names.encode(), stdout=out, check=True)
    return archive


class Lab:
    def __init__(self, base, bindir):
        self.base, self.files = base, initramfs(base, bindir)
        subprocess.run(["cc", "-O2", "-o", base / "vm", HERE / "power/vm.c"], check=True)
        self.kernel = f"/usr/lib/modules/{os.uname().release}/vmlinuz"

    def format(self, system, name, old=False, data=None):
        content, image = self.base / f"{name}.d", self.base / f"{name}.img"
        (content / "work").mkdir(parents=True)
        (content / "model.json").write_text(model())
        (content / "work/a.txt").write_text(f"word 000\n{FILLER}")
        if data:
            shutil.copytree(data, content / "data")
            (content / "data").chmod(0o700)
        if old:
            (content / "data").mkdir(mode=0o700)
            database = sqlite3.connect(content / "data/ren.db")
            for path in sorted(MIGRATIONS.glob("*.sql"))[:24]:
                database.executescript(path.read_text())
            database.execute("PRAGMA application_id = 0x52454E31")
            database.execute("PRAGMA user_version = 24")
            database.close()
            (content / "data/ren.db").chmod(0o600)
        with image.open("wb") as out:
            out.truncate(2 << 30)
        make = ["mkfs.btrfs", "-q", "--rootdir", content, image] if system == "btrfs" else ["mkfs.ext4", "-q", "-d", content, image]
        subprocess.run(make, check=True)
        return image

    def run(self, image, *words, cut=0, seed=0, keep=0, lying=0):
        command = [self.base / "vm", self.kernel, self.files, image, cut, seed, keep, lying, " ".join(map(str, words))]
        done = subprocess.run([str(word) for word in command], capture_output=True)
        said = done.stderr.decode(errors="replace")
        if done.returncode:
            raise RuntimeError(f"{words}: vm {done.returncode}: {said[-1500:]}{done.stdout[-1500:]!r}")
        return done.stdout, said


def copy(start, image):
    subprocess.run(["cp", "--sparse=always", start, image], check=True)


def files(out):
    found, at = {}, 0
    while (match := re.compile(rb"file (\S+) (\d+)\n").search(out, at)):
        at = match.end() + int(match[2])
        found[match[1].decode()] = out[match.end():at]
    return found


def opened(found, folder, name="ren.db"):
    for path, content in found.items():
        if path.startswith(f"/disk/data/{name}"):
            (folder / pathlib.Path(path).name).write_bytes(content)
    return sqlite3.connect(folder / name)


def whole(found, place="/disk/work/"):
    problems = []
    for path, content in found.items():
        name = path.removeprefix(place)
        if name == "a.txt":
            good = re.fullmatch(rf"word \d{{3}}\n{re.escape(FILLER)}".encode(), content)
        elif re.fullmatch(r"n\d{3}\.txt", name):
            good = content == f"new {name[1:4]}\n{FILLER}".encode()
        else:
            continue
        if not good:
            problems.append(f"{name} is damaged ({len(content)} bytes)")
    return problems


def judge(worked, checked, folder):
    if b"broken" in checked or not checked.endswith(b"end\n"):
        return [f"Ren did not come back: {checked[-600:]!r}"]
    before, _, after = checked.partition(b"\nnow\n")
    problems = [f"before recovery: {p}" for p in whole(files(before))]
    found = files(after)
    problems += whole(found)
    work = {path.removeprefix("/disk/work/"): content for path, content in found.items() if path.startswith("/disk/work/")}
    problems += [f"left behind: {name}" for name in work if not re.fullmatch(r"a\.txt|n\d{3}\.txt", name)]
    if "a.txt" not in work:
        problems.append("a.txt is gone")
    database = opened(found, folder)
    try:
        if (state := database.execute("PRAGMA integrity_check").fetchall()) != [("ok",)]:
            problems.append(f"database: {state[:3]}")
        if broken := database.execute("PRAGMA foreign_key_check").fetchall():
            problems.append(f"references: {broken[:3]}")
        done = {int(job) for job in re.findall(rb"^done (\d+)$", worked, re.M)}
        runs = dict(database.execute("SELECT m.content, r.status FROM runs r JOIN session_messages m ON m.run_id = r.id AND m.role = 'user'"))
        written = dict(database.execute("SELECT path, after_hash FROM edits WHERE state = 'written' ORDER BY written, rowid"))
        changed = {task for (task,) in database.execute(
            "SELECT m.content FROM edits e JOIN session_messages m ON m.run_id = e.run_id AND m.role = 'user' WHERE e.state = 'written'")}
        states = dict(database.execute("SELECT run_id, state FROM edits"))
        asked, undone = (re.findall(rf"^{word} (\S+-\S+)$".encode(), worked, re.M) for word in ("asked", "undone"))
        problems += [f"{run.decode()} was undone, now {states.get(run.decode())}" for run in undone if states.get(run.decode()) != "undone"]
        problems += [f"{run} was undone and nobody asked" for run, state in states.items() if state == "undone" and run.encode() not in asked]
        if "a.txt" not in written and work.get("a.txt") != f"word 000\n{FILLER}".encode():
            problems.append("a.txt did not go back to how it started")
        for job in done:
            if runs.get(f"job {job:03}.") != "completed":
                problems.append(f"job {job} was finished, now {runs.get(f'job {job:03}.')}")
            if f"job {job:03}." not in changed:
                problems.append(f"job {job} was finished and its change is not in the history")
        for name in sorted(set(work) | set(written)):
            real = hashlib.sha256(work[name]).hexdigest() if name in work else None
            if real != written.get(name) and not (name == "a.txt" and name not in written):
                problems.append(f"{name} is not what the history says")
        if left := database.execute("SELECT path, state FROM edits WHERE state IN ('writing', 'undoing')").fetchall():
            problems.append(f"never settled: {left}")
    except sqlite3.DatabaseError as error:
        problems.append(f"database: {error}")
    finally:
        database.close()
    return problems


def deleted(cut, worked, checked, folder):
    if b"broken" in checked or not checked.endswith(b"end\n"):
        return [f"Ren did not come back: {checked[-600:]!r}"]
    gone = {run.decode() for run in re.findall(rb"^undone (\S+)$", worked, re.M)}
    problems = []
    for moment, found in (("at the cut", files(cut)), ("after", files(checked.partition(b"\nnow\n")[2]))):
        (folder / moment).mkdir()
        try:
            live = opened(found, folder / moment)
            states = {"ren.db": live.execute("PRAGMA integrity_check").fetchall()}
            waiting = live.execute("SELECT count(*) FROM deleted_runs").fetchone()[0]
            kept = {"ren.db": {run for (run,) in live.execute("SELECT id FROM runs")}}
            live.close()
            for name in {pathlib.Path(path).name for path in found if re.search(r"/backup-\d+\.db$", path)}:
                backup = opened(found, folder / moment, name)
                states[name] = backup.execute("PRAGMA integrity_check").fetchall()
                kept[name] = {run for (run,) in backup.execute("SELECT id FROM runs")}
                backup.close()
        except sqlite3.DatabaseError as error:
            return [*problems, f"{moment}: {error}"]
        problems += [f"{moment}: {name} is damaged" for name, state in states.items() if state != [("ok",)]]
        problems += [f"{moment}: {name} still has a deleted task" for name, runs in kept.items() if gone & runs and not (waiting and name != "ren.db")]
        if gone and len(kept) == 1:
            problems.append(f"{moment}: no backup is left")
    return problems


def finished(out):
    return len(re.findall(rb"^(?:un)?done ", out, re.M))


def newest(looked, folder):
    folder.mkdir()
    database = opened(files(looked), folder)
    runs = [run for (run,) in database.execute("SELECT run_id FROM edits WHERE state = 'written' ORDER BY written DESC, rowid DESC LIMIT ?", (UNDONE,))]
    database.close()
    return ",".join([PROTOCOL, *runs])


def damaged(looked, folder):
    folder.mkdir()
    database = opened(files(looked), folder)
    database.execute("VACUUM INTO ?", (str(folder / "backup-1.db"),))
    database.execute("PRAGMA journal_mode = DELETE")
    database.close()
    with (folder / "ren.db").open("r+b") as file:
        for page in range(1, (folder / "ren.db").stat().st_size // 4096):
            file.seek(page * 4096)
            file.write(b"\xa5" * 512)
    for path in folder.iterdir():
        path.chmod(0o600)
    return folder


def restored(looked, folder):
    if b"broken" in looked or not looked.endswith(b"end\n"):
        return [f"the disk could not be read: {looked[-300:]!r}"]
    found = files(looked)
    try:
        database = opened(found, folder)
        state = database.execute("PRAGMA integrity_check").fetchall()
        jobs = database.execute("SELECT count(*) FROM runs WHERE status = 'completed'").fetchone()[0]
        database.close()
        problems = [] if state == [("ok",)] and jobs else [f"database: {state[:3]}, {jobs} jobs"]
    except sqlite3.DatabaseError as error:
        problems = [f"database: {error}"]
    if not any("/damaged-" in path for path in found):
        problems.append("the damaged file was not kept")
    return problems


def upgraded(looked, folder):
    if b"broken" in looked or not looked.endswith(b"end\n"):
        return [f"the disk could not be read: {looked[-300:]!r}"]
    found = files(looked)
    try:
        database = opened(found, folder)
        version = database.execute("PRAGMA user_version").fetchone()[0]
        state = database.execute("PRAGMA integrity_check").fetchall()
        database.close()
        problems = [] if state == [("ok",)] else [f"database: {state[:3]}"]
        if version == 24:
            return problems
        copies = [pathlib.Path(p).name for p in found if re.search(r"was-24\.db$", p)]
        if not copies:
            return [*problems, f"moved to {version} without the copy of the old database"]
        copy = opened(found, folder, copies[0])
        if copy.execute("PRAGMA user_version").fetchone()[0] != 24 or copy.execute("PRAGMA integrity_check").fetchall() != [("ok",)]:
            problems.append("the copy of the old database is damaged")
        copy.close()
        return problems
    except sqlite3.DatabaseError as error:
        return [f"database: {error}"]


def main():
    parser = argparse.ArgumentParser(description="cut the power of a small virtual machine while Ren works")
    parser.add_argument("--cuts", type=int, default=30, help="power cuts per file system")
    parser.add_argument("--seed", type=int, default=1)
    parser.add_argument("--jobs", type=int, default=4)
    parser.add_argument("--system", choices=["ext4", "btrfs"], action="append")
    parser.add_argument("--during", choices=["work", "undo", "backup", "restore", "upgrade", "first"], default="work", help="ordinary tasks, undoing them, the backups made when tasks are deleted, bringing back a backup, a database upgrade, or the first start")
    parser.add_argument("--lying-disk", action="store_true", help="the disk says it saved and did not; problems are expected")
    parser.add_argument("--bin", type=pathlib.Path, default=HERE.parent / "target/release")
    options = parser.parse_args()
    bad = 0
    with tempfile.TemporaryDirectory(prefix="ren-power-") as temporary:
        base = pathlib.Path(temporary)
        lab = Lab(base, options.bin.resolve())
        for system in options.system or ["ext4", "btrfs"]:
            start = lab.format(system, system, options.during == "upgrade")
            action = {"first": "prepare", "backup": "delete_task"}.get(options.during, options.during)
            what, judged = 1, options.during in ("work", "undo")
            edited = options.during in ("undo", "backup")
            if judged or edited or options.during == "restore":
                out, said = lab.run(start, system, "prepare", 0)
                assert out.endswith(b"end\n") and b"broken" not in out, (out, said)
            if edited:
                out, said = lab.run(start, system, "work", 1)
                assert out.endswith(b"end\n") and b"broken" not in out, (out, said)
                what = newest(lab.run(start, system, "look", 0)[0], base / f"{system}-runs")
            if options.during == "restore":
                data = damaged(lab.run(start, system, "look", 0)[0], base / f"{system}-data")
                start = lab.format(system, f"{system}-damaged", data=data)
            trial = base / f"{system}-whole.img"
            copy(start, trial)
            out, said = lab.run(trial, system, action, what)
            assert out.endswith(b"end\n") and b"broken" not in out, (out, said)
            if judged:
                (base / system).mkdir()
                problems = judge(out, lab.run(trial, system, "check", 0)[0], base / system)
                assert not problems, problems
            assert not edited or finished(out) == UNDONE, out[-900:]
            total = sum(map(int, re.search(r"writes=(\d+) flushes=(\d+)", said).groups()))
            print(f"{system}: {total} disk writes and flushes when nothing goes wrong, {finished(out)} jobs", flush=True)

            def attempt(index):
                cut, keep = 1 + index * total // options.cuts, (0, 50, 90)[index % 3]
                image, folder = base / f"{system}-{index}.img", base / f"{system}-{index}"
                folder.mkdir()
                copy(start, image)
                worked, said = lab.run(image, system, action, what, cut=cut, seed=options.seed + index, keep=keep, lying=int(options.lying_disk))
                lost = int(re.search(r"unflushed=(\d+)", said)[1])
                try:
                    if options.during == "upgrade":
                        problems = upgraded(lab.run(image, system, "look", 0)[0], folder)
                    elif options.during == "backup":
                        cut_disk = lab.run(image, system, "look", 0)[0]
                        problems = deleted(cut_disk, worked, lab.run(image, system, "check", 0)[0], folder)
                    elif options.during == "restore":
                        lab.run(image, system, "restore", 0)
                        problems = restored(lab.run(image, system, "look", 0)[0], folder)
                    elif options.during == "first":
                        again = lab.run(image, system, "prepare", 0)[0]
                        problems = [f"could not start again: {again[-300:]!r}"] if b"broken" in again else []
                    else:
                        problems = judge(worked, lab.run(image, system, "check", 0)[0], folder)
                except RuntimeError as error:
                    problems = [str(error)[-500:]]
                image.unlink()
                return cut, keep, lost, finished(worked), problems

            with concurrent.futures.ThreadPoolExecutor(options.jobs) as pool:
                results = list(pool.map(attempt, range(options.cuts)))
            for cut, keep, lost, _, problems in results:
                for problem in problems:
                    print(f"  {system} cut at {cut}, {keep}% of unsaved blocks kept: {problem}")
            failed = sum(bool(problems) for *_, problems in results)
            print(f"{system}: {len(results)} power cuts, {sum(lost for _, _, lost, _, _ in results)} unsaved writes at risk, "
                  f"{sum(done for *_, done, _ in results)} finished jobs checked, {failed} cuts with problems", flush=True)
            bad += failed
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
