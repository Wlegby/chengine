import csv
import re
import statistics

game_id = 0
records = []

with open("games.pgn", encoding="utf-8") as f:
    ply = 0
    for line in f:
        if line.startswith("[Event "):
            game_id += 1
            ply = 0
            continue

        # Matches comments like: {+0.75/8 0.382s, n=252416, nps=0}
        for comment in re.findall(r"\{([^}]+)\}", line):
            ply += 1
            m = re.search(r"(\d+\.\d+)s,\s*n=(\d+)", comment)
            if not m:
                continue

            time_s = float(m.group(1))
            nodes = int(m.group(2))

            # Skip book / instant moves with 0 nodes or 0.000s
            if nodes == 0 or time_s == 0.0:
                continue

            nps = round(nodes / time_s)
            records.append((game_id, ply, nodes, time_s, nps))

with open("nps_data.csv", "w", newline="", encoding="utf-8") as out:
    writer = csv.writer(out)
    writer.writerow(["game_id", "ply", "nodes", "time_s", "nps"])
    writer.writerows(records)

nps_vals = [r[4] for r in records]
print(f"Games: {game_id} | Valid moves: {len(records)}")
print(f"Mean NPS:   {statistics.mean(nps_vals):,.0f}")
print(f"Median NPS: {statistics.median(nps_vals):,.0f}")
print(f"Min / Max:  {min(nps_vals):,} / {max(nps_vals):,}")
