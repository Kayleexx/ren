import os, signal, subprocess, sys, textwrap, time, unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from owned import Owned, stamp


def gone(pid):
    end = time.monotonic() + 3
    while time.monotonic() < end:
        if stamp(pid) is None:
            return True
        time.sleep(0.02)
    return False


class OwnedTests(unittest.TestCase):
    def setUp(self):
        self.owned = Owned()
        self.bystander = subprocess.Popen(["sleep", "60"])

    def tearDown(self):
        self.owned.stop_all()
        self.bystander.kill()
        self.bystander.wait()

    def test_only_owned_processes_are_stopped(self):
        child = self.owned.spawn("sleep", "60")
        self.owned.stop_all()
        child.wait(timeout=3)
        self.assertIsNone(self.bystander.poll())

    def test_a_reused_pid_is_not_signalled(self):
        self.owned.records[self.bystander.pid] = ("0", False)
        self.assertFalse(self.owned.stop(self.bystander.pid))
        self.assertIsNone(self.bystander.poll())
        self.assertNotIn(self.bystander.pid, self.owned.records)

    def test_adopt_requires_the_expected_command(self):
        self.assertFalse(self.owned.adopt(self.bystander.pid, "no-such-marker"))
        self.assertTrue(self.owned.adopt(self.bystander.pid, "sleep"))
        self.assertTrue(self.owned.stop(self.bystander.pid))
        self.bystander.wait(timeout=3)

    def test_children_of_an_owned_group_stop_with_it(self):
        child = self.owned.spawn("sh", "-c", "sleep 60 & echo $!; wait", stdout=subprocess.PIPE, text=True)
        grandchild = int(child.stdout.readline())
        self.owned.stop(child.pid)
        child.stdout.close()
        self.assertTrue(gone(grandchild))
        self.assertIsNone(self.bystander.poll())

    def test_stubborn_processes_are_killed_after_the_grace_period(self):
        child = self.owned.spawn("sh", "-c", "trap '' TERM; echo ready; while true; do sleep 1; done", stdout=subprocess.PIPE, text=True)
        child.stdout.readline()
        started = time.monotonic()
        self.owned.stop(child.pid, grace=0.3)
        self.assertLess(time.monotonic() - started, 3)
        self.assertTrue(gone(child.pid))
        child.stdout.close()

    def test_an_interrupted_owner_cleans_up(self):
        program = textwrap.dedent(
            f"""
            import sys, time
            sys.path.insert(0, {str(Path(__file__).resolve().parent)!r})
            from owned import Owned
            owned = Owned()
            print(owned.spawn("sleep", "60").pid, flush=True)
            time.sleep(60)
            """
        )
        runner = subprocess.Popen([sys.executable, "-c", program], stdout=subprocess.PIPE, text=True)
        pid = int(runner.stdout.readline())
        runner.send_signal(signal.SIGTERM)
        runner.wait(timeout=5)
        self.assertTrue(gone(pid))
        self.assertIsNone(self.bystander.poll())


if __name__ == "__main__":
    unittest.main()
