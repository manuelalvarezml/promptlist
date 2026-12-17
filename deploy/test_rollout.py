import io
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
from zipfile import ZipFile

import rollout as r


class Release(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)
        archive = io.BytesIO()
        with ZipFile(archive, "w") as z:
            for name in ["bootstrap", "unexpected", *r.ASSETS]:
                z.writestr(name, b"old")
        self.old = archive.getvalue()
        self.live = dict.fromkeys(r.FUNCTIONS, self.old)
        self.writes = []
        mocks = patch.multiple(r, current=self.current, update=self.update,
                               urlopen=lambda *a, **kw: io.BytesIO(self.old),
                               smoke=lambda: None)
        mocks.start()
        self.addCleanup(mocks.stop)

    def current(self, name):
        return dict(hash=r.digest(self.live[name]), revision="rev", state="Active",
                    status="Successful", url="mock")

    def update(self, name, path, revision, expected):
        self.assertEqual(revision, "rev")
        self.assertEqual(r.digest(path.read_bytes()), expected)
        self.live[name] = path.read_bytes()
        self.writes.append(name)

    def test_release(self):
        r.rollout(self.folder, b"new")
        self.assertEqual(self.writes, list(r.FUNCTIONS))
        with ZipFile(io.BytesIO(self.live[r.FUNCTIONS[0]])) as z:
            self.assertEqual(set(z.namelist()), {"bootstrap", *r.ASSETS})
            self.assertEqual(z.read("bootstrap"), b"new")
            self.assertTrue(z.getinfo("bootstrap").external_attr >> 16 & 0o111)

    def test_unhealthy(self):
        with patch.object(r, "smoke", side_effect=RuntimeError), self.assertRaises(RuntimeError):
            r.rollout(self.folder, b"new")
        self.assertEqual(set(self.live.values()), {self.old})
        self.assertEqual(len(self.writes), 4)

    def test_partial_failure(self):
        def fail_api(name, *args):
            if name == "promptlist-api":
                raise RuntimeError
            self.update(name, *args)
        with patch.object(r, "update", fail_api), self.assertRaises(RuntimeError):
            r.rollout(self.folder, b"new")
        self.assertEqual(set(self.live.values()), {self.old})

    def test_drift(self):
        self.live["promptlist-api"] = b"other"
        with self.assertRaises(RuntimeError):
            r.rollout(self.folder, b"new")
        self.assertFalse(self.writes)
