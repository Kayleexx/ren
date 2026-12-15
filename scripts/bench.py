#!/usr/bin/env python3
import fcntl, os, pty, select, struct, subprocess, sys, tempfile, termios, time
from pathlib import Path

root = Path(__file__).resolve().parent.parent
bin_dir = Path(sys.argv[1] if len(sys.argv) > 1 else root / "target/release").resolve()
seconds = int(sys.argv[2]) if len(sys.argv) > 2 else 10
ticks = os.sysconf("SC_CLK_TCK")


def drain(fd, duration):
    end, total = time.time() + duration, 0
    while (left := end - time.time()) > 0:
        if select.select([fd], [], [], left)[0]:
            try:
                total += len(os.read(fd, 65536))
            except OSError:
                break
    return total


def counters(pid):
    fields = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
    status = dict(
        line.split(":", 1) for line in Path(f"/proc/{pid}/status").read_text().splitlines()
    )
    switches = sum(
        int(Path(f"/proc/{pid}/task/{task}/status").read_text().split("voluntary_ctxt_switches:")[1].split()[0])
        for task in os.listdir(f"/proc/{pid}/task")
    )
    return int(fields[11]) + int(fields[12]), switches, int(status["VmRSS"].split()[0])


def measure(name, pid, fd, duration):
    cpu, wakes, _ = counters(pid)
    written = drain(fd, duration)
    cpu2, wakes2, rss = counters(pid)
    print(
        f"{name:<28} cpu {(cpu2 - cpu) / ticks / duration * 100:5.2f}%  "
        f"wakeups {(wakes2 - wakes) / duration:6.1f}/s  "
        f"output {written / duration / 1024:6.1f} KB/s  rss {rss / 1024:.1f} MB"
    )


def prepare(base, env):
    work = Path(base, "work")
    work.mkdir()
    for name, line in (("storage", "PostgreSQL"), ("authentication", "tokens"), ("networking", "tcp")):
        (work / f"{name}.txt").write_text(f"{name}: {line}\n")

    def ren(*arguments):
        subprocess.run([bin_dir / "ren", *arguments], cwd=work, env=env, check=True, stdout=subprocess.DEVNULL)

    ren("settings", "--script", root / "fixtures/mock/helpers.json", "--no-verify")
    for agent in ("sora", "mori", "nami"):
        ren("new", agent, f"Document the {agent} area")
    ren("permissions", "main", "delegate", "allow")


def run(reduced):
    with tempfile.TemporaryDirectory() as base:
        env = dict(os.environ, REN_DATA_DIR=f"{base}/data", TERM="xterm-256color", COLORTERM="truecolor")
        try:
            prepare(base, env)
            if reduced:
                env["REN_REDUCED_MOTION"] = "1"
            pid, fd = pty.fork()
            if pid == 0:
                os.chdir(f"{base}/work")
                os.execve(bin_dir / "ren", ["ren"], env)
            fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", 44, 150, 0, 0))
            try:
                label = "reduced motion, " if reduced else ""
                drain(fd, 2)
                os.write(fd, b"which database does it use?\r")
                drain(fd, 4)
                measure(label + "idle", pid, fd, seconds)
                os.write(fd, b"write the guide\r")
                drain(fd, 1)
                measure(label + "helpers working", pid, fd, min(seconds, 10))
            finally:
                os.kill(pid, 9)
                os.waitpid(pid, 0)
        finally:
            subprocess.run([bin_dir / "ren", "shutdown"], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)



print(bin_dir)
run(False)
run(True)
