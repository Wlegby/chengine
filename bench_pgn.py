#!/usr/bin/env python3
import argparse
import csv
import re
import subprocess
import time
import chess.pgn


def run_uci_search(proc, fen, moves_uci, go_cmd):
    if fen:
        pos_cmd = f"position fen {fen}"
    else:
        pos_cmd = "position startpos"
    if moves_uci:
        pos_cmd += " moves " + " ".join(moves_uci)

    proc.stdin.write(pos_cmd + "\n")
    proc.stdin.write("isready\n")
    proc.stdin.flush()
    while proc.stdout.readline().strip() != "readyok":
        pass

    t0 = time.perf_counter()
    proc.stdin.write(go_cmd + "\n")
    proc.stdin.flush()

    nodes = 0
    depth = 0
    bestmove = ""

    while True:
        line = proc.stdout.readline()
        if not line:
            break
        line = line.strip()

        if line.startswith("info "):
            m_nodes = re.search(r"\bnodes (\d+)", line)
            if m_nodes:
                nodes = int(m_nodes.group(1))
            m_depth = re.search(r"\bdepth (\d+)", line)
            if m_depth:
                depth = int(m_depth.group(1))
        elif line.startswith("bestmove "):
            elapsed = time.perf_counter() - t0
            parts = line.split()
            bestmove = parts[1] if len(parts) > 1 else ""
            return bestmove, depth, nodes, elapsed

    return bestmove, depth, nodes, time.perf_counter() - t0


def main():
    parser = argparse.ArgumentParser(description="Benchmark UCI engine NPS on exact positions from a PGN.")
    parser.add_argument("engine", help="Path to UCI engine binary")
    parser.add_argument("pgn", help="Path to input PGN file")
    parser.add_argument("-o", "--output", required=True, help="Output CSV file")
    parser.add_argument("--max-games", type=int, default=10, help="Max number of games to replay (default: 10)")
    parser.add_argument("--skip-plies", type=int, default=4, help="Skip first N opening plies per game (default: 4)")

    limit = parser.add_mutually_exclusive_group(required=True)
    limit.add_argument("--depth", type=int, help="Fixed search depth (e.g. 8) — identical search tree on both machines")
    limit.add_argument("--movetime", type=int, help="Fixed time per move in ms (e.g. 300)")

    args = parser.parse_args()
    go_cmd = f"go depth {args.depth}" if args.depth else f"go movetime {args.movetime}"

    proc = subprocess.Popen(
        [args.engine],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        text=True,
        bufsize=1,
    )

    # Initialize UCI
    proc.stdin.write("uci\n")
    proc.stdin.flush()
    while proc.stdout.readline().strip() != "uciok":
        pass

    rows = []
    with open(args.pgn, encoding="utf-8") as pgn_file:
        for game_id in range(1, args.max_games + 1):
            game = chess.pgn.read_game(pgn_file)
            if game is None:
                break

            # Reset TT / engine state between games
            proc.stdin.write("ucinewgame\nisready\n")
            proc.stdin.flush()
            while proc.stdout.readline().strip() != "readyok":
                pass

            fen = game.headers.get("FEN") if game.headers.get("SetUp") == "1" else None
            moves_uci = []

            for ply, move in enumerate(game.mainline_moves(), start=1):
                if ply > args.skip_plies:
                    bestmove, depth, nodes, elapsed = run_uci_search(proc, fen, moves_uci, go_cmd)
                    if nodes > 0 and elapsed > 0:
                        nps = round(nodes / elapsed)
                        rows.append((game_id, ply, bestmove, depth, nodes, round(elapsed, 4), nps))

                moves_uci.append(move.uci())

            print(f"Finished game {game_id}/{args.max_games} ({len(rows)} positions benchmarked)")

    proc.stdin.write("quit\n")
    proc.stdin.flush()
    proc.wait()

    with open(args.output, "w", newline="", encoding="utf-8") as out:
        writer = csv.writer(out)
        writer.writerow(["game_id", "ply", "bestmove", "depth", "nodes", "time_s", "nps"])
        writer.writerows(rows)

    print(f"Saved {len(rows)} rows to {args.output}")


if __name__ == "__main__":
    main()
