#!/usr/bin/env python3
"""scripts/package.sh の試験。python3 -I scripts/test_package.py

偽のバイナリを置いた小さな木で梱包し、tar か gzip が途中で失敗したら、止まって配布物を残さないことを確かめる。
"""

import os
import pathlib
import shutil
import subprocess
import tarfile
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
TARGET = "x86_64-unknown-linux-gnu"
NAME = f"cacheops-v9.9.9-{TARGET}"
COPIED = [
    "scripts/package.sh",
    "install.sh",
    "README.md",
    "CHANGELOG.md",
    "SECURITY.md",
    "LICENSE-MIT",
    "LICENSE-APACHE",
    "config/cacheops.example.yaml",
    "systemd/cacheops.service",
    "systemd/cacheops.timer",
]
FAKE_LICENSES = "import pathlib, sys\npathlib.Path(sys.argv[-1]).write_text('x')\n"


class PackageTest(unittest.TestCase):
    def setUp(self):
        d = tempfile.TemporaryDirectory()
        self.addCleanup(d.cleanup)
        self.root = pathlib.Path(d.name)
        for f in COPIED:
            (self.root / f).parent.mkdir(parents=True, exist_ok=True)
            shutil.copy(ROOT / f, self.root / f)
        (self.root / "scripts/licenses.py").write_text(FAKE_LICENSES)
        self.script(self.root / f"target/{TARGET}/release/cacheops", "echo cacheops 9.9.9")
        self.archive = self.root / f"dist/{NAME}.tar.gz"

    def script(self, path, body):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(f"#!/bin/sh\n{body}\n")
        path.chmod(0o755)

    def package(self):
        env = {**os.environ, "PATH": f"{self.root / 'fake'}:{os.environ['PATH']}"}
        cmd = ["sh", str(self.root / "scripts/package.sh"), TARGET]
        return subprocess.run(cmd, env=env, capture_output=True, text=True, timeout=60)

    def test_makes_only_the_archive(self):
        r = self.package()
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual([p.name for p in (self.root / "dist").iterdir()], [self.archive.name])
        with tarfile.open(self.archive) as t:
            self.assertIn(f"{NAME}/cacheops", t.getnames())

    def test_stops_when_tar_or_gzip_fails(self):
        for tool in ("tar", "gzip"):
            with self.subTest(tool):
                fake = self.root / "fake" / tool
                self.script(fake, "echo partial\nexit 2")
                r = self.package()
                fake.unlink()
                self.assertNotEqual(r.returncode, 0)
                self.assertFalse(self.archive.exists())


if __name__ == "__main__":
    unittest.main()
