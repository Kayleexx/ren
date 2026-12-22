import atexit, os, signal, subprocess, time
from pathlib import Path


def stamp(pid):
    try:
        return Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()[19]
    except (OSError, IndexError):
        return None


def command(pid):
    try:
        return Path(f"/proc/{pid}/cmdline").read_bytes().replace(b"\0", b" ").decode(errors="replace")
    except OSError:
        return ""


class Owned:
    def __init__(self):
        self.records = {}
        atexit.register(self.stop_all)
        for number in (signal.SIGINT, signal.SIGTERM):
            signal.signal(number, self.interrupted)

    def interrupted(self, number, frame):
        self.stop_all()
        signal.signal(number, signal.SIG_IGN)
        raise SystemExit(128 + number)

    def spawn(self, *argv, **options):
        child = subprocess.Popen(argv, start_new_session=True, **options)
        self.records[child.pid] = (stamp(child.pid), True)
        return child

    def adopt(self, pid, marker):
        started = stamp(pid)
        if started is None or marker not in command(pid):
            return False
        self.records[pid] = (started, False)
        return True

    def stop(self, pid, grace=3.0, number=signal.SIGTERM):
        recorded = self.records.get(pid)
        if recorded is None or stamp(pid) != recorded[0]:
            self.records.pop(pid, None)
            return False
        group = recorded[1] and os.getpgid(pid) == pid
        self.send(pid, group, number)
        end = time.monotonic() + grace
        while time.monotonic() < end and stamp(pid) == recorded[0] and not self.reaped(pid):
            time.sleep(0.02)
        if stamp(pid) == recorded[0] and not self.reaped(pid):
            self.send(pid, group, signal.SIGKILL)
            end = time.monotonic() + grace
            while time.monotonic() < end and stamp(pid) == recorded[0] and not self.reaped(pid):
                time.sleep(0.02)
        self.records.pop(pid, None)
        return True

    def send(self, pid, group, number):
        try:
            os.killpg(pid, number) if group else os.kill(pid, number)
        except ProcessLookupError:
            pass

    def reaped(self, pid):
        try:
            return os.waitpid(pid, os.WNOHANG)[0] == pid
        except ChildProcessError:
            return False

    def stop_all(self):
        for pid in list(self.records):
            self.stop(pid)
