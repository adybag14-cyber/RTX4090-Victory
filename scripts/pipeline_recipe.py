"""Export title pipeline keys and apply them to an unused VIctory pipeline cache."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import tempfile


FORMAT = "victory-title-pipeline-keys-v1"
MAX_KEYS = 100_000  # EARLY_MAX in victory-gpu/src/pipeline/library.rs
KEY = re.compile(r"[0-9a-f]{32}")
ANSI_STYLE = re.compile(r"\x1b\[[0-9;]*m")
WAIT_EVENT = re.compile(
    r"\bvictory_gpu::pipeline::make: native pipeline wait frame=\d+ key=([0-9a-f]{32}) "
    r"begin_qpc=\d+ end_qpc=\d+ elapsed_us=(\d+)\b"
)
LAUNCH_OUTPUT_SETTINGS = {"VICTORY_CACHE_DIR", "VICTORY_DATA_DIR", "VICTORY_LOG", "VICTORY_NATIVE_PRESENT_TIMES"}


def read_bounded(path, limit):
    with path.open("rb") as stream:
        data = stream.read(limit + 1)
    if len(data) > limit:
        raise ValueError(f"{path} exceeds {limit} bytes")
    return data


def identity(title, profile):
    digest = hashlib.sha256()
    with title.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(block)
    settings = json.loads(read_bounded(profile, 1024 * 1024))
    if not isinstance(settings, dict) or not settings:
        raise ValueError("profile must be a nonempty JSON object of effective settings")
    # The public 'play --print-settings' shape. Preserve all other fields,
    # including console, effective rendering options and SDK location.
    if isinstance(settings.get("console"), str) and isinstance(settings.get("settings"), dict):
        settings["settings"] = {k: v for k, v in settings["settings"].items() if k not in LAUNCH_OUTPUT_SETTINGS}
    normalized = json.dumps(settings, sort_keys=True, separators=(",", ":"), allow_nan=False).encode()
    return {"format": FORMAT, "title_sha256": digest.hexdigest(),
            "profile_sha256": hashlib.sha256(normalized).hexdigest()}


def pipeline_keys(lines):
    if not isinstance(lines, list) or not 0 < len(lines) <= MAX_KEYS:
        raise ValueError(f"expected 1 to {MAX_KEYS} title pipeline keys")
    if any(not isinstance(key, str) or not KEY.fullmatch(key) for key in lines):
        raise ValueError("each title pipeline key must be 32 lower-case hexadecimal digits")
    return sorted(set(lines))


def key_bytes(keys):
    return ("\n".join(keys) + "\n").encode("ascii")


def write_new(path, data):
    # A reader sees a complete file. Concurrent exports or applies cannot
    # overwrite it. VIctory's Windows cache uses NTFS, which supports links.
    temp = tempfile.NamedTemporaryFile(dir=path.parent, delete=False)
    try:
        with temp:
            temp.write(data)
        os.link(temp.name, path)
    finally:
        Path(temp.name).unlink()


def waited_keys(path, min_wait_ms):
    with path.open(encoding="utf-8", errors="replace") as lines:
        for line in lines:
            if "native pipeline wait" in line:
                event = WAIT_EVENT.search(ANSI_STYLE.sub("", line))
                if event and int(event[2]) >= min_wait_ms * 1000:
                    yield event[1]


def export_recipe(title, profile, lists, destination, *, wait_logs=(), min_wait_ms=20):
    if min_wait_ms < 20:
        raise ValueError("the recorder logs pipeline waits starting at 20 ms")
    recipe = identity(title, profile)
    keys = set()
    for path in lists:
        lines = read_bounded(path, MAX_KEYS * 34).decode("ascii").splitlines()
        keys.update(pipeline_keys(lines))
        if len(keys) > MAX_KEYS:
            raise ValueError("combined lists exceed the renderer's pipeline key limit")
    for path in wait_logs:
        for key in waited_keys(path, min_wait_ms):
            keys.add(key)
            if len(keys) > MAX_KEYS:
                raise ValueError("combined inputs exceed the renderer's pipeline key limit")
    if not keys:
        raise ValueError("no pipeline keys matched the supplied inputs")
    keys = sorted(keys)
    recipe["keys_sha256"] = hashlib.sha256(key_bytes(keys)).hexdigest()
    recipe["keys"] = keys
    write_new(destination, (json.dumps(recipe, separators=(",", ":")) + "\n").encode("ascii"))
    return len(keys)


def apply_recipe(title, profile, source, cache):
    recipe = json.loads(read_bounded(source, MAX_KEYS * 40 + 1024))
    expected = identity(title, profile)
    if not isinstance(recipe, dict) or any(recipe.get(k) != v for k, v in expected.items()):
        raise ValueError("recipe format, title executable or effective profile does not match")
    keys = pipeline_keys(recipe.get("keys"))
    data = key_bytes(keys)
    if keys != recipe["keys"] or hashlib.sha256(data).hexdigest() != recipe.get("keys_sha256"):
        raise ValueError("pipeline keys are not canonical or do not match their digest")
    folder = cache / "pipelines"
    # The launcher starts after this command succeeds. Existing native PSOs
    # or learned lists would invalidate a recipe-only comparison.
    if folder.exists() and any(folder.iterdir()):
        raise ValueError(f"pipeline cache is already populated: {folder}")
    folder.mkdir(parents=True, exist_ok=True)
    write_new(folder / "early-pipelines.txt", data)
    return len(keys)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_subparsers(dest="mode", required=True)
    export = modes.add_parser("export", help="merge early lists from matching runs")
    apply = modes.add_parser("apply", help="stage a recipe before launching the title")
    for mode in (export, apply):
        mode.add_argument("--title", required=True, type=Path, help="guest title executable")
        mode.add_argument("--profile", required=True, type=Path, help="resolved rendering settings JSON")
        mode.add_argument("--recipe", required=True, type=Path)
    export.add_argument("--early-list", action="append", type=Path, default=[])
    export.add_argument("--wait-log", action="append", type=Path, default=[],
                        help="include the full keys from a native timing run's long pipeline waits")
    export.add_argument("--min-wait-ms", type=int, default=20,
                        help="minimum wait to include from a wait log (default 20 ms)")
    apply.add_argument("--cache", required=True, type=Path, help="VICTORY_CACHE_DIR for the upcoming run")
    args = parser.parse_args()
    try:
        if args.mode == "export":
            if not args.early_list and not args.wait_log:
                parser.error("export requires --early-list or --wait-log")
            count = export_recipe(args.title, args.profile, args.early_list, args.recipe,
                                  wait_logs=args.wait_log, min_wait_ms=args.min_wait_ms)
        else:
            count = apply_recipe(args.title, args.profile, args.recipe, args.cache)
    except (OSError, ValueError) as error:
        parser.exit(1, f"pipeline recipe: {error}\n")
    print(f"{args.mode}: {count} title pipeline keys")


if __name__ == "__main__":
    main()
