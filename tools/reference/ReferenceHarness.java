package TheShark;

import java.io.File;
import java.io.OutputStream;
import java.io.PrintStream;
import java.util.ArrayList;
import java.util.Collections;
import java.util.HashSet;
import java.util.List;
import java.util.Locale;
import java.util.Random;

/** Offline adapter around the original engine; deliberately does not request scores. */
public final class ReferenceHarness {
    private static final int SIDE = 5;
    private static int checks;

    private static void check(boolean condition, String context) {
        checks++;
        if (!condition) {
            throw new AssertionError(context);
        }
    }

    private static DotsIncredible engine() {
        // Client mode initializes metadata only. No evaluation/server methods are called.
        return new DotsIncredible(null, 3, new String[0], 0, 0, 0, true);
    }

    /** Geometric model, independent of Shark's region masks and box-counting code. */
    private static final class Oracle {
        long drawn;
        int[] score = new int[2];
        int player;
        int turns;

        Oracle() {}

        Oracle(Oracle other) {
            drawn = other.drawn;
            score = other.score.clone();
            player = other.player;
            turns = other.turns;
        }

        static int index(String move) {
            int row = move.charAt(0) - 'A';
            int col = move.charAt(1) - 'A';
            return (row & 1) == 0
                ? (row / 2) * SIDE + col / 2
                : SIDE * (SIDE + 1) + (row / 2) * (SIDE + 1) + col / 2;
        }

        boolean has(String move) {
            return (drawn & (1L << index(move))) != 0;
        }

        int completed() {
            int count = 0;
            for (int row = 0; row < SIDE; row++) {
                for (int col = 0; col < SIDE; col++) {
                    long mask = (1L << (row * SIDE + col))
                        | (1L << ((row + 1) * SIDE + col))
                        | (1L << (SIDE * (SIDE + 1) + row * (SIDE + 1) + col))
                        | (1L << (SIDE * (SIDE + 1) + row * (SIDE + 1) + col + 1));
                    if ((drawn & mask) == mask) {
                        count++;
                    }
                }
            }
            return count;
        }

        int play(String move) {
            check(!has(move), "oracle duplicate " + move);
            int before = completed();
            drawn |= 1L << index(move);
            int captured = completed() - before;
            score[player] += captured;
            if (captured == 0) {
                player ^= 1;
                turns++;
            }
            return captured;
        }
    }

    private static List<String> moves() {
        List<String> moves = new ArrayList<String>();
        for (int row = 0; row <= 2 * SIDE; row++) {
            for (int col = 0; col <= 2 * SIDE; col++) {
                if (((row + col) & 1) == 1) {
                    moves.add("" + (char) ('A' + row) + (char) ('A' + col));
                }
            }
        }
        return moves;
    }

    private static int remaining(String[] names, Oracle oracle) {
        int mask = 0;
        for (int bit = 0; bit < names.length; bit++) {
            if (!oracle.has(names[bit])) {
                mask |= 1 << bit;
            }
        }
        return mask;
    }

    private static void state(DotsIncredible engine, Oracle oracle, String context) {
        check(engine.playStatus.core == remaining(DotsIncredible.coreMoveNames, oracle), context + " core");
        check(engine.playStatus.corner == remaining(DotsIncredible.cornerMoveNames, oracle), context + " corner");
        check(engine.playStatus.edge == remaining(DotsIncredible.edgeMoveNames, oracle), context + " edge");
        check(engine.getScore(0) == oracle.score[0], context + " score0");
        check(engine.getScore(1) == oracle.score[1], context + " score1");
        check(engine.getToMove() == oracle.player, context + " player");
        check(engine.getTurn() == oracle.turns, context + " turns");
        check(engine.playCountBoxes() == oracle.completed(), context + " boxes");
        check(engine.gameOver() == (Long.bitCount(oracle.drawn) == 60), context + " game over");
        check(engine.getMoves().length == Long.bitCount(oracle.drawn), context + " history length");
    }

    private static void smoke(PrintStream output) throws Exception {
        DotsIncredible engine = engine();
        List<String> moves = moves();
        List<String> encoded = new ArrayList<String>();
        Collections.addAll(encoded, DotsIncredible.coreMoveNames);
        Collections.addAll(encoded, DotsIncredible.cornerMoveNames);
        Collections.addAll(encoded, DotsIncredible.edgeMoveNames);
        check(encoded.size() == 60, "60 region bits");
        check(new HashSet<String>(encoded).equals(new HashSet<String>(moves)), "region partition covers grid");
        for (String move : moves) {
            check(move.equals(engine.convertMoveFromGolem(engine.convertMoveToGolem(move))), "notation round trip");
        }
        state(engine, new Oracle(), "empty");
        check(engine.takebackMove() == -1, "empty undo");
        check(engine.replayMove() == -1, "empty redo");
        for (String invalid : new String[] {"", "A", "AAA", "AA", "BB", "ZZ", "KL", "LJ", "A@"}) {
            check(engine.playMove(invalid) < 0, "reject " + invalid);
            state(engine, new Oracle(), "rejected " + invalid);
        }
        Oracle first = new Oracle();
        check(engine.playMove("ab") == first.play("AB"), "lowercase move");
        check(engine.playMove("AB") < 0, "reject duplicate");
        state(engine, first, "duplicate unchanged");

        Random random = new Random(0x534841524bL);
        int doubleCaptures = 0;
        for (int game = 0; game < 256; game++) {
            engine.resetGame();
            Oracle[] states = new Oracle[61];
            int[] captures = new int[60];
            states[0] = new Oracle();
            state(engine, states[0], "reset");
            Collections.shuffle(moves, random);
            for (int ply = 0; ply < 60; ply++) {
                String move = moves.get(ply);
                states[ply + 1] = new Oracle(states[ply]);
                captures[ply] = states[ply + 1].play(move);
                check(engine.isCapture(move) == (captures[ply] > 0), "capture preview " + move);
                state(engine, states[ply], "preview unchanged");
                check(engine.playMove(move) == captures[ply], "capture count " + move);
                state(engine, states[ply + 1], "game " + game + " ply " + ply);
                if (captures[ply] == 2) {
                    doubleCaptures++;
                }
            }
            for (int ply = 59; ply >= 0; ply--) {
                check(engine.takebackMove() == captures[ply], "undo capture");
                state(engine, states[ply], "undo " + ply);
            }
            check(engine.takebackMove() == -1, "undo exhausted");
            for (int ply = 0; ply < 60; ply++) {
                check(engine.replayMove() == captures[ply], "redo capture");
                state(engine, states[ply + 1], "redo " + ply);
                check(engine.getMoves()[ply].equals(moves.get(ply)), "redo move order");
            }
            check(engine.replayMove() == -1, "redo exhausted");

            if (game % 64 == 0) {
                for (int ply = 59; ply >= 30; ply--) {
                    engine.takebackMove();
                }
                File saved = File.createTempFile("shark-reference-", ".game");
                try {
                    engine.writeGame(saved);
                    engine.resetGame();
                    engine.readGame(saved);
                    state(engine, states[30], "reload partial game");
                    for (int ply = 30; ply < 60; ply++) {
                        check(engine.replayMove() == captures[ply], "reload redo");
                        state(engine, states[ply + 1], "reload history");
                    }
                } finally {
                    check(saved.delete(), "delete temporary game");
                }
            }
        }
        check(doubleCaptures > 0, "double captures exercised");
        output.println("{\"status\":\"ok\",\"scope\":\"rules-and-encoding\",\"games\":256,"
            + "\"plies\":15360,\"double_captures\":" + doubleCaptures + ",\"checks\":" + checks + "}");
    }

    private static void emit(PrintStream output, DotsIncredible engine, int ply, String move, int captures) {
        output.printf(Locale.ROOT,
            "{\"ply\":%d,\"move\":%s,\"captures\":%d,\"core\":\"%06x\",\"corner\":\"%04x\","
                + "\"edge\":\"%05x\",\"scores\":[%d,%d],\"to_move\":%d,\"turns\":%d,\"completed_boxes\":%d}%n",
            ply, move == null ? "null" : "\"" + move.toUpperCase(Locale.ROOT) + "\"", captures,
            engine.playStatus.core, engine.playStatus.corner, engine.playStatus.edge,
            engine.getScore(0), engine.getScore(1), engine.getToMove(), engine.getTurn(), engine.playCountBoxes());
    }

    public static void main(String[] args) throws Exception {
        PrintStream output = System.out;
        // Legacy redo methods print diagnostics; keep JSON output machine-readable.
        System.setOut(new PrintStream(new OutputStream() {
            public void write(int value) {}
        }));
        try {
            if (args.length == 1 && args[0].equals("smoke")) {
                smoke(output);
            } else if (args.length == 1 && args[0].equals("notations")) {
                DotsIncredible engine = engine();
                for (String move : moves()) {
                    output.println("{\"move\":\"" + move + "\",\"golem\":\"" + engine.convertMoveToGolem(move) + "\"}");
                }
            } else if (args.length >= 1 && args[0].equals("replay")) {
                DotsIncredible engine = engine();
                emit(output, engine, 0, null, 0);
                for (int ply = 1; ply < args.length; ply++) {
                    int captures = engine.playMove(args[ply]);
                    if (captures < 0) {
                        throw new IllegalArgumentException("Rejected move at ply " + ply + ": " + args[ply]);
                    }
                    emit(output, engine, ply, args[ply], captures);
                }
            } else {
                throw new IllegalArgumentException("Expected smoke, notations, or replay [moves...]");
            }
        } finally {
            System.setOut(output);
        }
    }
}
