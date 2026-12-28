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


class EventTests(unittest.TestCase):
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
