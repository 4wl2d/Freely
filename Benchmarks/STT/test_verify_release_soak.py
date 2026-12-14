import unittest

from verify_release_soak import (
    COMPARISON_SECONDS,
    DURATION_SECONDS,
    FRAMES_PER_SOURCE,
    SAMPLE_SECONDS,
    WARMUP_SECONDS,
    WINDOW_SECONDS,
    measure,
)


def fixture(tail_bytes=108):
    rows = [
        {"audio_seconds": tick, "wall_seconds": tick + 0.03, "host_pid": 1, "worker_pid": 2,
         "host": {"resident_bytes": 100},
         "worker": {"rss_bytes": tail_bytes if tick >= WARMUP_SECONDS + COMPARISON_SECONDS else 100}}
        for tick in range(0, DURATION_SECONDS, SAMPLE_SECONDS)
    ]
    source = {
        "received_frames": FRAMES_PER_SOURCE,
        "dropped_seconds": 0,
        "max_queued_seconds": 0.3,
        "transcript_coverage": {"last_final_end_seconds": DURATION_SECONDS - 1},
    }
    report = {
        "phase": "phase2-headless-soak",
        "duration_seconds": DURATION_SECONDS,
        "actual_wall_seconds": DURATION_SECONDS + 0.3,
        "expected_frames_per_source": FRAMES_PER_SOURCE,
        "gap_events": 0,
        "local_source": source.copy(),
        "remote_source": source.copy(),
        "observed_worker_pids": [2],
        "teardown_ms": 80,
        "passed": True,
        "gate_checks": {"worker_reaped": True, "queue_drained": True},
        "release_memory_growth": {
            "warmup_seconds": WARMUP_SECONDS, "window_seconds": WINDOW_SECONDS,
            "comparison_offset_seconds": COMPARISON_SECONDS, "sample_interval_seconds": SAMPLE_SECONDS,
            "limit_percent_exclusive": 5, "complete_same_worker": True,
            "start_median_rss_bytes": 200, "end_median_rss_bytes": 100 + tail_bytes,
            "growth_percent": ((100 + tail_bytes) / 200 - 1) * 100,
        },
    }
    return report, rows


class ReleaseSoakVerification(unittest.TestCase):
    def test_recomputes_equal_windows_and_excludes_exactly_five_percent(self):
        report, rows = fixture()
        verified = measure(report, rows)
        self.assertTrue(verified["passed"])
        self.assertAlmostEqual(verified["growthPercent"], 4)
        report, rows = fixture(110)
        self.assertFalse(measure(report, rows)["checks"]["growth_lt_5_percent"])

    def test_rejects_a_replaced_worker_even_outside_the_two_median_windows(self):
        report, rows = fixture()
        rows[500]["worker_pid"] = 3
        result = measure(report, rows)
        self.assertFalse(result["passed"])
        self.assertFalse(result["checks"]["same_host_and_worker"])

    def test_truncated_trace_and_lost_audio_cannot_pass_as_a_complete_replay(self):
        report, rows = fixture()
        with self.assertRaisesRegex(ValueError, "missing samples"):
            measure(report, rows[:-1])
        report["remote_source"]["received_frames"] -= 1
        self.assertFalse(measure(report, rows)["checks"]["both_sources_complete_without_loss"])

    def test_out_of_bounds_or_undrained_source_queues_cannot_pass(self):
        report, rows = fixture()
        report["local_source"]["max_queued_seconds"] = 2.02
        report["gate_checks"]["queue_drained"] = False
        result = measure(report, rows)
        self.assertFalse(result["checks"]["both_source_queues_within_replay_caps"])
        self.assertFalse(result["checks"]["queues_drained_in_report"])
        self.assertFalse(result["passed"])

    def test_accelerated_audio_followed_by_idle_time_cannot_pass(self):
        report, rows = fixture()
        for row in rows:
            row["wall_seconds"] /= 2
        result = measure(report, rows)
        self.assertFalse(result["checks"]["real_time_playback"])
        self.assertGreater(result["maximumObservedPacingDeviationSeconds"], SAMPLE_SECONDS)
        self.assertFalse(result["passed"])


if __name__ == "__main__":
    unittest.main()
