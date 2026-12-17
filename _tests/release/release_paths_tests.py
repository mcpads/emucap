from pathlib import Path
import tempfile
import unittest

from release_paths import rustflags, verify_binary


class CorePathTests(unittest.TestCase):
    def test_specific_mapping_wins_and_spaces_survive(self):
        flags = rustflags({"prefix with space/cargo": "cargo", "prefix with space": "home"})
        self.assertEqual(flags.split("\x1f")[:2], [
            "--remap-path-prefix=prefix with space=build/home",
            "--remap-path-prefix=prefix with space/cargo=build/cargo",
        ])

    def test_rejects_narrow_and_wide_paths_without_disclosing_the_path(self):
        with tempfile.TemporaryDirectory() as tmp:
            binary = Path(tmp) / "host"
            for encoding in ("utf-8", "utf-16-le"):
                binary.write_bytes(b"header\0" + (tmp + "/source.rs").encode(encoding))
                with self.assertRaisesRegex(ValueError, "producer source path") as error:
                    verify_binary(binary, {tmp: "source"})
                self.assertNotIn(tmp, str(error.exception))
            binary.write_bytes(b"build/source/main.rs")
            self.assertEqual(verify_binary(binary, {tmp: "source"}), binary.read_bytes())


if __name__ == "__main__":
    unittest.main()
