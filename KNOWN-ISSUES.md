# Known issues

The known limitations of cellsmith. Each entry carries enough context to act on without
reconstructing the investigation: what was observed, why it matters, and — where the fix is a
judgement rather than a correction — what the choice actually is.

Remove an entry when it is resolved, or when it becomes a pull request of its own.

## The conflation warning is silent for general arcs

`-ic` and `-vector` reach exactly a block's `-pinlist`, so a block cannot state an internal node
the cell does not `expose`. The warning that reports this counts the firings that collide on one
emitted block, and for the measured classes the general pass has already chosen ONE representative
firing per transition before the block sink sees it, so a general block always arrives carrying a
single firing and never counts as a conflation. Leakage states one block per rest state with no
such choice, which is why it is the only class that conflates in a run without `--when`: the ICM
cell from examples/cells.toml with its `expose` list removed and `constraint_arcs = true` reports
38 conflated leakage blocks over 118 measurements and nothing else, while the same run under
`--when` reports 330 blocks over 898 measurements — 40 combinational, 158 hidden, 10 setup, 10
hold, 74 min_pulse_width and the same 38 leakage.

## Seed settling runs sequentially

`explore`'s seeding phase settles each pooled candidate one at a time, though no settle depends on
another. `settle` is the expensive part — one walk per candidate — and the BFS levels
below already run their toggles in parallel, so the seeding phase is the odd one out.

The parallel form mirrors the level pipeline directly: collect
`pool.par_iter().filter_map(|input| settle(&stepped, &input.project_to(&full_names)))` into a
`IndexSet`, then drain it into `prev` and the frontier. Same seed set — the set dedups candidates
settling to one state, which is what the `Vacant` entry does — and the frontier keeps the pool's order,
which reaches the output and so has to be the same on every run.

The benefit is unmeasured: what share of analyse time the seeding phase holds is not known. The
criterion benches can measure it.
