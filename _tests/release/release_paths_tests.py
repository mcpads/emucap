import os
from pathlib import Path, PureWindowsPath
import tempfile
import unittest
from unittest.mock import patch

from release_paths import native_spellings, rustflags, verify_bin_dir, verify_binary, verify_native_tree


class CorePathTests(unittest.TestCase):
    def test_staged_binaries_are_all_checked(self):
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            paths = {tmp: "source"}
            with self.assertRaisesRegex(ValueError, "empty"):
                verify_bin_dir(folder, paths)
            (folder / "emucap").write_bytes(b"build/source/main.rs")
            verify_bin_dir(folder, paths)
            (folder / "bridge.exe").write_bytes(tmp.encode("utf-16-le"))
            with self.assertRaisesRegex(ValueError, "bridge.exe contains a producer source path"):
                verify_bin_dir(folder, paths)
            (folder / "bridge.exe").unlink()
            (folder / "nested").mkdir()
            with self.assertRaisesRegex(ValueError, "regular files"):
                verify_bin_dir(folder, paths)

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


class NativePathTests(unittest.TestCase):
    def test_msys_and_windows_paths_are_equivalent(self):
        paths = native_spellings(PureWindowsPath("D:/job/checkout"))
        self.assertTrue({r"D:\job\checkout", "d:/job/checkout", "/d/job/checkout"} <= paths)

    def test_checks_nested_files_across_chunks_in_both_encodings(self):
        with tempfile.TemporaryDirectory() as tmp, patch.dict(os.environ, GITHUB_WORKSPACE=tmp):
            runtime = Path(tmp) / "runtime"
            binary = runtime / "lib" / "example"
            binary.parent.mkdir(parents=True)
            for encoding in ("utf-8", "utf-16-le"):
                binary.write_bytes(b"\0" * (1024 * 1024 - 5) + (tmp + "/deps/file").encode(encoding))
                with self.assertRaisesRegex(ValueError, "native producer path") as error:
                    verify_native_tree(runtime, Path(tmp) / "source")
                self.assertNotIn(tmp, str(error.exception))
            binary.write_bytes(b"@loader_path/lib/libexample")
            verify_native_tree(runtime, Path(tmp) / "source")


if __name__ == "__main__":
    unittest.main()
