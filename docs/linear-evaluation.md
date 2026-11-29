# Calibrated frontier evaluation

`Evaluation::Linear` is an experimental library evaluator. Its first calibration
improves prediction on held-out 3×3 graphs but loses the initial 5×5 playing
comparison. The CLI and default searcher retain neutral horizons. Better small
board prediction alone is insufficient evidence of stronger full board play.

## Model and proof contract

The model uses 48 graph-local features: live box degrees, edge endpoint degrees,
safe moves, chains, loops, paths between junctions or ground, component counts,
and parity interactions. Runtime extraction uses fixed arrays and masks; it
does not canonicalize a graph or load a table. The projected chain/tempo features
are hypotheses, not structural theorems or admissible bounds.

If captures are available, the evaluator computes the value of collecting all
immediate captures before predicting the residual. This greedy policy is an
estimate: it can miss a control-changing handout. A recognized residual ending
still does not certify that the greedy prefix was optimal. Every horizon result
retains `full = false`, including a numerically correct prediction. Capture
prefixes and exact ending proofs remain separate search operations.

The prediction is projected into the range and parity of the remaining boxes.
This restriction is necessary for a possible final margin, but supplies no proof
of that margin. Features and estimates preserve rotations, reflections and
corner swaps, so the existing cache equivalences remain valid.

## Bounded calibration

The new `eval_calibration` example loads and verifies an existing small exact
graph table; it does not enumerate or solve a new state space. Its caps are
500,000 sampled masks and a cooperative 120-second deadline, with the existing
load/verification byte, state and transition limits. Tables larger than nine
live boxes or 24 edges are
rejected. Use the [audited complete 3×3 table](capture-normalization.md):

```sh
cargo run --release -p shark-engine --example eval_calibration -- \
  .build/prefix3-complete.r818gt --samples 100000 --seed 831818 --time-ms 120000
```

Sampling chooses a remaining-edge count uniformly, then a physical subset of
that size. Only nonterminal positions without immediate captures supply labels.
Full canonical graph keys deduplicate examples; duplicate keys must have identical
features and values. A fixed checksum of the complete key assigns 60% of groups
to training and 20% each to validation and test. Symmetric copies cannot cross
partitions. This sampled distribution is not the distribution of competitive
5×5 opening positions.

Ridge regression fits the training groups. Validation RMSE selects one of five
predeclared regularization strengths; the test group is evaluated afterward.
The tool prints coefficients and metrics as JSON, without installing a model.
The recorded runtime constants round those coefficients to seven significant
digits in `f32`; the full fit is retained in the measurement record.

The first run makes 100,000 queries, finds 33,740 quiet positions with zero table
misses, and retains 9,353 distinct graphs: 5,683 training, 1,840 validation and
1,830 test groups. Selected regularization is 0.001. Test RMSE is 1.578 boxes;
projected mean absolute error is 1.105 boxes, compared with 2.845 for zero.
Calibration including table verification takes 3.019 seconds locally. These are
prediction measurements on small graphs, not playing-strength measurements.

## Playing comparison

`arena --candidate linear` compares the model with the current default player.
Both sides use PVS, exact opened endings, capture prefixes, component search,
corner symmetry, dual bounds and 2 MiB tables. Only horizon evaluation differs.
`--candidate linear-identity` uses the default on both sides; older arena
candidate profiles retain their earlier controls.

```sh
cargo run --release -p shark-engine --example arena -- \
  --candidate linear --pairs 8 --seed 83000 --nodes 10000
cargo run --release -p shark-engine --example arena -- \
  --candidate linear --pairs 8 --seed 84000 --nodes 1000000 --time-ms 10
```

The first pilot scores 5/11 at equal nodes and 7/9 under the time cap. Mean model
margins are −5.125 and −2 boxes, respectively. Equal-node analysis costs 0.521
seconds for the model versus 0.256 for the baseline. In that set, the model
offers boxes with a safe alternative on 16 moves versus four for the baseline.
The identity control splits 4/4, with opposite margins within each pair and
identical work counters.

The frozen model then plays independent holdout starts, with sides swapped
within each pair. The six varied-opening sets contain 640 games:

| Budget, safe opening length, seeds | Model wins / default wins | Mean model margin | Paired bootstrap 95% interval |
| --- | ---: | ---: | ---: |
| 10,000 nodes, 8 moves, 85000–85063 | 60 / 68 | −1.8281 | [−3.1250, −0.5625] |
| 10 ms, 8 moves, 87000–87063 | 46 / 82 | −2.3906 | [−3.4688, −1.3125] |
| 10,000 nodes, 8 moves, 86000–86063 | 48 / 80 | −2.5313 | [−3.7656, −1.3281] |
| 10 ms, 8 moves, 88000–88063 | 50 / 78 | −1.9688 | [−3.1406, −0.8281] |
| 10,000 nodes, 20 moves, 89000–89031 | 25 / 39 | −2.2813 | [−4.2500, −0.4688] |
| 10 ms, 20 moves, 90000–90031 | 28 / 36 | −1.7188 | [−3.4375, −0.0313] |

Timed searches also have a 1,000,000-node cap. Across these starts the model
scores 133/187 at fixed nodes (mean −2.2 boxes) and 124/196 under time limits
(mean −2.0875). All six paired margin intervals are negative. The intervals
resample complete pairs 10,000 times; they describe these starts, opponent and
budgets, not a general rating. This evidence rejects promoting this model.

Two additional 64-game sets repeat the empty board. At 100,000 nodes per move
the result is 32/32, mean +1 box, costing 47.079 versus 15.243 analysis seconds.
At 50 ms the result is 11/53, mean −2.78125. Repeating that single start supplies
no independent opening sample; deterministic repeated margins and their
bootstrap interval are not playing-strength uncertainty estimates.

The local measurement record retains
the fit, deployed coefficients, commands, source/binary/data hashes, raw games,
resource measurements and explicit validation scope. Generalization from small
graphs and avoiding needless sacrifices both need further work; neither a
better fit nor a deeper neutral search proves that either problem is solved.

Validation passes all 90 engine release tests and seven focused debug tests.
This includes the new mode on every 2×2 mask and both players against independent
full-score minimax, the 512 subsets of a nine-edge 5×5 ending, independent
PVS/plain horizon comparisons, cache symmetry, score range/parity and resource
limits. Rebuilding the trainer reproduces every coefficient, split and accuracy
metric. Invalid arguments and an interrupted load emit no model. Workspace
Clippy with warnings denied and formatting checks pass; a new complete workspace
test run is not claimed.

No full 5×5 solve or census is run. The model supplies no reduction in persistent
state count, storage or verification work, so full-solve estimates are unchanged.

The later [root-ordering experiment](root-ordering.md) uses the same frozen
model only to break root move-ordering ties. It keeps neutral horizons, counts
auxiliary predictions against the node budget, and exposes optional rounded
and fine modes through the CLI. Its fixed-node gains, inconclusive timed
results and mode-dependent empty-board outcomes are separate evidence from
this frontier evaluator. The default remains natural root ordering.
