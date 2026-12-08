import io
import json
import unittest

from tools.latency_report import summarize


def stage(job, name, at, txid=None):
    value = {
        "event": "oracle_job_stage",
        "job_id": job,
        "stage": name,
        "timestamp_ms": at,
    }
    if txid is not None:
        value["txid"] = txid
    return json.dumps(value)


class LatencyReportTests(unittest.TestCase):
    def test_three_jobs_keep_api_scheduler_and_chain_time_separate(self):
        lines = [
            stage("a", "indexed", 1000),
            stage("b", "indexed", 1000),
            stage("c", "indexed", 1000),
            stage("a", "queued", 1100),
            stage("b", "queued", 1100),
            stage("c", "queued", 1100),
            stage("a", "api_start", 1200),
            stage("b", "api_start", 1250),
            stage("c", "api_start", 1300),
            stage("b", "api_done", 2250),
            stage("b", "prepared", 2300),
            stage("b", "send_started", 2350, "bb"),
            stage("b", "signer_accepted", 4350, "bb"),
            stage("b", "journal_confirmed", 4400, "bb"),
            stage("c", "api_done", 3300),
            stage("c", "prepared", 3350),
            stage("c", "stake_wait", 3400),
            stage("c", "send_started", 4450, "cc"),
            stage("c", "signer_accepted", 6450, "cc"),
            stage("c", "journal_confirmed", 6500, "cc"),
        ]
        report = summarize(io.StringIO("\n".join(lines)))
        self.assertEqual(report["jobs"]["a"]["queue_wait_ms"], 100)
        self.assertEqual(report["jobs"]["b"]["api_ms"], 1000)
        self.assertEqual(report["jobs"]["b"]["preparation_ms"], 50)
        self.assertEqual(report["jobs"]["b"]["transactions"]["bb"]["dag_ms"], 2000)
        self.assertEqual(report["jobs"]["c"]["stake_wait_ms"], 1050)
        self.assertEqual(report["jobs"]["c"]["transactions"]["cc"]["confirm_ms"], 50)
        self.assertNotIn("api_ms", report["jobs"]["a"])

    def test_ignores_non_stage_events_and_does_not_copy_payloads(self):
        lines = [
            json.dumps({"event": "oracle_main_error", "secret": "do-not-copy"}),
            json.dumps({"event": "oracle_job_stage", "job_id": "a", "stage": "indexed", "timestamp_ms": 1, "secret": "do-not-copy"}),
        ]
        report = summarize(io.StringIO("\n".join(lines)))
        self.assertNotIn("do-not-copy", json.dumps(report))

    def test_stake_wait_uses_the_later_send_of_the_same_job(self):
        lines = [
            stage("a", "send_started", 1000, "activation"),
            stage("a", "stake_wait", 2000, "receipt"),
            stage("a", "send_started", 2500, "receipt"),
        ]
        report = summarize(io.StringIO("\n".join(lines)))
        self.assertEqual(report["jobs"]["a"]["stake_wait_ms"], 500)


if __name__ == "__main__":
    unittest.main()
