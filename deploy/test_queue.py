import json
import unittest
from datetime import datetime, timezone
from unittest.mock import Mock, patch

import monitor
import rollout


class QueueTests(unittest.TestCase):
    def test_backlog_and_replacement(self):
        state, initial = monitor.queue_transition({}, 1, {}, 0)
        self.assertEqual(len(initial), 1)
        self.assertIn("Unresolved", initial[0])
        state, alerts = monitor.queue_transition(state, 1, {"300": 1}, 0)
        self.assertIn("New failure", alerts[0])
        state, quiet = monitor.queue_transition(state, 1, {}, 0)
        self.assertFalse(quiet)
        state, quiet = monitor.queue_transition(state, 1, {"300": 1}, 0)
        self.assertFalse(quiet)
        state, alerts = monitor.queue_transition(state, 3, {"300": 3}, 0)
        self.assertIn("2 new failures", alerts[0])
        self.assertIn("approximately 3", alerts[1])

    def test_confirm_empty(self):
        state = {"pending": 2}
        for depth in [0, 2, 0]:
            state, texts = monitor.queue_transition(state, depth, {}, 0)
            self.assertFalse(texts)
        state, texts = monitor.queue_transition(state, 0, {}, 0)
        self.assertIn("Queue cleared", texts[0])
        self.assertFalse(monitor.queue_transition(state, 0, {}, 0)[1])

    def test_poll(self):
        post = Mock()
        sqs, cw, ssm = Mock(), Mock(), Mock()
        prior = {"tick": 99000, "pending": 1}
        ssm.get_parameter.return_value = {"Parameter": {"Value": json.dumps(prior)}}
        args = (sqs, cw, ssm, "https://sqs.example/queue")
        self.assertTrue(monitor.poll_queue(*args, 99010, post)["duplicate"])
        sqs.get_queue_attributes.return_value = {"Attributes": dict(zip(monitor.COUNTS, ["0", "1", "1"]))}
        cw.get_metric_statistics.return_value = {"Datapoints": [
            {"Timestamp": datetime.fromtimestamp(99000, timezone.utc), "Sum": 1}]}
        post.side_effect = RuntimeError("offline")
        with self.assertRaises(RuntimeError):
            monitor.poll_queue(*args, 99300, post)
        ssm.put_parameter.assert_not_called()
        post.side_effect = None
        self.assertEqual(monitor.poll_queue(*args, 99300, post)["depth"], 2)
        self.assertIn("New failure", post.call_args.args[0])
        self.assertEqual(json.loads(ssm.put_parameter.call_args.kwargs["Value"])["sent"], {"99000": 1})

    def test_gate(self):
        with patch("rollout.subprocess.check_output") as output:
            for rows in [[], [{"head_sha":"wrong","conclusion":"success"}],
                         [{"head_sha":"a","conclusion":None}], [{"head_sha":"a","conclusion":"failure"}]]:
                output.return_value = json.dumps({"workflow_runs": rows})
                with self.assertRaises(RuntimeError):
                    rollout.require_green("a")
            output.return_value = json.dumps({"workflow_runs":[{"head_sha":"a","conclusion":"success"}]})
            rollout.require_green("a")

    def test_drill(self):
        sent = []
        monitor.queue_drill(sent.append)
        self.assertEqual(len(sent), 2)
        self.assertTrue(all(item.startswith("TEST ONLY · Promptlist") for item in sent))
        self.assertIn("Queue cleared", sent[1])
