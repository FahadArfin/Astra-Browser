import os
import unittest
from unittest.mock import Mock

from benchmarks.counters import METRIC_FIELDS, WindowsMetrics, _gpu_memory, _gpu_utilization


class GpuCountersTests(unittest.TestCase):
    def test_same_engine_adds_owned_processes_but_other_engines_and_pids_stay_separate(self):
        rows = [
            ("pid_10_luid_0x0_0x1_phys_0_eng_2_engtype_VideoDecode", 23.0),
            ("pid_11_luid_0x0_0x1_phys_0_eng_2_engtype_Video Decode", 17.0),
            ("pid_10_luid_0x0_0x2_phys_0_eng_2_engtype_VideoDecode", 18.0),
            ("pid_10_luid_0x0_0x1_phys_1_eng_2_engtype_VideoDecode", 31.0),
            ("pid_11_luid_0x0_0x1_phys_0_eng_0_engtype_3D", 45.0),
            ("pid_101_luid_0x0_0x1_phys_0_eng_2_engtype_VideoDecode", 60.0),
        ]
        self.assertEqual(
            _gpu_utilization(rows, {10, 11}),
            {"gpu_percent": 45.0, "video_decode_percent": 40.0, "video_codec_percent": None},
        )

    def test_combined_codec_activity_does_not_count_as_decoder_only(self):
        rows = [("pid_10_luid_0x0_0x1_phys_0_eng_7_engtype_Video Codec Engine", 35.0)]
        self.assertEqual(
            _gpu_utilization(rows, {10}),
            {"gpu_percent": 35.0, "video_decode_percent": None, "video_codec_percent": 35.0},
        )

    def test_missing_owned_rate_does_not_turn_into_a_zero(self):
        rows = [
            ("pid_10_luid_0x0_0x1_phys_0_eng_2_engtype_VideoDecode", None),
            ("pid_20_luid_0x0_0x1_phys_0_eng_2_engtype_VideoDecode", 45.0),
        ]
        self.assertEqual(
            _gpu_utilization(rows, {10}),
            {"gpu_percent": None, "video_decode_percent": None, "video_codec_percent": None},
        )
        self.assertEqual(
            _gpu_utilization(rows, {30}),
            {"gpu_percent": 0.0, "video_decode_percent": 0.0, "video_codec_percent": None},
        )

    def test_gpu_memory_reports_only_one_copy_of_an_attributable_allocation(self):
        rows = [
            ("pid_10_luid_0x0_0x1_phys_0", 2**35),
            ("pid_11_luid_0x0_0x1_phys_0", 2**34),
            ("pid_12_luid_0x0_0x1_phys_0", 0),
            ("pid_101_luid_0x0_0x1_phys_0", 2**36),
        ]
        self.assertEqual(_gpu_memory(rows, {10, 11}), (None, 2**35))
        self.assertEqual(_gpu_memory(rows, {10, 12}), (2**35, 2**35))
        self.assertEqual(_gpu_memory(rows, {99}), (0, 0))

    def test_failed_gpu_memory_reads_are_unavailable(self):
        invalid_row = ("pid_10_luid_0x0_0x1_phys_0", None)
        invalid_name = ("pid_10_new_unrecognized_instance_type", 0)
        self.assertEqual(_gpu_memory(None, {10}), (None, None))
        self.assertEqual(_gpu_memory([invalid_row], {10}), (None, None))
        self.assertEqual(_gpu_memory([invalid_name], {10}), (None, None))


class WindowsMetricsTests(unittest.TestCase):
    def test_missing_process_memory_marks_aggregate_incomplete(self):
        metrics = WindowsMetrics.__new__(WindowsMetrics)
        metrics._process_memory = Mock(side_effect=[(123, 456), (None, 234)])
        metrics._gpu = Mock()
        metrics._gpu.sample.return_value = {}

        sample = metrics.sample([20, 10, 20])

        self.assertEqual(sample["process_count"], 2)
        self.assertEqual(sample["private_commit_bytes"], 690)
        self.assertEqual(sample["private_commit_processes_sampled"], 2)
        self.assertIsNone(sample["private_ws_bytes"])
        self.assertEqual(sample["private_ws_processes_sampled"], 1)
        self.assertIsNone(sample["unique_tree_ws_bytes"])
        metrics._gpu.sample.assert_called_once_with({10, 20})

    @unittest.skipUnless(os.name == "nt", "Requires native Windows counters")
    def test_reads_private_commit_for_this_test_process(self):
        with WindowsMetrics() as metrics:
            sample = metrics.sample([os.getpid(), os.getpid()])

        self.assertEqual(set(sample), set(METRIC_FIELDS))
        self.assertEqual(sample["process_count"], 1)
        self.assertGreater(sample["private_commit_bytes"], 0)
        self.assertEqual(sample["private_commit_processes_sampled"], 1)
        if sample["private_ws_processes_sampled"] == 1:
            self.assertGreater(sample["private_ws_bytes"], 0)
        self.assertIsNone(sample["gpu_percent"])
        self.assertIsNone(sample["video_decode_percent"])
        self.assertIsNone(sample["video_codec_percent"])


if __name__ == "__main__":
    unittest.main()
