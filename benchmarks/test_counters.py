import os
import unittest
from unittest.mock import Mock

from benchmarks.counters import (
    METRIC_FIELDS,
    WindowsMetrics,
    _gpu_3d_utilization,
    _gpu_memory,
    _gpu_utilization,
)


class GpuCountersTests(unittest.TestCase):
    def test_scoped_3d_rate_adds_clients_on_the_same_engine(self):
        rows = [
            ("pid_10_luid_0x0_0x1_phys_0_eng_0_engtype_3D", 18.0),
            ("pid_11_LUID_0X0_0X1_PHYS_0_ENG_0_engtype_3D", 15.0),
            ("pid_10_luid_0x0_0x2_phys_0_eng_0_engtype_3D", 21.0),
            ("pid_11_luid_0x0_0x1_phys_1_eng_0_engtype_3D", 20.0),
            ("pid_10_luid_0x0_0x1_phys_0_eng_1_engtype_3D", 19.0),
            ("pid_10_luid_0x0_0x1_phys_0_eng_2_engtype_Copy", 60.0),
            ("pid_101_luid_0x0_0x1_phys_0_eng_0_engtype_3D", 50.0),
        ]
        self.assertEqual(_gpu_3d_utilization(rows, {10, 11}), 33.0)
        self.assertIsNone(_gpu_3d_utilization(rows, {12}))

    def test_scoped_3d_rate_stays_unavailable_for_an_invalid_owned_3d_instance(self):
        rows = [("pid_10_luid_0x0_0x1_phys_0_eng_0_engtype_3D", 18.0)]
        for invalid in (None, 101.0):
            with self.subTest(invalid=invalid):
                incomplete = rows + [("pid_11_luid_0x0_0x1_phys_0_eng_0_engtype_3D", invalid)]
                self.assertIsNone(_gpu_3d_utilization(incomplete, {10, 11}))
                self.assertEqual(_gpu_3d_utilization(incomplete, {10}), 18.0)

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

    def test_decode_coverage_from_another_adapter_cannot_supply_a_zero(self):
        owned_codec = ("pid_10_luid_0x0_0x1_phys_0_eng_7_engtype_VideoCodec", 35.0)
        for adapter in ("luid_0x0_0x2_phys_0", "luid_0x0_0x1_phys_1"):
            with self.subTest(adapter=adapter):
                other_decoder = (f"pid_20_{adapter}_eng_2_engtype_VideoDecode", 45.0)
                self.assertEqual(
                    _gpu_utilization([owned_codec, other_decoder], {10}),
                    {"gpu_percent": 35.0, "video_decode_percent": None, "video_codec_percent": 35.0},
                )

    def test_decoder_coverage_is_required_for_each_owned_adapter(self):
        rows = [
            ("pid_10_luid_0x0_0x1_phys_0_eng_2_engtype_VideoDecode", 25.0),
            ("pid_10_luid_0x0_0x2_phys_0_eng_7_engtype_VideoCodec", 40.0),
        ]
        self.assertIsNone(_gpu_utilization(rows, {10})["video_decode_percent"])

        # An unrelated process establishes that this node exposes the counter.
        rows.append(("pid_20_luid_0x0_0x2_phys_0_eng_2_engtype_VideoDecode", 75.0))
        self.assertEqual(_gpu_utilization(rows, {10})["video_decode_percent"], 25.0)
        self.assertEqual(_gpu_utilization(rows[1:], {10})["video_decode_percent"], 0.0)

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

    def test_incomplete_gpu_memory_keeps_positive_owned_lower_bound(self):
        rows = [
            ("pid_10_luid_0x0_0x1_phys_0", 2**35),
            ("pid_101_luid_0x0_0x1_phys_0", 2**36),
        ]
        invalid_rows = [
            ("pid_11_luid_0x0_0x2_phys_0", None),
            ("pid_11_new_unrecognized_instance_type", 2**37),
        ]
        for invalid in invalid_rows:
            for order in ([invalid, *rows], [*rows, invalid]):
                with self.subTest(order=order):
                    self.assertEqual(_gpu_memory(order, {10, 11}), (None, 2**35))

    def test_incomplete_gpu_memory_without_positive_owned_reading_is_unavailable(self):
        rows = [
            ("pid_10_luid_0x0_0x1_phys_0", None),
            ("pid_11_luid_0x0_0x1_phys_0", 0),
            ("pid_101_luid_0x0_0x1_phys_0", 2**35),
        ]
        self.assertEqual(_gpu_memory(rows, {10, 11}), (None, None))
        self.assertEqual(_gpu_memory(rows, {11}), (0, 0))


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
        self.assertEqual(sample["unique_tree_ws_lower_bound_bytes"], 123)
        metrics._gpu.sample.assert_called_once_with({10, 20})

    def test_tree_lower_bound_needs_a_readable_private_working_set(self):
        metrics = WindowsMetrics.__new__(WindowsMetrics)
        metrics._process_memory = Mock(side_effect=[(None, 456), (0, 234)])
        metrics._gpu = Mock()
        metrics._gpu.sample.return_value = {}

        self.assertIsNone(metrics.sample([10])["unique_tree_ws_lower_bound_bytes"])
        self.assertEqual(metrics.sample([20])["unique_tree_ws_lower_bound_bytes"], 0)

    def test_reused_pid_outside_job_cannot_contribute_process_memory(self):
        metrics = WindowsMetrics.__new__(WindowsMetrics)
        metrics._kernel = Mock()
        metrics._kernel.OpenProcess.return_value = 200
        metrics._gpu = Mock()
        metrics._gpu.sample.return_value = {}

        for query_succeeded in (True, False):
            with self.subTest(query_succeeded=query_succeeded):
                metrics._kernel.reset_mock()
                metrics._kernel.IsProcessInJob.return_value = query_succeeded

                sample = metrics.sample([10], job_handle=300)

                metrics._kernel.IsProcessInJob.assert_called_once()
                self.assertEqual(metrics._kernel.IsProcessInJob.call_args.args[:2], (200, 300))
                metrics._kernel.K32GetProcessMemoryInfo.assert_not_called()
                metrics._kernel.CloseHandle.assert_called_once_with(200)
                self.assertIsNone(sample["private_commit_bytes"])
                self.assertIsNone(sample["unique_tree_ws_lower_bound_bytes"])

    def test_job_member_contributes_to_private_memory(self):
        metrics = WindowsMetrics.__new__(WindowsMetrics)
        metrics._kernel = Mock()
        metrics._kernel.OpenProcess.return_value = 200
        metrics._gpu = Mock()
        metrics._gpu.sample.return_value = {}

        def confirm_membership(_process, _job, member):
            member._obj.value = 1
            return True

        def read_memory(_process, counters, _size):
            counters._obj.private_working_set_size = 4096
            counters._obj.private_usage = 8192
            return True

        metrics._kernel.IsProcessInJob.side_effect = confirm_membership
        metrics._kernel.K32GetProcessMemoryInfo.side_effect = read_memory

        sample = metrics.sample([10, 10], job_handle=300)

        self.assertEqual(sample["process_count"], 1)
        self.assertEqual(sample["private_ws_bytes"], 4096)
        self.assertEqual(sample["unique_tree_ws_lower_bound_bytes"], 4096)
        self.assertIsNone(sample["unique_tree_ws_bytes"])
        self.assertEqual(sample["private_commit_bytes"], 8192)
        metrics._kernel.CloseHandle.assert_called_once_with(200)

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
