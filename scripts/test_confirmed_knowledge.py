#!/usr/bin/env python3
"""Importing confirmed knowledge: complete rows only, once, and never back to an older text."""

import unittest

from confirmed_knowledge import MAX_ITEMS, import_file

ROW = {"id": "k-1", "kind": "metric", "title": "良品率", "content": "返工件不算良品", "scope": "全厂",
       "confirmedAt": "2026-12-25T08:00:00.000Z"}


def bring(items, *rows):
    return import_file(items, {"format": "agentpod-knowledge", "version": 1, "exportedAt": "x", "items": list(rows)})


class ImportTest(unittest.TestCase):
    def test_adds_once_then_updates(self):
        items, result = bring([], ROW)
        self.assertEqual(result["added"], ["良品率"])
        self.assertEqual(items[0]["confirmed_at"], "2026-12-25T08:00:00+00:00")
        self.assertEqual(bring(items, ROW), (items, {"added": [], "updated": [], "unchanged": ["良品率"], "rejected": []}))
        later = {**ROW, "content": "返工件单独统计", "confirmedAt": "2026-12-26T08:00:00.000Z"}
        items, result = bring(items, later)
        self.assertEqual((len(items), items[0]["content"], result["updated"]), (1, "返工件单独统计", ["良品率"]))
        self.assertEqual(bring(items, ROW)[1]["rejected"][0]["reason"], "a newer confirmation is already on file")

    def test_a_bad_row_does_not_hold_back_the_others(self):
        wrong = [{"kind": "note"}, {"id": "../x"}, {"content": "x" * 481}, {"scope": " "}, {"title": None},
                 {"confirmedAt": None}, {"confirmedAt": "2026-12-25T08:00:00"}]
        items, result = bring([], *({**ROW, **change} for change in wrong), "x", ROW)
        self.assertEqual((len(items), len(result["rejected"])), (1, len(wrong) + 1))

    def test_stops_at_the_limit_but_still_updates(self):
        full, _ = bring([], *({**ROW, "id": f"k-{n}"} for n in range(MAX_ITEMS)))
        _, result = bring(full, {**ROW, "id": "one-more"}, {**ROW, "content": "新说法"})
        self.assertEqual((len(result["rejected"]), result["updated"]), (1, ["良品率"]))

    def test_refuses_other_files(self):
        for exported in ([], {"format": "agentpod-metric-checks", "version": 1, "items": []}):
            with self.assertRaises(Exception):
                import_file([], exported)


if __name__ == "__main__":
    unittest.main()
