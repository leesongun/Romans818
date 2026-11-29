#!/usr/bin/env python3
"""Count raw edge-mask orbits using permutation cycles; never enumerate states."""
import argparse
import json


def counts(side):
    coords = [(2*r, 2*c+1) for r in range(side+1) for c in range(side)]
    coords += [(2*r+1, 2*c) for r in range(side) for c in range(side+1)]
    index = {point: edge for edge, point in enumerate(coords)}
    last = 2*side
    pairs = [((0, 1), (1, 0)), ((0, last-1), (1, last)),
             ((last, 1), (last-1, 0)), ((last, last-1), (last-1, last))]
    d4_sum = corner_sum = permutations = 0
    # On a one-box board the corner pairs overlap; the engine retains D4.
    for symmetry in range(8):
        for flips in range(16 if side > 1 else 1):
            permutation = []
            for row, col in coords:
                if symmetry >= 4:
                    col = last-col
                for _ in range(symmetry % 4):
                    row, col = col, last-row
                for corner, (a, b) in enumerate(pairs):
                    if flips & (1 << corner):
                        if (row, col) == a:
                            row, col = b
                        elif (row, col) == b:
                            row, col = a
                permutation.append(index[row, col])
            seen = set()
            cycles = 0
            for edge in range(len(permutation)):
                if edge in seen:
                    continue
                cycles += 1
                at = edge
                while at not in seen:
                    seen.add(at)
                    at = permutation[at]
            fixed = 1 << cycles
            if flips == 0:
                d4_sum += fixed
            corner_sum += fixed
            permutations += 1
    assert d4_sum % 8 == 0 and corner_sum % permutations == 0
    return {"size": side, "raw_masks": 1 << len(coords), "d4_orbits": d4_sum//8,
            "d4_corner_orbits": corner_sum//permutations, "permutations": permutations,
            "states_enumerated": 0,
            "scope": "Raw edge masks only; excludes capture normalization and general graph isomorphism. Not a native reduced census or solve."}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--size", type=int, choices=range(1, 6), default=5)
    parser.add_argument("--all-sizes", action="store_true")
    args = parser.parse_args()
    result = [counts(n) for n in range(1, 6)] if args.all_sizes else counts(args.size)
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
