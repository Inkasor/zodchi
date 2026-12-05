# Check CPU budgets

Operators can place a JSON object in `check-cpu-budget.json` in the Zodchi home, or in `check-cpu-budgets/<repository-slug>.json` under that home. Each object must contain exactly the integer fields `percent` (1 through 100) and `jobs` (1 through 256). If both files exist, each field uses the smaller value. Missing files impose no budget; unreadable or invalid files stop the affected check. Replace complete files atomically instead of editing a live file in place. Reads are snapshots and do not create or migrate policy files.

The budget applies to the admitted check process tree in its existing containment. On Windows, a note reports whether the existing job accepted the requested hard cap. A parent job, operating system quota, or restricted CPU eligibility can impose tighter limits, so acceptance does not establish a percentage of the whole machine. A rejected or unavailable native control leaves a hints-only run without a hard-rate guarantee. There is no aggregate limit across lanes.

The jobs value caps comparable defaults for Cargo builds, Rust tests, and Rayon when their existing values are positive decimal integers. Opaque values are preserved. The note reports the requested hint ceiling, not measured concurrency; explicit tool flags and jobservers are unchanged.

For load measurement, use a private temporary home and fixture repository through normal admitted verification. Keep the slot count, lane, checkout, and cache identical and warm the path first. Run the following fixed probe once without a budget and once with a jobs value of one and a Windows percentage low enough to constrain the workers. It deliberately ignores tool hints and measures native containment:

```bash
(for ((i=0; i<100000; i++)); do :; done) & a=$!
(for ((i=0; i<100000; i++)); do :; done) & b=$!
wait "$a" && wait "$b"
```

Use the usual check deadline as a backstop. Record the host OS, logical CPU count, requested budget, native-control note, workload size, exit and elapsed evidence, and owned-tree CPU time if available. Report fallback or inconclusive results as observations; elapsed time alone does not establish enforcement.
