#!/usr/bin/env python3
"""Customer tables: nothing is guessed, dropped rows are counted, and unknown numbers stay visible."""

import tempfile
import unittest
from pathlib import Path

from customer_files import clean, draft, read_table

HEADER = ["设备", "开始", "分钟", "电话"]
KNOWN = {"equipment": {"M-1", "M-2"}}


def describe(**changes):
    return {"id": "stops", "label": "停机记录", "exported_at": "2026-12-25T08:00:00+08:00", "utc_offset": "+08:00", "columns": {
        "设备": {"name": "equipment_id", "type": "string", "meaning": "设备编号", "object": "equipment", "aliases": {"三号机": "M-1"}},
        "开始": {"name": "started_at", "type": "datetime", "meaning": "开始时间"},
        "分钟": {"name": "minutes", "type": "number", "unit": "分钟", "meaning": "停机时长"}}, **changes}


def rows(*cells):
    return list(enumerate(cells, 2))


class CustomerFiles(unittest.TestCase):
    def test_links_cleans_and_keeps_only_described_columns(self):
        found = clean(describe(), HEADER, rows(
            ["三号机", "2026/12/01 22:35", "1,042", "138"], ["M-9", "2026-12-01 23:00:05", "", ""], ["合计", "", "1042", ""]), KNOWN)
        self.assertEqual(found["rows"], [
            {"equipment_id": "M-1", "started_at": "2026-12-01T22:35:00+08:00", "minutes": 1042},
            {"equipment_id": "M-9", "started_at": "2026-12-01T23:00:05+08:00", "minutes": None}])
        self.assertEqual(found["cleaning"], [{"rule": "drop_total_rows", "path": "items", "removed": 1}])
        self.assertEqual(found["unmapped"], [{"field": "items.equipment_id", "values": ["M-9"]}])
        self.assertNotIn("138", str(found))

    def test_unreadable_cells_stop_the_import_and_name_the_row(self):
        for cell, column in (("42分钟", 2), ("约30", 2), ("昨天 22:35", 1), ("2026-12-01", 1)):
            row = ["M-1", "2026-12-01 22:35", "1", ""]
            row[column] = cell
            with self.assertRaisesRegex(RuntimeError, "row 2"):
                clean(describe(), HEADER, rows(row), KNOWN)
        with self.assertRaisesRegex(RuntimeError, "utc_offset"):
            clean(describe(utc_offset=""), HEADER, rows(["M-1", "2026-12-01 22:35", "1", ""]), KNOWN)

    def test_a_wrong_description_is_refused(self):
        columns = describe()["columns"]
        wrong = [{"id": "../x"}, {"label": ""}, {"exported_at": "2026-12-25"}, {"columns": {}}, {"columns": {"没有": columns["分钟"]}},
                 {"columns": {"分钟": {**columns["分钟"], "meaning": ""}}},
                 {"columns": {"设备": {**columns["设备"], "aliases": {"三号机": "M-7"}}}},
                 {"columns": {"设备": {**columns["设备"], "object": "customer"}}}]
        for change in wrong:
            with self.assertRaises(Exception, msg=change):
                clean(describe(**change), HEADER, rows(["M-1", "2026-12-01 22:35", "1", ""]), KNOWN)

    def test_reads_a_spreadsheet_export_and_drafts_its_description(self):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder, "x.csv")
            path.write_text("\ufeff设备,分钟\nM-1,\"1,042\"\n\n合计,1042\n", encoding="utf-8")
            header, body = read_table(path)
            self.assertEqual((header, len(body)), (["设备", "分钟"], 2))
            self.assertEqual([column["type"] for column in draft(path)["columns"].values()], ["string", "number"])
            path.write_text("设备,设备\nM-1,1\n", encoding="utf-8")
            with self.assertRaises(RuntimeError):
                read_table(path)


if __name__ == "__main__":
    unittest.main()
