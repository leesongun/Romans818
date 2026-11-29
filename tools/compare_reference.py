#!/usr/bin/env python3
"""Compare native game traces and notation against the unmodified Java Shark."""
import argparse
import json
import os
from pathlib import Path
import random
import subprocess
import sys

import shark_reference

ROOT = shark_reference.ROOT
FIELDS = ("ply", "move", "captures", "core", "corner", "edge", "scores", "to_move", "turns", "completed_boxes")


def json_lines(command, cwd):
    result = subprocess.run(command, cwd=cwd, capture_output=True, text=True, check=True, timeout=30)
    return [json.loads(line) for line in result.stdout.splitlines()]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--java-home", type=Path)
    parser.add_argument("--games", type=int, default=64)
    parser.add_argument("--write-fixtures", type=Path, help="save up to 16 verified games and the notation table")
    args = parser.parse_args()
    if not 1 <= args.games <= 10000:
        parser.error("--games must be between 1 and 10000")
    java = shark_reference.build_reference(args.java_home)
    subprocess.run(["cargo", "build", "--release", "-p", "shark-cli"], cwd=ROOT, check=True)
    metadata = json.loads(subprocess.check_output(["cargo", "metadata", "--no-deps", "--format-version", "1"], cwd=ROOT, text=True))
    native = str(Path(metadata["target_directory"]) / "release" / ("shark.exe" if os.name == "nt" else "shark"))
    notations = json_lines(java + ["notations"], shark_reference.BUILD)
    golem = {row["move"]: row["golem"] for row in notations}
    moves = list(golem)
    randomizer = random.Random(818)
    fixtures = []
    for game in range(args.games):
        randomizer.shuffle(moves)
        reference = json_lines(java + ["replay"] + moves, shark_reference.BUILD)
        # Exercise both input notations, including case normalization.
        native_moves = moves if game % 2 == 0 else [golem[m].upper() for m in moves]
        actual = json_lines([native, "replay", "--json"] + native_moves, ROOT)
        if len(actual) != len(reference):
            raise AssertionError(f"game {game}: native/reference trace lengths differ")
        for expected, observed in zip(reference, actual):
            subset = {field: observed[field] for field in FIELDS}
            if expected != subset:
                raise AssertionError(f"game {game}, ply {expected['ply']}:\nreference={expected}\nnative={subset}")
            if game < 16:
                fixtures.append((game, expected))
    if args.write_fixtures:
        destination = args.write_fixtures.resolve()
        destination.mkdir(parents=True, exist_ok=True)
        header = "# Unmodified Shark 20170707 gameplay; tools/compare_reference.py; Python Random seed 818\n# game ply move captures core corner edge score0 score1 to_move turns completed\n"
        rows = [header]
        for game, state in fixtures:
            fields = [game, state["ply"], state["move"] or "-", state["captures"], state["core"], state["corner"], state["edge"],
                      *state["scores"], state["to_move"], state["turns"], state["completed_boxes"]]
            rows.append("\t".join(map(str, fields)) + "\n")
        (destination / "shark-traces.tsv").write_text("".join(rows))
        (destination / "shark-notations.tsv").write_text(
            "# Unmodified Shark notation conversion: Shark LittleGolem\n"
            + "".join(f"{row['move']}\t{row['golem']}\n" for row in notations)
        )
    print(json.dumps({"status": "ok", "games": args.games, "states": args.games * 61, "notations": len(notations)}))


if __name__ == "__main__":
    try:
        main()
    except (OSError, RuntimeError, AssertionError, subprocess.SubprocessError) as error:
        print(f"compare-reference: {error}", file=sys.stderr)
        sys.exit(1)
