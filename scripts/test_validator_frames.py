import unittest

from validator_frames import frame_oracle


class FrameOracleTests(unittest.TestCase):
    def test_only_completed_frames_before_log_truncation_are_verified(self):
        frames = [
            dict(index=0, parent=None, depth=1, program="A", succeeded=True,
                 inclusive_cu=60, exclusive_cu=50, entry_remaining_cu=100),
            dict(index=1, parent=0, depth=2, program="B", succeeded=True,
                 inclusive_cu=10, exclusive_cu=10, entry_remaining_cu=80),
        ]
        logs = ["Program A invoke [1]", "Program B invoke [2]",
                "Program B consumed 2 of 80 compute units", "Program B success",
                "Log truncated", "Program A consumed 500 of 100 compute units", "Program A success"]
        observed = frame_oracle(frames, logs, 65536, 60)
        self.assertEqual(observed["differences"], [])
        self.assertEqual(observed["unverified_tree_frames"], [0])
        self.assertEqual(observed["entry_checked"], 1)
        self.assertEqual(observed["inclusive_checked"], 1)
        self.assertEqual(observed["frames"][1]["stock_exclusive_cu"], 10)
        frames[1]["entry_remaining_cu"] += 1
        self.assertEqual(frame_oracle(frames, logs, 65536, 60)["differences"],
                         ["frame 1 entry meter differs"])
