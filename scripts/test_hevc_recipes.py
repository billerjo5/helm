import csv
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest
import hevc_recipes as recipes


class Recipes(unittest.TestCase):
    def test_exact_budget_and_floor(self):
        for cap, reserve in [(800_000_000, 20_000_000), (600_000_000, 15_900_000)]:
            for duration in (900, 1800):
                rate = recipes.budget_kbps(cap, reserve, 100_000_000, duration)
                self.assertLessEqual(rate * 125 * duration + reserve + 100_000_000, cap)
                self.assertGreater((rate + 1) * 125 * duration + reserve + 100_000_000, cap)
            with self.assertRaises(ValueError):
                recipes.budget_kbps(cap, reserve, cap - reserve - 100, 900)

    @unittest.skipUnless(shutil.which("ffmpeg") and shutil.which("ffprobe"), "requires FFmpeg")
    def test_all_modes_resume_and_reject_substitution(self):
        with tempfile.TemporaryDirectory() as folder:
            d = Path(folder)
            clip = d / "sample.mkv"
            (d / "font.ttf").write_bytes(b"test attachment")
            (d / "chapter.txt").write_text(";FFMETADATA1\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=1000\ntitle=Intro\n")
            subprocess.run(["ffmpeg", "-v", "error", "-f", "lavfi", "-i", "testsrc2=size=128x96:rate=12",
                            "-f", "lavfi", "-i", "sine=frequency=440", "-i", str(d / "chapter.txt"),
                            "-t", "1", "-map", "0:v", "-map", "1:a", "-map_chapters", "2", "-c:v", "libx264",
                            "-c:a", "aac", "-metadata:s:a:0", "language=eng", "-disposition:a:0", "default",
                            "-attach", str(d / "font.ttf"), "-metadata:s:t", "mimetype=application/x-truetype-font",
                            str(clip)], check=True)
            original = recipes.digest(clip)
            manifest = d / "batch.json"
            manifest.write_text(json.dumps([clip.name, "missing.mkv"]))
            output = d / "out"
            with self.assertRaises(FileNotFoundError):
                recipes.batch(manifest, output, "medium-18")
            manifest.write_text(json.dumps([clip.name]))
            for mode in recipes.RECIPES:
                with self.subTest(mode=mode):
                    recipes.batch(manifest, output, mode)
            with (output / "episodes.csv").open() as rows:
                data = list(csv.DictReader(rows))
                self.assertEqual(len(data), len(recipes.RECIPES))
                self.assertTrue(all(float(row["videoKbps"]) > 0 for row in data))
            missing = output / "sample.medium-12.mkv"
            missing.unlink()
            recipes.batch(manifest, output, "medium-12")
            with (output / "episodes.csv").open() as rows:
                self.assertEqual(len(list(csv.DictReader(rows))), len(recipes.RECIPES))
            target = output / "sample.medium-18.mkv"
            target.write_bytes(b"x" * target.stat().st_size)
            with self.assertRaises(ValueError):
                recipes.batch(manifest, output, "medium-18")
            self.assertEqual(recipes.digest(clip), original)


if __name__ == "__main__":
    unittest.main()
