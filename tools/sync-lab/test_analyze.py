# SPDX-License-Identifier: Apache-2.0
import io
import json
import struct
import subprocess
import sys
import tempfile
import unittest
import wave
from pathlib import Path

from analyze import analyze


class AnalysisTests(unittest.TestCase):
    def fixture(self):
        config = {
            'reference': 1, 'outputs': {'cast': 2, 'multicast': 3},
            'reference_radius': 4, 'delay': [2, 35], 'threshold': 500,
            'max_pulse_span': 2, 'recovery_streak': 2,
            'pairs': [{'a': 'cast', 'b': 'multicast', 'target_frames': 2, 'tolerance_frames': 3}],
            'markers': [{'frame': 100 * n, 'phase': 'load' if n >= 8 else 'steady'}
                        for n in range(1, 12)],
            'events': [{'frame': 450, 'label': 'rejoin'}, {'frame': 1050, 'label': 'loss'}],
            'capture_gaps': [[790, 815]],
        }
        frames = [[0, 0, 0] for _ in range(1200)]
        for n in range(1, 12):
            ref = 100 * n + 1  # Recorded reference, not the scheduled frame.
            frames[ref][0] = 24000
            frames[ref + 10][1] = -24000
            if n not in (6, 11):
                skew = {1: 2, 2: 3, 3: 4, 4: 5, 5: 12}.get(n, 2)
                frames[ref + 10 + skew][2] = 24000
        return config, frames

    def wav(self, frames, rate=1000):
        buffer = io.BytesIO()
        with wave.open(buffer, 'wb') as out:
            out.setparams((3, 2, rate, 0, 'NONE', 'not compressed'))
            out.writeframes(b''.join(struct.pack('<hhh', *row) for row in frames))
        buffer.seek(0)
        return buffer

    def report(self, config, frames):
        with wave.open(self.wav(frames), 'rb') as capture:
            return analyze(capture, config)

    def test_known_offsets_drift_tail_and_recovery(self):
        config, frames = self.fixture()
        result = self.report(config, frames)
        pair = result['pairs'][0]
        self.assertEqual(result['markers'][0]['reference']['frame'], 101)
        self.assertEqual(result['markers'][0]['outputs']['cast']['delay_ms'], 10)
        self.assertEqual(pair['phases']['steady']['skew_ms'], {'p50': 3, 'p95': 12, 'p99': 12, 'max': 12})
        self.assertEqual(pair['phases']['steady']['error_ms'], {'p50': 1, 'p95': 10, 'p99': 10, 'max': 10})
        self.assertEqual(pair['phases']['steady']['within_tolerance'], 5)
        self.assertEqual(pair['phases']['steady']['unmeasurable'], 1)
        self.assertAlmostEqual(pair['drift'][0]['ppm'], 10000)
        self.assertEqual([(run['first_marker'], run['last_marker']) for run in pair['drift']],
                         [(100, 400), (900, 1000)])
        self.assertEqual(pair['recovery'][0], {
            'label': 'rejoin', 'event_frame': 450, 'status': 'recovered',
            'first_marker': 900, 'confirmed_marker': 1000,
            'time_ms': 463, 'confirmed_ms': 563,
        })
        self.assertEqual(pair['recovery'][1]['status'], 'not_observed')
        self.assertEqual(result['markers'][7]['reference']['status'], 'capture_gap')

    def test_quality_failures_are_not_zero_skew(self):
        config, frames = self.fixture()
        frames[101 + 22][2] = 900     # Second competing onset.
        frames[201 + 16][1] = -32768  # Clipping anywhere in search window.
        frames[301][0] = 0           # Missing reference.
        frames[401 + 2][2] = 900     # Search boundary (remove original pulse).
        frames[401 + 15][2] = 0
        frames[701 + 13][2] = 0      # Below-threshold signal is a miss.
        frames[701 + 12][2] = 499
        result = self.report(config, frames)
        markers = result['markers']
        self.assertEqual(markers[0]['outputs']['multicast']['status'], 'ambiguous')
        self.assertEqual(markers[1]['outputs']['cast']['status'], 'clipped')
        self.assertEqual(markers[2]['outputs']['cast']['status'], 'reference_unusable')
        self.assertEqual(markers[3]['outputs']['multicast']['status'], 'boundary')
        self.assertEqual(markers[6]['outputs']['multicast']['status'], 'missing')
        self.assertEqual(result['pairs'][0]['phases']['steady']['error_ms']['p50'], 10)

    def test_pair_sign_and_millisecond_scale(self):
        config, frames = self.fixture()
        config['pairs'][0].update(a='multicast', b='cast', target_frames=-2)
        with wave.open(self.wav(frames, 48000), 'rb') as capture:
            pair = analyze(capture, config)['pairs'][0]
        self.assertEqual(pair['markers'][1]['skew_frames'], -3)
        self.assertEqual(pair['markers'][1]['error_frames'], -1)
        self.assertAlmostEqual(pair['phases']['steady']['error_ms']['p95'], 10 / 48)

    def test_recovery_and_drift_do_not_bridge_a_gap_between_windows(self):
        config, frames = self.fixture()
        config['capture_gaps'].append([950, 951])
        pair = self.report(config, frames)['pairs'][0]
        self.assertEqual(pair['recovery'][0]['status'], 'not_observed')
        self.assertEqual(len(pair['drift']), 1)

    def test_drift_includes_measured_out_of_tolerance_points(self):
        config, frames = self.fixture()
        config['events'] = []
        run = self.report(config, frames)['pairs'][0]['drift'][0]
        self.assertEqual(run['count'], 5)
        self.assertAlmostEqual(run['ppm'], 22000)

    def test_wide_pulse_straddling_read_blocks_is_rejected(self):
        config, _ = self.fixture()
        config.update(delay=[1, 4200], markers=[{'frame': 10, 'phase': 'startup'}],
                      events=[], capture_gaps=[])
        frames = [[0, 0, 0] for _ in range(4300)]
        frames[10][0] = 24000
        frames[20][1] = -24000
        for i in (4106, 4107, 4108):
            frames[i][2] = 24000
        result = self.report(config, frames)
        self.assertEqual(result['markers'][0]['outputs']['multicast']['status'], 'wide')
        self.assertIsNone(result['pairs'][0]['phases']['startup']['error_ms'])

    def test_rejects_invalid_manifest_and_truncated_capture(self):
        config, frames = self.fixture()
        config['markers'][1]['frame'] = 120
        with self.assertRaisesRegex(ValueError, 'overlap'):
            self.report(config, frames)
        config, frames = self.fixture()
        config['outputs']['cast'] = True
        with self.assertRaisesRegex(ValueError, 'channel'):
            self.report(config, frames)
        config, frames = self.fixture()
        stream = io.BytesIO(self.wav(frames).getvalue()[:-80])
        with wave.open(stream, 'rb') as capture, self.assertRaisesRegex(ValueError, 'truncated'):
            analyze(capture, config)

    def test_cli_emits_json_and_rejects_duplicate_keys(self):
        config, frames = self.fixture()
        with tempfile.TemporaryDirectory(dir=Path(__file__).parent) as tmp:
            audio = Path(tmp, 'synthetic.wav')
            audio.write_bytes(self.wav(frames).getvalue())
            manifest = Path(tmp, 'manifest.json')
            manifest.write_text(json.dumps(config), encoding='utf-8')
            command = [sys.executable, str(Path(__file__).with_name('analyze.py')), str(audio), str(manifest)]
            result = subprocess.run(command, capture_output=True, text=True, check=True)
            self.assertEqual(json.loads(result.stdout)['sample_rate_hz'], 1000)
            manifest.write_text('{"reference": 1, "reference": 2}', encoding='utf-8')
            result = subprocess.run(command, capture_output=True, text=True)
            self.assertEqual(result.returncode, 2)
            self.assertEqual(result.stdout, '')
            self.assertIn('duplicate', result.stderr)


if __name__ == '__main__':
    unittest.main()
