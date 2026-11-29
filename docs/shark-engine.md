# Recovering The Shark

## Reference source

The public Rust snapshot uses checked-in fixtures. Fresh reference runs require
the separate original Java distribution.

The active implementation in the supplied Java build list is
`SharkSrc/source/TheShark/DotsIncredible.java`. The Swing application credits
William Fraser and identifies itself as version `20170707`.

`DotsIncredible2.java` declares the same public class name as
`DotsIncredible.java`, imports an absent SevenZip library, and is excluded from
the original `DotsIncredible.list`. It is an alternate source snapshot, not a
second engine to compile into the reference build.

The reference build uses the original source list, bundled servlet API and
Jericho JARs, plus a separate test adapter. It targets Java 8 bytecode to retain
the historical applet API. The adapter uses the client-mode constructor only
to initialize small metadata tables. It does not call the server or request
scores, allocate the historical large hash tables, or generate map files.

## Board and position model

The principal configuration is `size = 3`, giving a full 5×5 box board. The
source contains tables for other sizes, but `main()` explicitly rejects sizes
other than 3. Several counting and boundary routines are specialized for that
size. Supporting the other sizes needs separate verification.

Unlike the old Rust scratchpad, a set bit in Shark means **an edge remains
available**. Drawing an edge clears its bit. The three vectors partition all
60 edges:

| Vector | Bits | Meaning |
| --- | ---: | --- |
| `core` | 24 | Edges of the central 3×3 box region, including its boundary |
| `corner` | 16 | Four edges around each of the four corner boxes |
| `edge` | 20 | Four clockwise side strips, five edges per strip |

The packed position used by `ScoutPosition.toLong()` is
`core | (corner << 24) | (edge << 40)`. An empty board is
`ffffff ffff fffff`; a completely drawn board is `0 0 0`.

Moves are named by row and column on an 11×11 interleaved grid, from `A` to
`K`. Dots have two even coordinates; box centers have two odd coordinates;
edges have one of each. `AB BA CB BC` surrounds the top-left box. A capture
adds one or two boxes and keeps the same player to move. `GameStatus.turn`
counts noncapturing moves, not total edges drawn.

The `uberCoreMoveNames`, `uberCornerMoveNames`, and `uberEdgeMoveNames` arrays
define the exact vector bit ordering. Preserve this ordering at compatibility
boundaries even if the native engine uses a different internal representation.

## What makes this Shark

The original engine combines several layers. A generic alpha–beta solver alone
would leave much of the original work behind.

| Layer | Original entry points | Role |
| --- | --- | --- |
| State and gameplay | `innerPlayMove`, `playMove`, `takebackMove`, `replayMove`, `countBoxes` | Rules, history, scoring, and vector encoding |
| Coordinate conversion | `convertMoveToGolem`, `convertMoveFromGolem` | Little Golem move notation |
| Geometric symmetry | `flipCore`, `flipCorner`, `flipEdges` | Transform all three regions consistently |
| Core compression | `generateMaps` | Symmetry, capture elimination, hourglass reductions, and dependency ordering |
| Corner compression | `generateMaps` | Capture and equivalent corner-pattern reductions |
| Side compression | `makeBorderIndex`, `edgemap`, `edgeinvertmap` | Compress each side conditional on its adjacent core and corner edges |
| Capture propagation | `chaseTail`, `handleExitWound` | Propagate reductions across region boundaries |
| Strategic captures | `findLoony`, `scout1Cap`, `scout2Cap` | Account for control choices, including two-box and four-box handouts |
| Search | `scout1`, `scout2`, `initHash`, `putBook` | Bound-aware search, transpositions, and opening-book integration |
| Retrograde evaluation | `analyze`, `handleCornerMoves`, `handleEdgeMoves`, `handleCoreBorderMoves`, `handleCoreInteriorMoves` | Compute score slices over compressed positions |
| Persistent storage | `PrintData`, `ZipPrintData`, `Bus`, `getScores` | Read and write compressed score data with a bounded memory workspace |
| Applications | Swing frame, applet, servlet, `Golem` | Playing UI, remote evaluation, and online-game integration |

Core compression is more than grouping rotations and reflections. The source
declares 208,861 core representatives for size 3 and 5,791 corner
representatives. Entries also pack symmetry and capture metadata. The side
state space depends on surrounding boundaries, so the regions cannot be
treated as independent subgames in general.

The `scout1`/`scout2` family stores distinct bounds and treats control-changing
capture options explicitly. Preserve those score conventions before replacing
the search with a superficially similar negamax implementation.

## Reference validation

The offline harness exercises the actual original gameplay methods, with an
independent oracle based on a geometric 5×5 board. The oracle discovers legal
edges and boxes from grid coordinates, rather than copying Shark's counting
code. Checks cover:

- Full-game state and capture agreement across 256 deterministic shuffled games.
- Exact raw vector agreement at every checked state.
- Previewing captures without changing game state.
- Undoing and replaying complete games, including extra turns and double captures.
- Rejected moves leaving state intact and reset restoring the empty position.
- Saving and reloading partially undone games, including replay history.

The replay command emits JSON lines to support differential testing as the new
engine takes shape. This first reference layer covers rules and encoding only.
The native implementation now has independent tests for exact endgame
handouts and search bounds; see [the native design](native-engine.md).
Differential coverage of Shark's map reductions, scout search, score files,
and opening books still needs separate reference work.

## Data and build constraints

The checkout does not contain `Maps3.zip`, `Opening.book3`, its companion book,
or the large score slices expected by the original application. Map generation
exists in the source; reconstructing score data is a distinct task from
building the program. An executable reference is not evidence that full
playing strength has been restored.

Keep generated files outside `SharkSrc/`. Do not run the historical Makefile's
online play, server, packaging, or synchronization targets as part of local
validation. Those targets embed historical directories and service addresses.
