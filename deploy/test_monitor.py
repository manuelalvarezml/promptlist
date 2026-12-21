import unittest
import monitor


class Alerts(unittest.TestCase):
    def test_transitions(self):
        messages = []
        for before, after in [([], []), ([], ["job"]), (["job"], ["job"]), (["job"], [])]:
            monitor.transition(before, after, messages.append)
        self.assertEqual(messages, ["Promptlist failure: job", "Promptlist recovery: job"])


class Probes(unittest.TestCase):
    def test_session_free_checks_and_daily_limit(self):
        from unittest.mock import MagicMock, patch
        from datetime import datetime, timezone

        aws = MagicMock()
        client = aws.client.return_value
        client.get_metric_statistics.return_value = {"Datapoints": []}
        client.get_paginator.return_value.paginate.return_value = []
        with patch.dict(monitor.os.environ, STATE_TABLE="state"), patch.object(
                monitor.http, "build_opener") as build:
            page = build.return_value.open
            for day, item, expected in [
                (20807, {"used": {"N": "99"}}, []),
                (20807, {"used": {"N": "100"}}, ["anonymous session limit"]),
                (20808, {}, []),
            ]:
                page.reset_mock()
                page.return_value.__enter__.return_value.read.side_effect = [
                    b"ok", b"<title>Promptlist / Privacy</title>"]
                client.get_item.return_value = {"Item": item} if item else {}
                now = datetime.fromtimestamp(day * 86400, timezone.utc)
                self.assertEqual(monitor.observe(aws, now), expected)
                self.assertEqual([c.args[0] for c in page.call_args_list], [
                    "https://promptlist.lat/health", "https://promptlist.lat/privacy"])
                self.assertIsNone(build.call_args.args[0].redirect_request())
                self.assertEqual(client.get_item.call_args.kwargs["Key"]["sk"]["S"],
                                 f"anonymous#{day}")
