#!/usr/bin/env python3
"""Importing metric checks: only what still matches the live card is accepted, and only once."""

import copy
import unittest

from evidence_alignment import import_file

OPERATION = "mes.equipment.read_state_intervals"
FIELD = {"name": "items.state", "type": "string", "meaning": "设备状态", "nullable": True, "null_means": "缺少证据"}
CARD = {
    "binding": {"id": "line-A"}, "source": {"mapping_version": "v1"},
    "evidence": {"operations": [OPERATION]},
    "operations": [{"id": OPERATION, "fields": [FIELD]}, {"id": "mes.lean.read_overview", "fields": [FIELD]}],
}
ROW = {
    "record_id": "0f1c-1", "operation": OPERATION, "field": "items.state", "metric": "停机时长",
    "definition": "只算故障和维修", "status": "confirmed", "binding": "line-A", "mapping_version": "v1",
    "field_definition": {"name": "items.state", "type": "string", "meaning": "设备状态"},
    "confirmed_by": "FDE-7", "confirmed_at": "2026-12-25T08:00:00.000Z",
}


def bring(records, *rows):
    return import_file(CARD, records, {"format": "agentpod-metric-checks", "version": 1, "records": list(rows)})


class ImportTest(unittest.TestCase):
    def test_adds_once_with_the_live_definition_and_the_original_time(self):
        records, result = bring([], ROW)
        self.assertEqual(result, {"added": ["停机时长"], "unchanged": [], "rejected": []})
        self.assertEqual(records[0]["field_definition"], FIELD)
        self.assertEqual(records[0]["confirmed_at"], "2026-12-25T08:00:00+00:00")
        again, result = bring(records, ROW)
        self.assertEqual((again, result["unchanged"]), (records, ["停机时长"]))

    def test_a_changed_check_is_a_new_version_and_an_old_export_cannot_undo_it(self):
        records, _ = bring([], ROW)
        later = {**ROW, "status": "mismatch", "confirmed_at": "2026-12-26T08:00:00.000Z"}
        records, _ = bring(records, later)
        self.assertEqual([(row["version"], row["status"]) for row in records], [(1, "confirmed"), (2, "mismatch")])
        self.assertEqual(bring(records, ROW)[1]["rejected"][0]["reason"], "a newer check is already on file")

    def test_rejects_what_no_longer_holds_and_keeps_the_rest(self):
        wrong = [
            {"binding": "line-B"}, {"mapping_version": "v0"}, {"operation": "mes.lean.read_overview"},
            {"field": "items.none"}, {"field_definition": {**ROW["field_definition"], "meaning": "别的含义"}},
            {"status": "stale"}, {"record_id": "../x"}, {"definition": ""}, {"confirmed_at": "昨天"}, {"confirmed_by": None},
        ]
        before = copy.deepcopy(CARD)
        records, result = bring([], *({**ROW, **change} for change in wrong), "x", ROW)
        self.assertEqual(len(result["rejected"]), len(wrong) + 1)
        self.assertEqual((len(records), result["added"], CARD), (1, ["停机时长"], before))

    def test_refuses_other_files(self):
        for exported in ([], {"format": "agentpod-knowledge", "version": 1, "records": []}, {"format": "agentpod-metric-checks", "version": 2, "records": []}):
            with self.assertRaises(Exception):
                import_file(CARD, [], exported)


if __name__ == "__main__":
    unittest.main()
