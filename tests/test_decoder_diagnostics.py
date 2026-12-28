"""Offline checks of the decoder report's evidence and data boundaries."""

from collections import defaultdict
import json
from pathlib import Path
import queue
import sys
import unittest
from unittest.mock import Mock, patch


with patch.object(sys, "path", [str(Path(__file__).resolve().parent), *sys.path]):
    import decoder
    import hdr_playback


def player(name="D3D11VideoDecoder", platform=True):
    return {"kVideoDecoderName": name, "kIsPlatformVideoDecoder": platform}


def trial(**changes):
    return {
        "players": [player()],
        "visible": True,
        "size": [1920, 1080],
        "height": 1080,
        "frame_intervals": 239,
        "foreground": {"wall_seconds": 4, "speed": 1, "total_frames": 240, "dropped_frames": 0},
        "samples": [{"video_decode_percent": None, "video_codec_percent": 12}],
        **changes,
    }


def properties(**fields):
    return {
        "method": "Media.playerPropertiesChanged",
        "params": {"playerId": "private-id", "properties": [
            {"name": name, "value": value} for name, value in fields.items()
        ]},
    }


def messages(*entries):
    return {"method": "Media.playerMessagesLogged", "params": {
        "playerId": "private-id", "messages": [{"message": text} for text in entries],
    }}


class EvidenceTests(unittest.TestCase):
    def test_hardware_needs_video_engine_activity_even_with_texture_binding(self):
        for decode, codec, expected in [(5, None, True), (None, 2, True), (None, None, False),
                                        (0, 0, False), (0, None, False)]:
            with self.subTest(decode=decode, codec=codec):
                sample = {"video_decode_percent": decode, "video_codec_percent": codec,
                          "gpu_percent": 95}
                result = trial(samples=[sample], decoder_output_tags=["direct_texture_binding"])
                decoder.evidence(result)
                self.assertEqual(result["checks"]["decode_or_codec_activity"], expected)
                self.assertEqual(result["passed"], expected)

    def test_strict_evidence_requires_decode_only_activity_in_the_playback_window(self):
        for decode, codec, expected_activity, expected_pass in (
            (None, 12, "unavailable", False),
            (0, 12, "idle", False),
            (4, None, "active", True),
            (4, 12, "active", True),
        ):
            with self.subTest(decode=decode, codec=codec):
                result = trial(
                    require_video_decode_counter=True,
                    samples=[{"video_decode_percent": None, "video_codec_percent": None},
                             {"video_decode_percent": decode, "video_codec_percent": codec}],
                )
                decoder.evidence(result)
                self.assertEqual(result["video_engine_activity"]["decode"], expected_activity)
                self.assertEqual(result["video_engine_activity"]["codec"],
                                 "active" if codec else "unavailable")
                self.assertTrue(result["checks"]["decode_or_codec_activity"])
                self.assertEqual(result["checks"]["decode_only_activity"], expected_pass)
                self.assertEqual(result["passed"], expected_pass)

        result = trial(require_video_decode_counter=True, players=[player(platform=False)],
                       samples=[{"video_decode_percent": 4, "video_codec_percent": None}])
        decoder.evidence(result)
        self.assertTrue(result["checks"]["decode_only_activity"])
        self.assertFalse(result["passed"])

    def test_hardware_needs_one_unambiguous_platform_d3d11_player(self):
        for players in ([], [player(), player()], [player(platform=False)],
                        [player("D3D12VideoDecoder")], [player("MojoVideoDecoder")],
                        [{"kVideoDecoderName": "D3D11VideoDecoder"}]):
            with self.subTest(players=players):
                result = trial(players=players)
                decoder.evidence(result)
                self.assertFalse(result["checks"]["stable_d3d11_platform_decoder"])
                self.assertFalse(result["passed"])

    def test_control_requires_a_positive_software_identification(self):
        for name in ("Dav1dVideoDecoder", "VpxVideoDecoder", "FFmpegVideoDecoder"):
            with self.subTest(name=name):
                result = trial(mode="software-control", players=[player(name, False)], samples=[])
                decoder.evidence(result)
                self.assertEqual(result["checks"], {"frames": True, "stable_software_decoder": True})
                self.assertTrue(result["passed"])
                result["mode"] = "auto"
                decoder.evidence(result)
                self.assertFalse(result["passed"])
        software = player("FFmpegVideoDecoder", False)
        for players in ([], [player()], [player("FFmpegVideoDecoder")], [player("other", False)],
                        [software, software], [{**software, "changed": True}]):
            with self.subTest(players=players):
                result = trial(mode="software-control", players=players, samples=[])
                decoder.evidence(result)
                self.assertFalse(result["passed"])

    def test_both_modes_require_visible_progress_at_the_requested_size(self):
        for mode, selected in [("auto", player()), ("software-control", player("VpxVideoDecoder", False))]:
            for invalid in ({"visible": False}, {"size": [1280, 720]}, {"frame_intervals": 1},
                            {"speed": .1}, {"wall_seconds": 2}, {"dropped_frames": 240}):
                with self.subTest(mode=mode, invalid=invalid):
                    result = trial(mode=mode, players=[selected])
                    key = next(iter(invalid))
                    scope = result["foreground"] if key in result["foreground"] else result
                    scope.update(invalid)
                    decoder.evidence(result)
                    self.assertFalse(result["checks"]["frames"])
                    self.assertFalse(result["passed"])


class HDRTests(unittest.TestCase):
    def test_decoder_selection_and_general_display_range_cannot_prove_frame_format_or_video_range(self):
        samples = [
            {"display_range": "high", "video_dynamic_range": "unavailable",
             "frame": {"status": "observed", "format": None, "color": hdr_playback.FRAME_COLORS["pq"],
                       "timestamp_us": offset}}
            for offset in (1000, 2000)
        ]
        result = trial(
            foreground={"non_dropped_fps": 30}, graceful_exit=True,
            checks={"frames": True, "stable_d3d11_platform_decoder": True, "decode_or_codec_activity": True},
            samples=[], color_samples=samples, decoder_format_selections=["NV12", "P010LE"],
            video_track={"status": "not_reported"},
        )
        hdr_playback.assess(result, "pq", "high")
        self.assertTrue(result["accelerated_playback_passed"])
        self.assertTrue(result["decoded_color_playback_passed"])
        self.assertEqual(result["last_decoder_texture_selection"], "P010LE")
        self.assertIsNone(result["observed_playback_frame_format"])
        self.assertIsNone(result["reported_track_color_matches_fixture"])
        self.assertFalse(result["passed"])

        for sample in samples:
            sample["video_dynamic_range"] = "high"
            sample["frame"]["format"] = "I420P10"
        hdr_playback.assess(result, "pq", "high")
        self.assertTrue(result["passed"])
        samples[1]["video_dynamic_range"] = "standard"
        hdr_playback.assess(result, "pq", "high")
        self.assertEqual(result["display_capabilities"]["video_dynamic_range"], "changed")
        self.assertFalse(result["passed"])

        samples[1]["frame"]["timestamp_us"] = samples[0]["frame"]["timestamp_us"]
        hdr_playback.assess(result, "pq", None)
        self.assertFalse(result["decoded_color_playback_passed"])
        self.assertFalse(result["passed"])
        result["checks"]["decode_or_codec_activity"] = False
        hdr_playback.assess(result, "pq", None)
        self.assertFalse(result["accelerated_playback_passed"])


    def test_desktop_hdr_requires_headroom_and_a_consistent_pq_response(self):
        target = {"output": "display", "desktop_rect": [0, 0, 1920, 1080],
                  "desktop_mode": "hdr", "desktop_color_space": 12, "rotation": 3,
                  "adapter_luid": [0, 17], "bits_per_color": 10}

        def capture(middle, bright, white, **overrides):
            return {**target, "status": "sampled", "capture_format": "scRGB-fp16",
                    "samples": [[value] * 3 for value in (0, middle, bright, 0, white)],
                    **overrides}

        sdr = capture(.6, 2.5, 2.5)
        hdr = capture(1.25, 7.5, 2.5)
        for pq, decoded, expected, passed in (
            (hdr, True, "hdr_headroom_observed", True),
            (capture(4, 7.5, 2.5), True, "hdr_headroom_observed", False),
            (capture(.6, 7.5, 2.5), True, "hdr_headroom_observed", False),
            (capture(.6, 2.5, 2.5), True, "hdr_headroom_unconfirmed", False),
            (capture(.625, 3.125, 2.5), True, "hdr_headroom_unconfirmed", False),
            ({**hdr, "capture_format": "sRGB-bgra8"}, True, "inconclusive", False),
            ({**hdr, "output": "different-display"}, True, "inconclusive", False),
            ({**hdr, "rotation": 1}, True, "inconclusive", False),
            ({**hdr, "adapter_luid": [0, 18]}, True, "inconclusive", False),
            ({**hdr, "bits_per_color": 8}, True, "inconclusive", False),
            (capture(1.25, 7.5, 3.0), True, "inconclusive", False),
            (hdr, False, "inconclusive", False),
        ):
            with self.subTest(pq=pq, decoded=decoded):
                report = {"runs": {
                    "sdr": {"desktop_sample": sdr, "decoded_color_playback_passed": True},
                    "pq": {"desktop_sample": pq, "decoded_color_playback_passed": decoded},
                }}
                self.assertEqual(hdr_playback.assess_output(report, target), passed)
                self.assertEqual(report["composition_result"], expected)
                if expected == "hdr_headroom_observed":
                    self.assertEqual(report["pq_luminance_response"]["matches_fixture"], passed)

    def test_sdr_capture_requires_a_metadata_dependent_highlight(self):
        target = {"output": "display", "desktop_rect": [0, 0, 1920, 1080],
                  "desktop_mode": "sdr", "desktop_color_space": 0, "rotation": 1,
                  "adapter_luid": [0, 17], "bits_per_color": 8}

        def capture(middle, bright):
            return {**target, "status": "sampled", "capture_format": "sRGB-bgra8",
                    "samples": [[value] * 3 for value in (0, middle, bright, 0, 1)]}

        for middle, bright, control, expected, response in (
            (.26, .85, capture(.2, .5), "sdr_playback_observed", "metadata_response_observed"),
            (.26, .85, capture(.2, .84), "sdr_playback_observed", "metadata_response_unconfirmed"),
            (.26, .85, {}, "sdr_playback_observed", "unavailable"),
            (.85, .85, capture(.2, .5), "inconclusive", None),
            (.26, 1.2, capture(.2, .5), "inconclusive", None),
        ):
            with self.subTest(middle=middle, bright=bright, response=response):
                report = {"runs": {
                    "sdr": {"desktop_sample": capture(.2, 1), "decoded_color_playback_passed": True},
                    "pq": {"desktop_sample": capture(middle, bright),
                           "decoded_color_playback_passed": True},
                    hdr_playback.PQ_AS_SDR: {"desktop_sample": control,
                                             "decoded_color_playback_passed": True},
                }}
                self.assertEqual(hdr_playback.assess_output(report, target), response == "metadata_response_observed")
                self.assertEqual(report["composition_result"], expected)
                self.assertEqual(report.get("sdr_metadata_control", {}).get("status"), response)
                self.assertNotIn("pq_luminance_response", report)


class EventTests(unittest.TestCase):
    def test_track_color_requires_one_stable_track_and_omits_private_metadata(self):
        expected = {"primaries": "BT2020", "transfer": "SMPTEST2084",
                    "matrix": "BT2020_NCL", "range": "LIMITED"}
        track = {"codec": "av1", "color space": {**expected, "private": "private-value"}}
        players, color = {}, {}
        decoder.update_player(players, properties(kVideoTracks=json.dumps([track])), color)
        self.assertEqual(color, {"private-id": {"status": "reported", "color": expected}})
        self.assertEqual(list(players.values()), [{}])

        for ambiguous, status in (([track, track], "multiple_tracks"),
                                  ([{**track, "codec": "vp9"}], "unexpected_codec"),
                                  ([{**track, "color space": {**expected, "transfer": "private-value"}}],
                                   "incomplete_color")):
            with self.subTest(ambiguous=ambiguous):
                report = decoder.track_report(ambiguous)
                self.assertEqual(report["status"], status)
                self.assertNotIn("private-", json.dumps(report))
        changed = {**track, "color space": {**expected, "transfer": "BT709"}}
        decoder.update_player(players, properties(kVideoTracks=[changed]), color)
        decoder.update_player(players, properties(kVideoTracks=[track]), color)
        self.assertEqual(color, {"private-id": {"status": "changed"}})

    def test_frame_probe_retains_only_allowlisted_metadata(self):
        value = {"dynamic-range": "standard", "video-dynamic-range": "private-range",
                 "frame": {"format": "private-format", "color": {
                     "primaries": "bt2020", "transfer": "pq", "matrix": "private-matrix", "fullRange": 1},
                     "timestamp": 2_500_000, "url": "https://private.invalid"}, "other": "private-other"}
        sample = decoder.playback_color_probe({"result": {"result": {"value": value}}})
        self.assertEqual(sample, {"display_range": "standard", "video_dynamic_range": "unavailable",
                                  "frame": {"status": "observed", "format": None, "timestamp_us": 2_500_000,
                                            "color": {"primaries": "bt2020", "transfer": "pq", "matrix": None,
                                                      "full_range": None}}})
        self.assertEqual(decoder.playback_color_probe({})["frame"], {"status": "unavailable"})

    def test_change_is_sticky_even_if_the_original_value_returns(self):
        for changed in ({"kVideoDecoderName": "FFmpegVideoDecoder"}, {"kIsPlatformVideoDecoder": "false"}):
            with self.subTest(changed=changed):
                players = {}
                decoder.update_player(players, properties(**player(platform="true")))
                decoder.update_player(players, properties(**player()))
                self.assertEqual(list(players.values()), [player()])
                decoder.update_player(players, properties(**changed))
                decoder.update_player(players, properties(**player()))
                self.assertEqual(list(players.values()), [{**player(), "changed": True}])
                result = trial(players=list(players.values()))
                decoder.evidence(result)
                self.assertFalse(result["passed"])

    def test_texture_messages_must_match_fixed_tags(self):
        tags = set()
        bind = "D3DVideoDecoder is binding textures"
        decoder.texture_evidence(messages(f" {bind} ", bind), tags)
        self.assertEqual(tags, {"direct_texture_binding"})
        decoder.texture_evidence(messages("D3DVideoDecoder is copying textures"), tags)
        for pixel in ("NV12", "P010LE", "ARGB", "XB30"):
            decoder.texture_evidence(messages(f"D3DVideoDecoder: Selected {pixel}"), tags)
        self.assertEqual(tags, {"direct_texture_binding", "texture_copy", "NV12", "P010LE", "ARGB", "XB30"})
        invalid = messages(f"{bind} https://private.invalid", "D3DVideoDecoder: Selected NV12 extra",
                           "direct_texture_binding", None, 7)
        invalid["params"]["messages"].extend([None, {}, 42])
        tags.clear()
        decoder.texture_evidence(invalid, tags)
        decoder.texture_evidence({**messages(bind), "method": "Media.playerEventsAdded"}, tags)
        self.assertFalse(tags)

    def test_native_format_reports_and_texture_selections_keep_order_and_source_distinct(self):
        tags, selections, native = set(), [], []
        decoder.texture_evidence(messages("D3DVideoDecoder producing NV12", "D3DVideoDecoder: Selected NV12",
                                          "D3D11VideoDecoder producing P010", "D3DVideoDecoder: Selected P010LE",
                                          "D3DVideoDecoder producing P010 https://private.invalid"),
                                 tags, selections, native)
        self.assertEqual(tags, {"NV12", "P010LE"})
        self.assertEqual(selections, ["NV12", "P010LE"])
        self.assertEqual(native, ["NV12", "P010"])

    def test_report_excludes_raw_ids_unknown_properties_and_messages(self):
        # CDP can deliver player events before acknowledging Media.enable.
        wire, events, job, counters = Mock(), Mock(), Mock(), Mock()
        begin = {"event": "begin", "position": 1, "wall_ms": 1000, "visibility": "visible",
                 "total": 60, "dropped": 3, "waiting": 1}
        end = {**begin, "event": "foreground", "position": 5, "wall_ms": 5000,
               "total": 300, "width": 1920, "height": 1080, "intervals_ms": [16, 17]}
        events.get_nowait.side_effect = [begin, queue.Empty(), queue.Empty(), end]
        wire.recv.side_effect = [
            json.dumps(properties(kVideoDecoderName="private-name", kIsPlatformVideoDecoder="false",
                                  kFrameUrl="https://private.invalid")),
            json.dumps(messages("private-message", "D3DVideoDecoder is binding textures")),
            '{"id":1,"result":{}}',
        ]
        job.cpu_seconds.side_effect = [10, 10.5]
        counters.sample.return_value = defaultdict(int, raw="private-metric")
        result = trial(samples=[])
        decoder.measure(job, 12345, wire, events, counters, result)
        self.assertEqual(result["players"], [player("other", False)])
        self.assertEqual(result["decoder_output_tags"], ["direct_texture_binding"])
        self.assertEqual(result["startup_drops"], 3)
        self.assertEqual(result["foreground"]["dropped_frames"], 0)
        self.assertNotIn("private-", json.dumps(result))
        self.assertNotIn("private.invalid", json.dumps(result))


class TargetTests(unittest.TestCase):
    @patch.object(decoder, "HTTPConnection")
    def test_unowned_listener_prevents_discovery(self, http):
        job = Mock()
        job.api.loopback_listener_owned.return_value = False
        with self.assertRaises(decoder.DiagnosticError):
            decoder.target(job, 12345, "http://127.0.0.1:12346/fixture")
        http.assert_not_called()

    @patch.object(decoder, "HTTPConnection")
    def test_rejects_redirects_foreign_endpoints_and_ambiguous_pages(self, http):
        job = Mock()
        response = http.return_value.getresponse.return_value
        url = "http://127.0.0.1:12346/fixture"
        endpoint = "ws://127.0.0.1:12345/devtools/page/ABC"
        page = {"type": "page", "id": "ABC", "url": url, "webSocketDebuggerUrl": endpoint}
        response.status = 302
        with self.assertRaises(decoder.DiagnosticError):
            decoder.target(job, 12345, url)
        response.status = 200
        response.read.return_value = json.dumps([page])
        self.assertEqual(decoder.target(job, 12345, url), endpoint)
        self.assertIsNone(decoder.target(job, 12345, url + "-other"))
        for pages in ([page, page], [{**page, "webSocketDebuggerUrl": "ws://private.invalid/ABC"}]):
            response.read.return_value = json.dumps(pages)
            with self.assertRaises(decoder.DiagnosticError) as raised:
                decoder.target(job, 12345, url)
            self.assertNotIn("private.invalid", str(raised.exception))


if __name__ == "__main__":
    unittest.main()
