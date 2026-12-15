"""Run with python packaging/test_release.py on any development host."""

import hashlib
from pathlib import Path
import runpy
import tempfile
import unittest

module = runpy.run_path(str(Path(__file__).with_name("verify-release.py")))


class ReleaseTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.folder = Path(temp.name)
        self.tag = "v1.1.0-rc.1"
        self.names = module["artifacts"](self.tag)
        for name in self.names:
            data = name.encode()
            (self.folder / name).write_bytes(data)
            (self.folder / (name + ".sha256")).write_text(
                f"{hashlib.sha256(data).hexdigest()}  {name}\n", encoding="ascii"
            )

    def verify(self):
        module["verify"](self.tag, self.folder)

    def test_exact_inventory(self):
        self.verify()
        lines = (self.folder / "SHA256SUMS.txt").read_text().splitlines()
        self.assertEqual(7, len(lines))
        self.assertEqual(self.names, [line[66:] for line in lines])
        self.assertIn("openmix_1.1.0~rc.1_amd64.deb", self.names)

    def test_rejects_debug_symbols(self):
        (self.folder / "untracked.wixpdb").write_text("debug")
        with self.assertRaises(ValueError):
            self.verify()

    def test_rejects_missing_installer(self):
        (self.folder / self.names[0]).unlink()
        with self.assertRaises(ValueError):
            self.verify()

    def test_rejects_mismatch(self):
        (self.folder / self.names[0]).write_text("different")
        with self.assertRaises(ValueError):
            self.verify()

    def test_rejects_duplicate_lines(self):
        checksum = self.folder / (self.names[0] + ".sha256")
        checksum.write_text(checksum.read_text() * 2)
        with self.assertRaises(ValueError):
            self.verify()


if __name__ == "__main__":
    unittest.main()
