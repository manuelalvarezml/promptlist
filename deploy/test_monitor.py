import unittest
import monitor


class Alerts(unittest.TestCase):
    def test_transitions(self):
        messages = []
        for before, after in [([], []), ([], ["job"]), (["job"], ["job"]), (["job"], [])]:
            monitor.transition(before, after, messages.append)
        self.assertEqual(messages, ["Promptlist failure: job", "Promptlist recovery: job"])
