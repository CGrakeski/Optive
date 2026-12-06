"""Statistical guardrails; run with unittest discover in this directory."""
import unittest

from benchmark import METHODS, summarize


def observations(samples=30, batch_size=1):
    return [
        {"method": method, "rounds_per_job": rounds,
         "total_scenarios": rounds * 8, "batch_size": batch_size,
         "seconds": (1 + index) * rounds / 10000 * (1 + (block % 5 - 2) / 100)}
        for block in range(samples)
        for rounds in (1000, 2000)
        for index, method in enumerate(METHODS)
    ]


class StatisticsTests(unittest.TestCase):
    def test_inner_batch_repeats_are_not_independent_samples(self):
        single = summarize(observations(batch_size=1), [1000, 2000], [30], 0.95)
        batched = summarize(observations(batch_size=100), [1000, 2000], [30], 0.95)
        for a, b in zip(single, batched):
            self.assertEqual(a["samples"], 30)
            self.assertEqual(b["samples"], 30)
            self.assertEqual(a["ci_half_seconds"], b["ci_half_seconds"])

    def test_more_planned_looks_require_wider_intervals(self):
        fixed = summarize(observations(), [1000, 2000], [30], 0.95)
        sequential = summarize(observations(), [1000, 2000], [30, 60, 120], 0.95)
        for a, b in zip(fixed, sequential):
            self.assertGreater(b["ci_half_seconds"], a["ci_half_seconds"])

    def test_uncertainty_scales_with_time_units(self):
        rows = observations()
        original = summarize(rows, [1000, 2000], [30], 0.95)
        milliseconds = summarize(
            [dict(row, seconds=row["seconds"] * 1000) for row in rows],
            [1000, 2000], [30], 0.95,
        )
        for a, b in zip(original, milliseconds):
            self.assertAlmostEqual(a["relative_half_width"], b["relative_half_width"])
            self.assertAlmostEqual(a["mean_seconds"] * 1000, b["mean_seconds"])


if __name__ == "__main__":
    unittest.main()
