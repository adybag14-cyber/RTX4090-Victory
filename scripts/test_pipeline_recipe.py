import json
from pathlib import Path
import tempfile
import unittest

import pipeline_recipe as recipe


class PipelineRecipeTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.title = self.root / "title.exe"
        self.profile = self.root / "profile.json"
        self.output = self.root / "recipe.json"
        self.cache = self.root / "cache"
        self.title.write_bytes(b"synthetic executable")
        self.profile.write_text('{"console":"test","scale":1}')
        self.keys = ["0" * 32, "a" * 32, "f" * 32]
        self.lists = [self.root / "first.txt", self.root / "second.txt"]
        self.lists[0].write_text("\n".join(self.keys[1:]) + "\n")
        self.lists[1].write_text("\n".join(self.keys[:2]) + "\n")

    def export(self):
        return recipe.export_recipe(self.title, self.profile, self.lists, self.output)

    def apply(self):
        return recipe.apply_recipe(self.title, self.profile, self.output, self.cache)

    def test_round_trip_stages_only_the_sorted_early_list(self):
        self.assertEqual(self.export(), 3)
        self.profile.write_text('{"scale": 1, "console": "test"}')
        self.assertEqual(self.apply(), 3)
        early = self.cache / "pipelines" / "early-pipelines.txt"
        self.assertEqual(early.read_bytes(), recipe.key_bytes(self.keys))
        self.assertEqual(list(early.parent.iterdir()), [early])
        with self.assertRaises(ValueError):
            self.apply()
        with self.assertRaises(FileExistsError):
            self.export()

    def test_mismatched_identity_stages_nothing(self):
        self.export()
        self.title.write_bytes(b"different title")
        with self.assertRaises(ValueError):
            self.apply()
        self.title.write_bytes(b"synthetic executable")
        self.profile.write_text('{"console":"other","scale":1}')
        with self.assertRaises(ValueError):
            self.apply()
        self.assertFalse(self.cache.exists())

    def test_public_launch_accepts_different_outputs_and_requires_render_settings(self):
        launch = {"console": "series-x", "metadata": "preserve", "settings": {
            "VICTORY_BVH_BUILDER": "0", "VICTORY_MENU_FPS": "60", "VICTORY_STREAMLINE_DIR": "sdk",
            "VICTORY_CACHE_DIR": "source-cache", "VICTORY_DATA_DIR": "source-data",
            "VICTORY_LOG": "info", "VICTORY_NATIVE_PRESENT_TIMES": "1", "future_setting": "a"}}
        self.profile.write_text(json.dumps(launch))
        self.export()
        launch["settings"].update(VICTORY_CACHE_DIR="trial-cache", VICTORY_DATA_DIR="trial-data", VICTORY_LOG="warn")
        del launch["settings"]["VICTORY_NATIVE_PRESENT_TIMES"]
        for field in ("VICTORY_BVH_BUILDER", "VICTORY_MENU_FPS", "VICTORY_STREAMLINE_DIR", "future_setting"):
            changed = launch | {"settings": launch["settings"] | {field: "different"}}
            self.profile.write_text(json.dumps(changed))
            with self.subTest(field=field), self.assertRaises(ValueError):
                self.apply()
        self.profile.write_text(json.dumps(launch | {"metadata": "different"}))
        with self.assertRaises(ValueError):
            self.apply()
        self.profile.write_text(json.dumps(launch))
        self.assertEqual(self.apply(), 3)

    def test_external_profile_fields_are_preserved(self):
        self.profile.write_text('{"settings":{"VICTORY_LOG":"profile-a"}}')
        self.export()
        self.profile.write_text('{"settings":{"VICTORY_LOG":"profile-b"}}')
        with self.assertRaises(ValueError):
            self.apply()

    def test_format_and_key_integrity(self):
        self.export()
        original = json.loads(self.output.read_bytes())
        for change in ({"format": "v0"}, {"keys": [self.keys[1]]}, {"keys": ["bad"]}):
            self.output.write_text(json.dumps(original | change))
            with self.assertRaises(ValueError):
                self.apply()
        self.assertFalse(self.cache.exists())

    def test_bad_source_does_not_publish_a_partial_merge(self):
        self.lists[1].write_text("invalid\n")
        with self.assertRaises(ValueError):
            self.export()
        self.assertFalse(self.output.exists())
        self.assertFalse(self.cache.exists())

    def test_wait_recipe_selects_exact_states_over_budget(self):
        log = self.root / "wait.log"
        def record(key, micros):
            return (f"INFO victory_gpu::pipeline::make: native pipeline wait frame=8 "
                    f"\x1b[3mkey\x1b[0m={key} begin_qpc=1 end_qpc=2 elapsed_us={micros} outcome=\"ready\"\n")
        log.write_text(record(self.keys[1], 100001) + record(self.keys[0], 99999)
                       + record(self.keys[1], 120000) + record(self.keys[2], 100000))
        count = recipe.export_recipe(self.title, self.profile, [], self.output, wait_logs=[log], min_wait_ms=100)
        self.assertEqual(count, 2)
        self.assertEqual(self.apply(), 2)
        self.assertEqual((self.cache / "pipelines/early-pipelines.txt").read_bytes(), recipe.key_bytes(self.keys[1:]))

    def test_no_matching_wait_does_not_publish_a_recipe(self):
        log = self.root / "wait.log"
        log.write_text("INFO unrelated: no waits\n")
        with self.assertRaisesRegex(ValueError, "no pipeline keys"):
            recipe.export_recipe(self.title, self.profile, [], self.output, wait_logs=[log])
        self.assertFalse(self.output.exists())


if __name__ == "__main__":
    unittest.main()
