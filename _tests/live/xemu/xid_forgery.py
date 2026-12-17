"""Rehash individual Xbox XID member edits and check their specific semantic refusals."""
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import tempfile


def changed_number(number):
    return number + 1 if number % 10 != 9 else number - 1


def edit(report, field):
    if field == "native_reserved":
        report["native"] = report["native"][:6] + "01" + report["native"][8:]
    elif field == "applied_axis":
        report["applied"] = report["applied"][:-2] + f'{int(report["applied"][-2:], 16) ^ 1:02x}'
    elif field == "endpoint":
        assert (report["transfer"], report["length"]) == (0, 20)
        report["transfer"] = 1
    else:
        report[field] = changed_number(report[field])


def verify(args, folder, ref):
    """Return compact errors. The supplied ref must be a real replayed control-IN window."""
    source = Path(ref["bundle_path"])
    assert hashlib.sha256((source / "manifest.json").read_bytes()).hexdigest() == ref["manifest_sha256"]
    result = {}
    cases = (
        ("ordinal", "XID publication coordinates differ"),
        ("next_cpu_ordinal", "XID publication coordinates differ"),
        ("native_reserved", "XID report header or reserved byte"),
        ("applied_axis", "applied report differs from plan"),
        ("endpoint", "applied report differs from plan"),
        ("closing_counter", "XID native publication fence mismatch"),
    )
    for field, expected in cases:
        with tempfile.TemporaryDirectory(prefix="xid-reseal-", dir=folder) as temp:
            target = Path(temp) / source.name
            shutil.copytree(source, target)
            manifest_path = target / "manifest.json"
            manifest = json.loads(manifest_path.read_bytes())
            for member in manifest["members"]:
                if member["role"] != "events":
                    continue
                path = target / member["path"]
                touched = False
                with path.open("r+b") as event_file:
                    for line in iter(event_file.readline, b""):
                        if b'"xbox_xid_report' not in line:
                            continue
                        event = json.loads(line)
                        payload = event["payload"]
                        if field == "closing_counter":
                            if event["class"] != "xbox_xid_report_fence" or not payload["closing"]:
                                continue
                            edit(payload, "ordinal")
                        else:
                            if event["class"] != "xbox_xid_report":
                                continue
                            assert payload["replayed"]
                            edit(payload, field)
                        replacement = json.dumps(event, separators=(",", ":")).encode() + b"\n"
                        assert len(replacement) == len(line)
                        event_file.seek(-len(line), 1)
                        event_file.write(replacement)
                        touched = True
                        break
                if touched:
                    with path.open("rb") as stream:
                        member["sha256"] = hashlib.file_digest(stream, "sha256").hexdigest()
                    break
            else:
                raise AssertionError(f"no matching Xbox XID event for {field}")
            manifest_path.write_text(json.dumps(manifest, separators=(",", ":")))
            actual = hashlib.sha256(manifest_path.read_bytes()).hexdigest()
            process = subprocess.run(
                [args.bin / "emucap", "verify-controller-polls", target, "--manifest-sha256", actual],
                capture_output=True, text=True,
            )
            assert process.returncode and expected in process.stderr, (field, process.stderr)
            result[field] = process.stderr.strip()
    return result
