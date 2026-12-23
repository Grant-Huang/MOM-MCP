import sqlite3
import unittest
from unittest.mock import patch

import wake_s14 as w


class SafetyWake(unittest.TestCase):
    def setUp(self):
        self.db = sqlite3.connect(":memory:")
        self.addCleanup(self.db.close)
        self.db.execute("CREATE TABLE local(key TEXT PRIMARY KEY,value TEXT)")
        self.entries = [dict(id=i, created_at="a", updated_at="a", body=str(i),
                             author_association="OWNER", user={"type": "User"}) for i in w.PINS]
        self.enterContext(patch.object(w.r, "utc", return_value=w.END-100))
        self.enterContext(patch.object(w.r.b, "digest", side_effect=lambda x: w.PINS[int(x)]))
        self.enterContext(patch.object(w.r, "gh", side_effect=lambda path, pages=False:
            self.entries if pages else dict(state="open", body=str(max(w.PINS)))))
        self.enterContext(patch.object(w.r, "verify_local"))
        self.run_cli = self.enterContext(patch.object(w.subprocess, "run"))
        self.run_cli.return_value.returncode = 0
        self.run_cli.return_value.stderr = b""

    def test_once(self):
        w.deliver(self.db, "fixture")
        self.assertIn("--resume", self.run_cli.call_args.args[0])
        with self.assertRaises(w.r.Stop):
            w.deliver(self.db, "fixture")
        self.run_cli.assert_called_once()

    def test_warning_reserves(self):
        self.run_cli.return_value.stderr = b"warning"
        for _ in range(2):
            with self.assertRaises(w.r.Stop):
                w.deliver(self.db, "fixture")
        self.run_cli.assert_called_once()

    def test_changed(self):
        self.entries[-1]["updated_at"] = "b"
        with self.assertRaises(w.r.Stop):
            w.check()

    def test_new_activity(self):
        self.entries.append(dict(id=1, created_at="2026-12-23T22:24:00Z"))
        with self.assertRaises(w.r.Stop):
            w.check()

    def test_expiry(self):
        with patch.object(w.r, "utc", return_value=w.END), self.assertRaises(w.r.Stop):
            w.check()

    def test_old_binding(self):
        w.r.set_local(self.db, "bindings", [dict(revoked=False, expires=w.END)])
        self.db.commit()
        with self.assertRaises(w.r.Stop):
            w.deliver(self.db, "fixture")
        self.run_cli.assert_not_called()
