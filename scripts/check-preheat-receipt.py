#!/usr/bin/env python3
"""Exercise the external preheat reconnect path with a deterministic source."""

from contextlib import contextmanager
from unittest import TestCase, main

from run_external_preheat import ReceiptUnavailable, source_session


class SourceReceipt(TestCase):
    def test_lost_commit_receipt_replays_without_posting_again(self):
        receipts = {}
        ledger = []
        connections = []
        acknowledgements = []

        @contextmanager
        def connect():
            connections.append("open")

            def exchange(message, notify):
                key = (message["job"], message["minute"])
                replayed = key in receipts
                if not replayed:
                    ledger.append(message["quantity"])
                    receipts[key] = sum(ledger)
                notify()
                return {"minute": key[1], "observed": receipts[key], "replayed": replayed}

            try:
                yield exchange
            finally:
                connections.append("closed")

        message = {"job": "acceptance", "minute": 3, "quantity": 10}
        with source_session(connect) as write:
            receipt, retried = write(message, lambda: acknowledgements.append(3), drop_receipt=True)
            self.assertTrue(retried)
            self.assertEqual(receipt, {"minute": 3, "observed": 10, "replayed": True})
        self.assertEqual(ledger, [10])
        self.assertEqual(acknowledgements, [3])
        self.assertEqual(connections, ["open", "closed", "open", "closed"])

    def test_unavailable_readback_cannot_return_a_receipt(self):
        @contextmanager
        def unavailable():
            def exchange(_message, notify):
                notify()
                raise ReceiptUnavailable("Readback is still unavailable")

            yield exchange

        with source_session(unavailable) as write, self.assertRaises(ReceiptUnavailable):
            write({"job": "acceptance", "minute": 3}, lambda: None)


if __name__ == "__main__":
    main()
