"""kiri_box against real boxes. Needs kiri (KIRI or on PATH); skipped otherwise.

    KIRI=".../Kiri Boxes.app/Contents/MacOS/kiri" python3 -m unittest discover -s sdks/python/tests
"""

import os
import sys
import time
import unittest
import urllib.request

sys.path.insert(0, os.path.join(os.path.dirname(__file__), ".."))

import kiri_box  # noqa: E402
from kiri_box import Box, KiriBoxError  # noqa: E402


def have_kiri():
    try:
        kiri_box.kiri_path()
        return True
    except KiriBoxError:
        return False


class Frames(unittest.TestCase):
    def test_frame(self):
        self.assertEqual(kiri_box._frame(b"i", b"ab"), b"i\x02\x00\x00\x00ab")

    def test_cli_transport_fallback_uses_kiri_cli(self):
        calls = []

        class FakeCompleted:
            def __init__(self, stdout=b"", stderr=b"", returncode=0):
                self.stdout = stdout
                self.stderr = stderr
                self.returncode = returncode

        orig_run = kiri_box.subprocess.run
        orig_transport = kiri_box._use_cli_transport
        orig_path = kiri_box.kiri_path
        try:
            kiri_box._use_cli_transport = lambda: True
            kiri_box.kiri_path = lambda: "kiri"

            def fake_run(cmd, **kwargs):
                calls.append((cmd, kwargs))
                if cmd[2] == "ping":
                    return FakeCompleted(stdout="demo answered in 1.250 ms\n")
                if cmd[2] == "jobs":
                    return FakeCompleted(stdout='[{"id":"j1"}]')
                return FakeCompleted(stdout=b"ok\n", stderr=b"", returncode=0)

            kiri_box.subprocess.run = fake_run
            b = Box("demo")
            r = b.exec("echo", "hi", env={"A": "1"}, cwd="/tmp", user="nobody", stdin="in")
            self.assertEqual((r.code, r.stdout), (0, "ok\n"))
            self.assertEqual(
                calls[0][0],
                ["kiri", "box", "exec", "-i", "-e", "A=1", "-w", "/tmp", "-u", "nobody", "demo", "echo", "hi"],
            )
            self.assertEqual(calls[0][1]["input"], b"in")
            self.assertAlmostEqual(b.ping(), 1.25)
            self.assertEqual(b.jobs(), [{"id": "j1"}])
        finally:
            kiri_box.subprocess.run = orig_run
            kiri_box._use_cli_transport = orig_transport
            kiri_box.kiri_path = orig_path


@unittest.skipUnless(have_kiri(), "kiri not found")
class RealBox(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.box = Box.create("sdk-test", env={"GREETING": "hi"}, replace=True)

    @classmethod
    def tearDownClass(cls):
        cls.box.remove()

    def test_exec(self):
        r = self.box.exec("sh", "-c", "echo $GREETING; echo oops >&2; exit 3")
        self.assertEqual((r.code, r.stdout, r.stderr), (3, "hi\n", "oops\n"))

    def test_exec_is_fast(self):
        self.box.exec("true")
        t = time.perf_counter()
        for _ in range(50):
            self.box.exec("true")
        per = (time.perf_counter() - t) / 50 * 1000
        self.assertLess(per, 20, f"{per:.2f} ms per exec")

    def test_stdin_env_cwd_user(self):
        self.assertEqual(self.box.exec("cat", stdin="piped").stdout, "piped")
        self.assertEqual(self.box.exec("sh", "-c", "echo $X", env={"X": "1"}).stdout, "1\n")
        self.assertEqual(self.box.exec("pwd", cwd="/tmp").stdout, "/tmp\n")
        self.assertEqual(self.box.exec("id", "-un", user="nobody").stdout, "nobody\n")

    def test_timeout(self):
        r = self.box.exec("sleep", "5", timeout=0.3)
        self.assertNotEqual(r.code, 0)

    def test_files(self):
        data = bytes(range(256)) * 1000
        self.box.write_file("/work/deep/blob.bin", data)
        self.assertEqual(self.box.read_file("/work/deep/blob.bin"), data)
        with self.assertRaises(FileNotFoundError):
            self.box.read_file("/nope")

    def test_jobs(self):
        job = self.box.start_job("sleep", "30")
        self.assertIn(job, [j["id"] for j in self.box.jobs()])
        self.box.kill(job)

    def test_ping_and_inspect(self):
        self.assertLess(self.box.ping(), 50)
        self.assertEqual(self.box.inspect()["box"]["name"], "sdk-test")

    def test_no_network_by_default(self):
        self.assertNotEqual(self.box.sh("wget -q -T 3 -O- http://example.com").code, 0)


@unittest.skipUnless(have_kiri(), "kiri not found")
class Features(unittest.TestCase):
    def test_context_manager_removes(self):
        with Box.create("sdk-ctx") as b:
            self.assertTrue(b.exec("true").ok)
        self.assertNotIn("sdk-ctx", [x.get("name") for x in kiri_box.boxes()])

    def test_snapshot_and_fork(self):
        with Box.create("sdk-src", replace=True) as b:
            b.write_file("/root/state", "kept")
            with b.fork("sdk-fork") as f:
                self.assertEqual(f.read_file("/root/state"), b"kept")

    def test_secrets_ports_and_hosts(self):
        with Box.create("sdk-net", secrets={"TOKEN": ("real-value-42", ["httpbin.org"])}, allow_hosts=["dl-cdn.alpinelinux.org"], ports=["18493:8080"], replace=True) as b:
            self.assertTrue(b.exec("sh", "-c", "echo $TOKEN").stdout.startswith("kiri-secret-token-"))
            b.exec("apk", "add", "-q", "curl").check()
            out = b.sh('curl -sS https://httpbin.org/headers -H "X-Token: $TOKEN"').stdout
            self.assertIn("kiri-secret-token-", out)
            self.assertNotIn("real-value-42", out)
            b.start_job("sh", "-c", 'while true; do printf "HTTP/1.0 200 OK\\r\\n\\r\\nfrom-box" | nc -l -p 8080; done')
            time.sleep(0.5)
            self.assertEqual(urllib.request.urlopen("http://127.0.0.1:18493/", timeout=5).read(), b"from-box")


if __name__ == "__main__":
    unittest.main()
