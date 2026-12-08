"""Summarize Oracle job stage logs without copying source or wallet data."""

import argparse
import json
import sys


STAGES = {
    "indexed", "queued", "api_start", "api_done", "prepared",
    "stake_wait", "send_started", "signer_accepted", "journal_confirmed",
}


def _duration(events, first, last):
    if first not in events or last not in events:
        return None
    duration = events[last] - events[first]
    return duration if duration >= 0 else None


def summarize(lines):
    jobs = {}
    for line in lines:
        try:
            item = json.loads(line)
        except (ValueError, TypeError):
            continue
        if not isinstance(item, dict) or item.get("event") != "oracle_job_stage":
            continue
        job_id = item.get("job_id")
        stage = item.get("stage")
        at = item.get("timestamp_ms")
        if not isinstance(job_id, str) or not job_id or stage not in STAGES:
            continue
        if not isinstance(at, int) or isinstance(at, bool) or at < 0:
            continue
        job = jobs.setdefault(job_id, {"events": {}, "timeline": {}, "transactions": {}})
        job["events"].setdefault(stage, at)
        job["timeline"].setdefault(stage, []).append(at)
        txid = item.get("txid")
        if isinstance(txid, str) and txid and stage in {
            "send_started", "signer_accepted", "journal_confirmed"
        }:
            job["transactions"].setdefault(txid, {})[stage] = at

    result = {}
    for job_id, job in sorted(jobs.items()):
        events = job["events"]
        summary = {"transactions": {}}
        pairs = {
            "discovery_ms": ("indexed", "queued"),
            "queue_wait_ms": ("queued", "api_start"),
            "api_ms": ("api_start", "api_done"),
            "preparation_ms": ("api_done", "prepared"),
            "stake_wait_ms": ("stake_wait", "send_started"),
        }
        for key, (start, end) in pairs.items():
            if key == "stake_wait_ms":
                waits = job["timeline"].get("stake_wait", [])
                sends = job["timeline"].get("send_started", [])
                value = next((send - waits[0] for send in sends if waits and send >= waits[0]), None)
            else:
                value = _duration(events, start, end)
            if value is not None:
                summary[key] = value
        for txid, transaction in sorted(job["transactions"].items()):
            tx_summary = {}
            for key, start, end in (
                ("dag_ms", "send_started", "signer_accepted"),
                ("confirm_ms", "signer_accepted", "journal_confirmed"),
            ):
                value = _duration(transaction, start, end)
                if value is not None:
                    tx_summary[key] = value
            summary["transactions"][txid] = tx_summary
        result[job_id] = summary
    return {"jobs": result}


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("logfile", nargs="?", help="JSON-lines log; stdin by default")
    arguments = parser.parse_args(argv)
    if arguments.logfile:
        with open(arguments.logfile, encoding="utf-8") as source:
            report = summarize(source)
    else:
        report = summarize(sys.stdin)
    json.dump(report, sys.stdout, indent=2, sort_keys=True)
    sys.stdout.write("\n")


if __name__ == "__main__":
    main()
