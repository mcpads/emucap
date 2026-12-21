"""Prepare an approved local PCE launch, including the reviewed CD graph."""

from pathlib import Path
import json


def launch_args(w, folder, rom):
    launch_args = dict(system="pce", content_path=str(rom))
    if rom.suffix.lower() == ".cue":
        plan = w.call("launch_plan", launch_args)
        if plan.get("next_action", {}).get("kind") == "review_input":
            action = plan["next_action"]
            (folder / "reviewed-media.json").write_text(
                json.dumps(action["review"], indent=2)
            )
            # This witness accepts the given local single-directory disc only.
            import re

            tracks = re.findall(r'(?im)^\s*FILE\s+"([^"]+)"', rom.read_text())
            assert tracks and all(
                Path(t).name == t
                and (rom.parent / t).is_file()
                and not (rom.parent / t).is_symlink()
                for t in tracks
            )
            reviewed = action["review"]["members"]
            assert sorted(
                t["declared_name"]
                for t in reviewed
                if t["role"] == "track" and not t["optional"]
            ) == sorted(tracks)
            assert all(
                t["declared_name"] in tracks
                or (
                    t["role"] == "optional_sidecar"
                    and t["optional"]
                    and t["declared_name"] == rom.with_suffix(".sbi").name
                    and not rom.with_suffix(".sbi").is_symlink()
                )
                for t in reviewed
            )
            plan = w.call("launch_plan", action["then_call"]["arguments"])
        assert plan["ready_to_launch"], plan
        launch_args = plan["preferred_launcher"]["args"]
    return launch_args
