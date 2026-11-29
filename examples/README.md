# Try the engine

Build with `cargo build --release`, then run these from the repository root.

## Keeping control

```sh
./target/release/shark analyze --load examples/handout.r818 --unlimited
./target/release/shark board --load examples/handout.r818
```

Player 1 can capture a box immediately, but the optimal move is **BK**, which
captures nothing. It hands the last two boxes of the opened chain to player 0
and keeps control of the remaining five-chain. The exact future margin for
player 1 is **+3**. With the existing scores, the projected final margin for
player 0 is +9.

The default capture oracle now proves this at depth zero in one node:

```sh
./target/release/shark analyze --load examples/handout.r818 --depth 0 --nodes 1 --json
```

To explore the choice interactively:

```sh
./target/release/shark play --human both --load examples/handout.r818
```

Use `hint`, enter a move, and compare the next hint. `undo` restores the
decision so you can try taking the available box instead.

## Five long chains

```sh
./target/release/shark analyze --load examples/five-chains.r818 --unlimited --json
```

All 25 boxes remain, arranged as five independent five-chains. The exact
future margin for the opener is **−9**. Component evaluation solves this in one
search node, with no external database.

After opening the first chain, the responder's exact margin is **+9**. This is
also recognized directly, while retaining the two-box handout option:

```sh
./target/release/shark analyze --load examples/five-chains.r818 BA --depth 0 --nodes 1 --json
```

## A short chain among long chains

```sh
./target/release/shark analyze --load examples/mixed-chains.r818 \
  --depth 0 --nodes 10000 --tt-mb 2 --json
```

All 25 boxes remain, arranged as a one-chain, a four-chain and four five-chains.
The exact future margin is **+7** and `AB` is an optimal opening. The short chain
requires the broader [component solver](../docs/component-endings.md), which
searches every distinct cut and keeps the control choices. Disabling it with
`--no-component-endings` leaves this root unresolved at depth zero.

## Opening a junction

```sh
./target/release/shark analyze --load examples/three-arms.r818 \
  --depth 0 --quiescence-plies 8 --nodes 10000 --tt-mb 2 --json
```

Seven live boxes form three arms joined at a degree-three box. No safe move
exists. The optional [tactical extension](../docs/frontier-search.md) proves
future margin **+3** with move `CF`, using 44 nodes at explicit depth zero.
The default depth-zero horizon leaves this position unresolved. The extension
remains opt-in because its broader playing results did not justify a new default.

## Proving every remaining box

```sh
./target/release/shark analyze --load examples/ladder.r818 \
  --depth 1 --nodes 100 --tt-mb 2 --no-capture-prefixes --no-component-endings --json
```

Six live boxes form a ladder with seven undrawn edges. Cutting `CD` leaves a
closed six-box loop for the opponent to open. That move guarantees all six
boxes. The default [all-box cutoff](../docs/material-bounds.md) proves **+6** in
three visits at depth one. Adding `--no-material-bounds` gives the same value
as an estimate in nine visits: other alternatives still have unresolved leaves.
