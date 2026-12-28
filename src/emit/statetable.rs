//! Unified joint state-table model for a sequential cell — the single source the Liberty renderer
//! and the behavioural Verilog draw from, built at **emission time** from the analysed cell.
//!
//! A cell's hysteretic signals (its **state variables**: outputs and internal nodes on a dependency
//! cycle, as classified in [`crate::logic::regions`]) are folded into ONE joint next-state table. Each
//! `StateRow` pairs a primary-input pattern and a current-state pattern with a per-node next-state
//! action (`H`/`L`/`N` = drive-high/drive-low/hold, or `-` = unconstrained here). Every state variable,
//! whether output or internal, keeps its own name as its state-table node.
//!
//! CONSTRUCTION. The rows are built by **cover algebra**. Each node's three
//! minimised region covers (on/off/hold, cached on [`StateRegions`]) are re-based onto one **shared
//! header** — the input nodes followed by the state signals' original names — renamed so their single
//! output column carries the node's original name, then stacked (`Cover::extend`) into three
//! multi-output F covers (ON/OFF/HOLD). Each is Espresso joint-minimised independently (cube-shared
//! across nodes), and every resulting cube is folded into a row keyed by its input pattern: each
//! asserted output column stamps that node's slot with the pass's action, the same key accumulating
//! across passes. Unstamped slots stay `-`.
//!
//! A `-` in a next field is legal Liberty and defers that node: Liberty resolves next-state PER OUTPUT,
//! so a node reads the first row specifying it non-`-` and `-` lets a lower-priority row decide (Vol.1
//! §5; the master-slave `CP(R)`/`CPN(F)` split-row example). Because on/off/hold are disjoint per node,
//! no node is ever stamped two different definite actions.
//!
//! LIBERTY SPEC FACTS (verified against the Liberty User Guide Vol.1 2017.06 §5 pp.5-23..5-33 and the
//! Liberty Reference Manual R-2020.09 p.217):
//! - A sequential cell carries exactly **one** `statetable` group; every state node of the cell is a
//!   column of that one table.
//! - Within each table field, node values are **space-separated**; whole rows are **comma-separated**.
//!   Master-slave example:
//!   `statetable ("D CP CPN", "MQ SQ") { table : "H/L R ~F : - - : H/L N,\ ..." }`
//! - Every node is resolved to a port through a `direction : internal` pin's `internal_node` attribute.
//!   A state OUTPUT cannot share its name with its node (the port already holds it), so it mints one —
//!   `Q` -> `Q_st` — and reads it through a `state_function`; a genuine internal node and a derived
//!   register keep their own names.
//!
//! EDGE REGISTERS. When [`crate::logic::edge`] has recognised a node as an edge-triggered register, that
//! register's node keeps its column but its rows come from the annotation (`EdgeRow`) rather than the
//! level cover pass: a capture cube stamps the active edge token (`R`/`F`) with the register's next
//! action, an off-edge cube the hold/async action. A register with one capture prints the off-edge on
//! that capture's inactive face (`~R`/`~F`); a register with more than one capture — both edges of one
//! clock, or captures spread across clocks — prints its off-edge with a `Level` `-` token AFTER its
//! capture groups, so first-match priority keeps the captures winning at the edges. Any folded master
//! vanishes entirely — no node, no column, no rows. The clock sits in the input header; the renderer
//! prints the token there, e.g. `... R H : - : H` / `... ~R - : - : N`. A register node is a state-table
//! node even when its region is non-hysteretic (a combinational output made sequential — the dual-edge
//! mux-DET Q).

use std::collections::{HashMap, HashSet};

use espresso_logic::{Anonymous, Cover, Minimizable, Minterm, Symbol};
use indexmap::IndexMap;

use crate::emit::RegionAction;
use crate::logic::arcs::Edge;
use crate::logic::regions::StateRegions;
use crate::model::AnalysedCell;

/// A single state node's next-state action in a joint row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Next {
    /// Drive the node high (the signal's `on` region — Liberty `H`).
    High,
    /// Drive the node low (the signal's `off` region — Liberty `L`).
    Low,
    /// Hold the node (the signal's `hold` region — Liberty `N`).
    Hold,
}

/// One row of the joint state table: an input pattern and a current-state pattern mapped to a
/// per-node next action. `inputs` is aligned to [`StateModel::input_nodes`], `current` and `next` to
/// [`StateModel::state_nodes`] (i.e. the state columns in node order). In `inputs`/`current`,
/// `Some(true)`/`Some(false)` are fixed levels and `None` is a don't-care (`-`); in `next`, `Some(_)`
/// is a definite action and `None` is a node this row leaves unconstrained (`-`, deferred to a
/// lower-priority row per Liberty's per-output resolution).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct StateRow {
    pub(crate) inputs: Vec<Option<bool>>,
    pub(crate) current: Vec<Option<bool>>,
    pub(crate) next: Vec<Option<Next>>,
}

/// The clock-edge token an [`EdgeRow`] prints in its clock column: the active edge (`Rise`/`Fall`) of a
/// capture row, the inactive face (`NotRise`/`NotFall`) of the off-edge (hold / async) row of a register
/// with one capture, or `Level` for the off-edge row of a register with more than one capture (which
/// names no clock face).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum EdgeTok {
    /// Rising clock edge — Liberty `R`.
    Rise,
    /// Falling clock edge — Liberty `F`.
    Fall,
    /// The non-rising face, on the off-edge (hold/async) row of a register with one capture, that capture
    /// on a rising edge — Liberty `~R`.
    NotRise,
    /// The non-falling face, on the off-edge (hold/async) row of a register with one capture, that capture
    /// on a falling edge — Liberty `~F`.
    NotFall,
    /// The off-edge (hold/async) row of a register with more than one capture: no clock face, printed as
    /// `-` in the clock column. The register's capture rows come before it, so Liberty first-match
    /// priority keeps them winning at the register's edges.
    Level,
}

/// One edge-triggered row of the joint state table: an [`EdgeCaptures`](crate::logic::edge::EdgeCaptures)'s
/// capture or off-edge behaviour. `inputs` is aligned to [`StateModel::input_nodes`], `current`/`next` to
/// [`StateModel::state_nodes`] — the same layout as [`StateRow`]. The register's `clock` sits in
/// `inputs` as a `None` placeholder; the renderer prints `token` in that column instead of a level. Every
/// next slot other than the register's own stays `None` (`-`, deferred), exactly as for the level rows.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct EdgeRow {
    pub(crate) clock: Symbol,
    pub(crate) token: EdgeTok,
    pub(crate) inputs: Vec<Option<bool>>,
    pub(crate) current: Vec<Option<bool>>,
    pub(crate) next: Vec<Option<Next>>,
}

/// One column of the joint state table, under both the names it answers to: the cell SIGNAL the column
/// carries and the TABLE NODE it prints under.
///
/// The two coincide for everything but a state output, whose node is minted (`Q` -> `Q_st`) because the
/// output pin already holds the signal's name. One entry carrying both is what keeps them in step: the
/// statetable header, the internal pin anchoring the column and the `state_function` reading it all name
/// the same node, while the region covers, the edge annotations and the row keys all name the same
/// signal.
#[derive(Debug)]
pub(crate) struct StateNode {
    /// The SIGNAL name, which the region covers, the edge annotations and the minterm row keys are
    /// written in.
    pub(crate) signal: Symbol,
    /// The TABLE-NODE name the statetable header prints. A state output mints it; a genuine internal
    /// state node and a derived register keep their signal's own name.
    pub(crate) node: Symbol,
}

/// The joint state-table model of a sequential cell: the input-node and state-node column headers, and
/// the deduplicated joint rows.
#[derive(Debug)]
pub(crate) struct StateModel {
    /// The primary-input columns: every primary input a level signal or an edge register reads.
    pub(crate) input_nodes: Vec<Symbol>,
    /// The state columns in `current`/`next` order, one [`StateNode`] each. Folded masters are excluded;
    /// recognised edge-register nodes keep their column.
    pub(crate) state_nodes: Vec<StateNode>,
    /// The joint level (level-sensitive) next-state rows, one per distinct input pattern, in the order the
    /// covers first yield each, which is the same on every run over one input and carries no meaning.
    /// Liberty resolves each node at the first row that specifies it, but no two level rows a state
    /// matches give one node different actions: a row's action for a node comes from a cube of that node's
    /// on, off or hold cover, those three regions are pairwise disjoint ([`crate::logic::regions`]), and
    /// each pass's joint cover is minimised with no don't-care set, so every cube stays inside its node's
    /// region. Which matching row comes first therefore never changes a node's next state. A level row and
    /// an edge row never set the same node, so where the level rows sit beside the edge rows decides
    /// nothing either.
    pub(crate) rows: Vec<StateRow>,
    /// The edge-triggered rows contributed by the cell's recognised edge registers. Within one register
    /// the capture rows come before the off-edge rows: a register with more than one capture writes its
    /// off-edge rows with a `-` clock column, which also matches at the edges, and Liberty's first-match
    /// lets the captures decide there only while they come first. An edge row sets its own register's
    /// next slot alone, so the rows of different registers sit in no particular order relative to each
    /// other. Empty for a cell with no collapsed master-slave pair.
    pub(crate) edge_rows: Vec<EdgeRow>,
}

impl StateModel {
    /// The table node `signal` prints under, or `None` where the table has no column for it — a folded
    /// master, or a signal that is no state variable at all.
    pub(crate) fn node_of(&self, signal: &Symbol) -> Option<&Symbol> {
        self.state_nodes
            .iter()
            .find(|col| col.signal == *signal)
            .map(|col| &col.node)
    }
}

/// Build the joint state-table model of a cell, or `None` if the cell has no state variable (a purely
/// combinational cell emits `function:`, never a `statetable`).
///
/// State signals are the cell's hysteretic [`signal_regions`](AnalysedCell::signal_regions) entries —
/// identical to [`crate::logic::resolve::state_variables`] by construction, so this reads the cached
/// `hysteretic` flag rather than re-running the classifier.
pub(crate) fn build_state_model(cell: &AnalysedCell) -> Option<StateModel> {
    // Behavioural edge annotation: the cell's recognised edge registers and the cell-level set of
    // internal level-sensitive masters folded away (empty when the cell opted out). A folded master
    // vanishes entirely — no node, no column, no rows; an edge-register node keeps its column but its
    // rows come from the annotation in (e), never the level cover pass in (d).
    let edge_regs = &cell.edge.captures;
    let folded: HashSet<Symbol> = cell.edge.folded.iter().cloned().collect();
    let edge_nodes: HashSet<Symbol> = edge_regs.iter().map(|er| er.node.clone()).collect();
    // A register node is ALWAYS a state-table node, whether or not its region is hysteretic: a
    // combinational output made sequential (the dual-edge mux-DET Q) is still a register column.
    let is_node = |sig: &Symbol, sr: &StateRegions| {
        (sr.hysteretic || edge_nodes.contains(sig)) && !folded.contains(sig)
    };
    // Registers factored out of read-gated outputs (the read-gate factorisation) that are not themselves
    // declared signals are first-class internal nodes: their edge rows flow through the name-driven
    // machinery in (e) exactly like a declared register's, and their cols name primary inputs. A declared
    // register reused by the factorisation is already a signal, so it is not re-appended here.
    let signal_names: HashSet<Symbol> = cell
        .signal_regions()
        .map(|(sig, _)| sig.name.clone())
        .collect();
    let derived_nodes: Vec<Symbol> = cell
        .edge
        .derived
        .iter()
        .map(|d| d.name.clone())
        .filter(|n| !signal_names.contains(n))
        .collect();

    // (a) State signals: the hysteretic signals and the (possibly non-hysteretic) edge-register nodes,
    // minus any folded master (absorbed into its register's capture, no column), plus the minted derived
    // registers.
    let mut state_names: HashSet<Symbol> = cell
        .signal_regions()
        .filter(|(sig, sr)| is_node(&sig.name, sr))
        .map(|(sig, _)| sig.name.clone())
        .collect();
    state_names.extend(derived_nodes.iter().cloned());
    if state_names.is_empty() {
        return None;
    }

    // (b) The state columns: every SURVIVING state node under both its names. A state OUTPUT cannot lend
    // its own name to the node — the output pin holds that name and reads the node through a
    // `state_function`, so node and pin must be distinguishable — and mints one instead (`Q` -> `Q_st`,
    // escalating past any real signal of that name; see [`crate::logic::mint_state_node`]). A genuine
    // internal state node and a derived register have no competing output pin, so each keeps its own
    // name. Folded masters are excluded.
    let output_names: HashSet<Symbol> = cell.outputs.iter().map(|o| o.name.clone()).collect();
    let mut taken: HashSet<Symbol> = cell
        .inputs
        .iter()
        .cloned()
        .chain(cell.outputs.iter().map(|o| o.name.clone()))
        .chain(cell.internals.iter().map(|o| o.name.clone()))
        .chain(derived_nodes.iter().cloned())
        .collect();
    // One [`StateNode`] per surviving state node, carrying the SIGNAL name the cover algebra and the edge
    // annotations key by beside the TABLE-NODE name the statetable header prints.
    let mut state_nodes: Vec<StateNode> = Vec::new();
    for (sig, sr) in cell.signal_regions() {
        if !is_node(&sig.name, sr) {
            continue;
        }
        let node = if output_names.contains(&sig.name) {
            let minted = crate::logic::mint_state_node(sig.name.as_str(), |n| taken.contains(n));
            taken.insert(minted.clone());
            minted
        } else {
            sig.name.clone()
        };
        state_nodes.push(StateNode {
            signal: sig.name.clone(),
            node,
        });
    }
    // The minted derived registers: each keeps its own name as its node, having no output pin to compete
    // with.
    for n in &derived_nodes {
        state_nodes.push(StateNode {
            signal: n.clone(),
            node: n.clone(),
        });
    }

    // (c) Column partition: a state-signal-named col is a current-value column (middle field); every
    // other col is an input-node column — I3 guarantees it is a primary input (minimise.rs invariant
    // I3), asserted below. Level (non-edge, non-folded) signals contribute their non-state cols; each
    // edge register additionally contributes its own non-state cols and its clock (which the level maths
    // never sees, the clock having been projected out of the cofactors). input_nodes = the union of
    // input-side cols.
    let mut input_cols: HashSet<Symbol> = HashSet::new();
    for (sig, sr) in cell.signal_regions().filter(|(_, sr)| sr.hysteretic) {
        if folded.contains(&sig.name) || edge_nodes.contains(&sig.name) {
            continue;
        }
        for col in &sr.cols {
            if !state_names.contains(col) {
                debug_assert!(
                    cell.inputs.contains(col),
                    "I3: non-state-signal state-table column {col} must be a primary input",
                );
                input_cols.insert(col.clone());
            }
        }
    }
    for er in edge_regs {
        for col in &er.cols {
            if !state_names.contains(col) {
                debug_assert!(
                    cell.inputs.contains(col),
                    "edge-register column {col} must be a primary input or a state node",
                );
                input_cols.insert(col.clone());
            }
        }
        for clock in er.clocks() {
            debug_assert!(
                cell.inputs.contains(clock),
                "edge-register clock {clock} must be a primary input",
            );
            input_cols.insert(clock.clone());
        }
    }
    let input_nodes: Vec<Symbol> = cell
        .inputs
        .iter()
        .filter(|i| input_cols.contains(*i))
        .cloned()
        .collect();

    // (d) Level rows via cover algebra (see the module doc), over the LEVEL signals only — the hysteretic
    // signals that are neither folded masters nor edge-register nodes. Shared header = the input nodes
    // followed by the state columns' SIGNAL names in node order, since the covers and the minterm keys
    // are written in those terms; edge-register nodes keep their header column (a level signal may
    // reference one) even though they contribute no level row.
    let level: Vec<LevelSignal> = cell
        .signal_regions()
        .filter(|(_, sr)| sr.hysteretic)
        .filter(|(sig, _)| !folded.contains(&sig.name) && !edge_nodes.contains(&sig.name))
        .map(|(sig, sr)| LevelSignal {
            name: sig.name.clone(),
            regions: sr,
        })
        .collect();
    let shared_header: Vec<Symbol> = input_nodes
        .iter()
        .cloned()
        .chain(state_nodes.iter().map(|col| col.signal.clone()))
        .collect();
    // Column layout: signal name -> slot index in node order, built once and shared by the level
    // pass (BY NAME output stamping) and the edge-row pass (input/current column splitting).
    let cols_layout = ColumnLayout::new(&input_nodes, &state_nodes);

    // Each pass stacks every level node's minimised region cover for one action into a single multi-output
    // F cover over the shared header, joint-minimises it, and folds each cube into `row_map`. A zero-cube
    // region cover (e.g. an empty hold set) contributes no column and is skipped — the fold reads outputs
    // BY NAME, so a missing column just means no cube asserts that node in that region.
    let passes: [CoverPass; 3] = [
        CoverPass {
            action: Next::High,
            pick: |sr| &sr.on,
        },
        CoverPass {
            action: Next::Low,
            pick: |sr| &sr.off,
        },
        CoverPass {
            action: Next::Hold,
            pick: |sr| &sr.hold,
        },
    ];

    let mut row_map: IndexMap<Minterm<Symbol>, Vec<Option<Next>>> = IndexMap::new();
    for CoverPass { action, pick } in passes {
        let mut labels: Vec<Symbol> = Vec::new();
        let mut joint: Option<Cover<Symbol, Symbol>> = None;
        for LevelSignal { name, regions } in &level {
            let cover = pick(regions);
            // rename_outputs needs a one-output header; a zero-cube cover has none — skip it.
            if cover.num_cubes() == 0 {
                continue;
            }
            let column = cover
                .clone()
                .rename_outputs::<Symbol, _>([name.as_str()])
                .expect("single-output region cover renames to one node name")
                .over_vars(shared_header.iter().map(Symbol::as_str));
            labels.push(name.clone());
            match joint.as_mut() {
                None => joint = Some(column),
                Some(acc) => acc.extend(&column),
            }
        }
        let Some(joint) = joint else { continue };
        debug_assert_eq!(
            joint
                .output_labels()
                .iter()
                .cloned()
                .collect::<HashSet<_>>(),
            labels.iter().cloned().collect::<HashSet<_>>(),
            "joint {action:?} cover carries exactly the stacked node names",
        );
        // Joint (multi-output, cube-shared) minimisation, falling back to the un-minimised cover.
        let minimised = joint.clone().minimize().unwrap_or(joint);
        for cube in minimised.cubes() {
            let slots = row_map
                .entry(cube.inputs().clone())
                .or_insert_with(|| vec![None; cols_layout.nodes.len()]);
            for (out, asserted) in cube.outputs().vars().iter().zip(cube.outputs().iter()) {
                if !asserted {
                    continue;
                }
                let i = cols_layout.node_index[out];
                // Accepted disjointness guarantee: on/off/hold are pairwise disjoint PER NODE, so a
                // slot is never stamped two DIFFERENT definite actions; overlapping cubes across passes
                // only ever re-stamp the same action into a slot.
                debug_assert!(
                    slots[i].is_none() || slots[i] == Some(action),
                    "state slot for {out} stamped conflicting next actions",
                );
                slots[i] = Some(action);
            }
        }
    }

    // The level rows, in the order the covers first yielded each (see `StateModel::rows`).
    // Each row reads its input and current levels off the shared-header key BY NAME (an absent column
    // reads `None` = `-`); unstamped next slots stay `None` (=> `-`), including every edge-register
    // node's slot — those are set only by (e).
    let rows: Vec<StateRow> = row_map
        .into_iter()
        .map(|(key, next)| StateRow {
            inputs: input_nodes.iter().map(|c| key.value_of(c)).collect(),
            current: state_nodes
                .iter()
                .map(|col| key.value_of(&col.signal))
                .collect(),
            next,
        })
        .collect();

    // (e) Edge rows from the register annotations. Each active edge (`captures`) contributes a capture
    // group: its on-cubes drive the register high at the active token, its off-cubes low. The off-edge
    // follows: for a register with one capture it fires at that capture's inactive face
    // (`NotRise`/`NotFall`); for a register with more than one capture it carries a `Level` `-` clock
    // column and is placed AFTER the capture groups, so Liberty first-match priority keeps the captures
    // winning at the edges. Its on/off cubes are the async set/clear, its hold cube the quiescent
    // no-change. Every next slot other than the register's own stays `-`; a capture cube that references
    // the register's own node stamps that node's current column.
    let mut edge_rows: Vec<EdgeRow> = Vec::new();
    for er in edge_regs {
        let reg = cols_layout.node_index[&er.node];
        let single = er.captures.len() == 1;
        let mut push = |clock: &Symbol, token: EdgeTok, action: Next, cube: &Minterm<Symbol>| {
            edge_rows.push(cols_layout.edge_row(clock, token, reg, action, cube));
        };
        for capture in &er.captures {
            let active = match capture.clock.edge {
                Edge::Rise => EdgeTok::Rise,
                Edge::Fall => EdgeTok::Fall,
            };
            let regions = &capture.regions;
            for RegionAction { cubes, action } in [
                RegionAction {
                    cubes: &regions.on,
                    action: Next::High,
                },
                RegionAction {
                    cubes: &regions.off,
                    action: Next::Low,
                },
            ] {
                for cube in cubes.cubes() {
                    push(&capture.clock.pin, active, action, cube.inputs());
                }
            }
        }
        // Off-edge token: the single-capture register's inactive face, or the `Level` `-` column for a
        // multi-capture register (two edges of one clock, or captures spread across clocks — either way
        // its capture groups already own every clock face the off-edge could name). The off-edge is
        // clock-independent; its row marks the register's clock column (the sole clock for a single-clock
        // register).
        let off_token = if single {
            match er.captures[0].clock.edge {
                Edge::Rise => EdgeTok::NotRise,
                Edge::Fall => EdgeTok::NotFall,
            }
        } else {
            EdgeTok::Level
        };
        let off_clock = er.clocks();
        let off_clock = off_clock[0];
        let off = &er.off_edge;
        for RegionAction { cubes, action } in [
            RegionAction {
                cubes: &off.on,
                action: Next::High,
            },
            RegionAction {
                cubes: &off.off,
                action: Next::Low,
            },
            RegionAction {
                cubes: &off.hold,
                action: Next::Hold,
            },
        ] {
            for cube in cubes.cubes() {
                push(off_clock, off_token, action, cube.inputs());
            }
        }
    }

    Some(StateModel {
        input_nodes,
        state_nodes,
        rows,
        edge_rows,
    })
}

/// One level-sensitive state signal feeding the cover-algebra pass: the signal's cached region covers
/// under the name those covers are written in.
struct LevelSignal<'a> {
    /// The signal's ORIGINAL name. The covers, the shared header and the minterm row keys are all
    /// written in signal names, so this is the name the pass stamps into an output column and reads back
    /// — never the minted table-node name a state output prints (`Q` -> `Q_st`).
    name: Symbol,
    /// The signal's on/off/hold region covers, as the minimiser cached them.
    regions: &'a StateRegions,
}

/// How a pass reaches the cover it reads: one of the three cached region covers of a signal's
/// [`StateRegions`].
type Pick = fn(&StateRegions) -> &Cover<Symbol, Anonymous>;

/// One pass of the level-row fold: a next-state action and which region of a signal's
/// [`StateRegions`] stamps it. The fold applies the same pick to every level signal and stacks the
/// picked covers into one multi-output cover per pass.
struct CoverPass {
    /// The next-state action this pass writes.
    action: Next,
    /// The cover it reads for that action — the region's `on` for `High`, `off` for `Low`, `hold` for
    /// `Hold`.
    pick: Pick,
}

/// The two column headers a row of this cell is written over — the input nodes and the state columns,
/// which a row names by their SIGNAL side — plus each state column's slot index, which the level fold and
/// the edge pass both need to stamp a next action by signal name.
struct ColumnLayout<'a> {
    /// The input-node header: what a row's `inputs` field is aligned to.
    inputs: &'a [Symbol],
    /// The state columns in node order: what a row's `current` and `next` fields are aligned to.
    nodes: &'a [StateNode],
    /// Each state column's slot in `nodes`, keyed by signal name and built once rather than rescanned per
    /// cube.
    node_index: HashMap<&'a Symbol, usize>,
}

impl<'a> ColumnLayout<'a> {
    /// Hold the two headers and index `nodes` by signal name into its slot positions.
    fn new(inputs: &'a [Symbol], nodes: &'a [StateNode]) -> Self {
        let node_index: HashMap<&'a Symbol, usize> = nodes
            .iter()
            .enumerate()
            .map(|(i, col)| (&col.signal, i))
            .collect();
        debug_assert_eq!(node_index.len(), nodes.len());
        // A repeat in either header would be deduplicated by `project_to_labels` — which names a SET of
        // variables — and the projection would then be one column short of the header it is read against.
        debug_assert_eq!(inputs.iter().collect::<HashSet<_>>().len(), inputs.len());
        ColumnLayout {
            inputs,
            nodes,
            node_index,
        }
    }

    /// Assemble one [`EdgeRow`] from a region cube's input pattern, re-homed onto each header in turn:
    /// `Minterm::project_to_labels` keeps the variables the header names, brings in the rest as
    /// don't-care and drops the ones it does not name, so the input columns and the current-state columns
    /// each read straight off their own projection. A capture cofactor never references the register's
    /// clock, so that column arrives as `None` and the renderer prints the edge token there; an off-edge
    /// forcing cover MAY pin the clock (a phase-conditioned `CLK*R` clear), and that level lands in
    /// `inputs` so the renderer prints the clock literal instead. Only the register's own next slot
    /// carries `action`.
    fn edge_row(
        &self,
        clock: &Symbol,
        token: EdgeTok,
        reg: usize,
        action: Next,
        cube: &Minterm<Symbol>,
    ) -> EdgeRow {
        let mut next = vec![None; self.nodes.len()];
        next[reg] = Some(action);
        EdgeRow {
            clock: clock.clone(),
            token,
            inputs: cube
                .project_to_labels(self.inputs.iter().cloned())
                .iter()
                .collect(),
            current: cube
                .project_to_labels(self.nodes.iter().map(|col| col.signal.clone()))
                .iter()
                .collect(),
            next,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::verilog::tests::multiset;
    use crate::model::{analyse_both, analyse_one as analyse, AnalysedPair};
    use espresso_logic::bdd::{Bdd, BddBuilder, Brand, ManagerCell};
    use espresso_logic::{bdd_builder, sync_bdd_builder, CoverType, Cube, CubeType, OutputSet};

    const T: Option<bool> = Some(true);
    const F: Option<bool> = Some(false);
    const X: Option<bool> = None;

    // Next-action slots: High / Low / hold (N) / unconstrained `-`.
    const HI: Option<Next> = Some(Next::High);
    const LO: Option<Next> = Some(Next::Low);
    const NO: Option<Next> = Some(Next::Hold);
    const DC: Option<Next> = None;

    fn names(v: &[Symbol]) -> Vec<&str> {
        v.iter().map(Symbol::as_str).collect()
    }

    /// The TABLE-NODE name of each state column, in column order — the statetable header.
    fn node_names(m: &StateModel) -> Vec<&str> {
        m.state_nodes.iter().map(|col| col.node.as_str()).collect()
    }

    /// The SIGNAL name of each state column, in column order — the names the covers, the machine and the
    /// cell's own spec answer to.
    fn signal_names(m: &StateModel) -> Vec<&str> {
        m.state_nodes
            .iter()
            .map(|col| col.signal.as_str())
            .collect()
    }

    /// The table node a state signal prints under, as a string for comparison against the fixture.
    fn node_of<'a>(m: &'a StateModel, signal: &str) -> Option<&'a str> {
        m.node_of(&Symbol::from(signal)).map(Symbol::as_str)
    }

    fn row(inputs: &[Option<bool>], current: &[Option<bool>], next: &[Option<Next>]) -> StateRow {
        StateRow {
            inputs: inputs.to_vec(),
            current: current.to_vec(),
            next: next.to_vec(),
        }
    }

    /// Where each column `want` names sits among the columns `have`, matched by name: `want` lists them in
    /// the order a caller writes rows against, `have` in the order a run picked. The two name the same
    /// columns.
    fn positions(want: &[&str], have: &[&str]) -> Vec<usize> {
        assert_eq!(
            want.len(),
            have.len(),
            "the tables hold as many columns: {want:?} / {have:?}"
        );
        want.iter()
            .map(|col| {
                have.iter()
                    .position(|c| c == col)
                    .unwrap_or_else(|| panic!("no {col} column in {have:?}"))
            })
            .collect()
    }

    /// `m`'s level rows read by column name: `inputs` names its input columns and `states` its state
    /// columns (by SIGNAL name), in the order the caller writes rows against, and each row's fields are
    /// re-laid in that order through [`positions`], so a row the caller writes compares with `==`
    /// whatever column order the run picked.
    fn level_rows_over(m: &StateModel, inputs: &[&str], states: &[&str]) -> Vec<StateRow> {
        let ins = positions(inputs, &names(&m.input_nodes));
        let sts = positions(states, &signal_names(m));
        m.rows
            .iter()
            .map(|row| StateRow {
                inputs: ins.iter().map(|&i| row.inputs[i]).collect(),
                current: sts.iter().map(|&i| row.current[i]).collect(),
                next: sts.iter().map(|&i| row.next[i]).collect(),
            })
            .collect()
    }

    /// `m`'s edge rows read by column name, as [`level_rows_over`] reads the level rows. Each row keeps
    /// its place in the edge-row order, which Liberty's first-match reads.
    fn edge_rows_over(m: &StateModel, inputs: &[&str], states: &[&str]) -> Vec<EdgeRow> {
        let ins = positions(inputs, &names(&m.input_nodes));
        let sts = positions(states, &signal_names(m));
        m.edge_rows
            .iter()
            .map(|row| EdgeRow {
                clock: row.clock.clone(),
                token: row.token,
                inputs: ins.iter().map(|&i| row.inputs[i]).collect(),
                current: sts.iter().map(|&i| row.current[i]).collect(),
                next: sts.iter().map(|&i| row.next[i]).collect(),
            })
            .collect()
    }

    /// Assert `a` and `b` are the same level table, reading no order: the same input columns, the same
    /// state columns under the same table nodes, and the same level rows as a multiset, `b`'s read over
    /// `a`'s columns by name. Edge rows are left to the caller.
    fn assert_same_level_table(a: &StateModel, b: &StateModel) {
        for col in &a.state_nodes {
            assert_eq!(
                b.node_of(&col.signal),
                Some(&col.node),
                "{} prints under the same table node",
                col.signal
            );
        }
        let mut rows_a: Vec<StateRow> = a.rows.clone();
        let mut rows_b = level_rows_over(b, &names(&a.input_nodes), &signal_names(a));
        rows_a.sort_unstable();
        rows_b.sort_unstable();
        assert_eq!(rows_a, rows_b, "level rows");
    }

    #[test]
    fn c2_joint_table() {
        let cell = analyse(
            r#"
[[cell]]
name = "C2"
inputs = ["A", "B"]
[cell.outputs]
Q = "A*B + Q*(A+B)"
"#,
        );
        let m = build_state_model(&cell).expect("C2 is sequential");
        assert_eq!(multiset(names(&m.input_nodes)), ["A", "B"]);
        assert_eq!(node_names(&m), ["Q_st"]);
        // One node, so every row carries a definite action (no deferral). On A*B, off !A*!B, hold A^B.
        // Rows read over inputs [A, B] and states [Q].
        let rows = level_rows_over(&m, &["A", "B"], &["Q"]);
        assert_eq!(rows.len(), 4);
        assert!(rows.contains(&row(&[T, T], &[X], &[HI])));
        assert!(rows.contains(&row(&[F, F], &[X], &[LO])));
        assert!(rows.contains(&row(&[F, T], &[X], &[NO])));
        assert!(rows.contains(&row(&[T, F], &[X], &[NO])));
    }

    #[test]
    fn dff_joint_table_internal_unaliased() {
        // Two-latch coverage: a declared clock with collapse opted OUT keeps the master-slave
        // joint table (both Q and M as nodes, six per-output rows, no edge rows).
        let cell = analyse(
            r#"
[[cell]]
name = "DFF"
inputs = ["CLK", "D"]
clock = ["CLK"]
no_edge_collapse = true
[cell.internal]
M = "!CLK*D + CLK*M"
[cell.outputs]
Q = "CLK*M + !CLK*Q"
"#,
        );
        let m = build_state_model(&cell).expect("DFF is sequential");
        // The output Q mints its node; the internal master M, having no output pin to compete with,
        // keeps its own name.
        assert_eq!(multiset(node_names(&m)), ["M", "Q_st"]);
        assert_eq!(multiset(signal_names(&m)), ["M", "Q"]);
        assert_eq!(node_of(&m, "M"), Some("M"));
        assert_eq!(node_of(&m, "Q"), Some("Q_st"));
        assert!(m.edge_rows.is_empty());
        // Per-output rows, read over inputs [CLK, D] and states [Q, M]: Q rows are keyed by CLK/M (M slot
        // deferred `-`); M rows keyed by CLK/D (Q slot deferred `-`). Six rows in all.
        let rows = level_rows_over(&m, &["CLK", "D"], &["Q", "M"]);
        assert_eq!(rows.len(), 6);
        // Q: drives off the master's current, holds while transparent-low.
        assert!(rows.contains(&row(&[T, X], &[X, T], &[HI, DC])));
        assert!(rows.contains(&row(&[T, X], &[X, F], &[LO, DC])));
        assert!(rows.contains(&row(&[F, X], &[X, X], &[NO, DC])));
        // M: samples D while CLK low, holds while CLK high.
        assert!(rows.contains(&row(&[F, T], &[X, X], &[DC, HI])));
        assert!(rows.contains(&row(&[F, F], &[X, X], &[DC, LO])));
        assert!(rows.contains(&row(&[T, X], &[X, X], &[DC, NO])));
    }

    #[test]
    fn dff_collapses_to_edge_rows() {
        // Default collapse with a declared clock: the DFF becomes ONE rising-edge register Q that folds
        // M away. Only Q is a node; M is neither a node nor a header column, and there are no level rows.
        let cell = analyse(
            r#"
[[cell]]
name = "DFF"
inputs = ["CLK", "D"]
clock = ["CLK"]
[cell.internal]
M = "!CLK*D + CLK*M"
[cell.outputs]
Q = "CLK*M + !CLK*Q"
"#,
        );
        let m = build_state_model(&cell).expect("DFF is sequential");
        assert_eq!(multiset(names(&m.input_nodes)), ["CLK", "D"]);
        assert_eq!(node_names(&m), ["Q_st"]);
        assert!(node_of(&m, "M").is_none());
        // No level rows survive; the behaviour is entirely edge rows.
        assert!(m.rows.is_empty());
        // Edge rows read over inputs [CLK, D] (clock slot `None`, renderer prints the token) and states [Q].
        let rows = edge_rows_over(&m, &["CLK", "D"], &["Q"]);
        assert_eq!(rows.len(), 3);
        let rise_hi = EdgeRow {
            clock: Symbol::from("CLK"),
            token: EdgeTok::Rise,
            inputs: vec![X, T],
            current: vec![X],
            next: vec![HI],
        };
        let rise_lo = EdgeRow {
            clock: Symbol::from("CLK"),
            token: EdgeTok::Rise,
            inputs: vec![X, F],
            current: vec![X],
            next: vec![LO],
        };
        let hold = EdgeRow {
            clock: Symbol::from("CLK"),
            token: EdgeTok::NotRise,
            inputs: vec![X, X],
            current: vec![X],
            next: vec![NO],
        };
        assert!(rows.contains(&rise_hi));
        assert!(rows.contains(&rise_lo));
        assert!(rows.contains(&hold));
    }

    #[test]
    fn bdet_read_gate_factorisation_statetable() {
        // BDET: the read-gate factorisation makes `Yst` a first-class state node with native dual-edge
        // rows; the DET masters L1/L2 fold away. The read-gated output `Y` is not a table node (it emits a
        // state_function), so it never appears in the state model.
        let cell = analyse(
            r#"
[[cell]]
name = "BDET"
inputs = ["CLK", "D", "A"]
clock = ["CLK"]
[cell.internal]
L1 = "!CLK*D + CLK*L1"
L2 = "CLK*D + !CLK*L2"
[cell.outputs]
Y = "!((CLK*L1 + !CLK*L2)*A)"
"#,
        );
        let m = build_state_model(&cell).expect("BDET is sequential");
        // Yst is the sole state node; the masters folded; Y is not a table node; A is not a table column.
        assert_eq!(node_names(&m), ["Y_st"]);
        assert_eq!(multiset(names(&m.input_nodes)), ["CLK", "D"]);
        assert!(node_of(&m, "L1").is_none());
        assert!(node_of(&m, "Y").is_none());
        // Native dual-edge rows: BOTH edges capture, delivering !D (D=L drives Yst high on each edge).
        // Read over inputs [CLK, D] and states [Y_st].
        assert!(m.edge_rows.iter().any(|r| r.token == EdgeTok::Rise));
        assert!(m.edge_rows.iter().any(|r| r.token == EdgeTok::Fall));
        let rows = edge_rows_over(&m, &["CLK", "D"], &["Y_st"]);
        let rise_hi = EdgeRow {
            clock: Symbol::from("CLK"),
            token: EdgeTok::Rise,
            inputs: vec![X, F],
            current: vec![X],
            next: vec![HI],
        };
        let fall_lo = EdgeRow {
            clock: Symbol::from("CLK"),
            token: EdgeTok::Fall,
            inputs: vec![X, T],
            current: vec![X],
            next: vec![LO],
        };
        assert!(rows.contains(&rise_hi), "rise captures !D: {rows:?}");
        assert!(rows.contains(&fall_lo), "fall captures !D: {rows:?}");
    }

    #[test]
    fn icm_collapses_to_four_edge_nodes() {
        // The ICM interlock: two three-latch synchronisers collapse to exactly the four shared-boundary
        // registers, folding the relays sela1/selb1 away. Both clock edges appear.
        let cell = analyse(
            r#"
[[cell]]
name = "ICM"
inputs = ["CLKA", "CLKB", "RA", "RB", "S"]
clock = ["CLKA", "CLKB"]
[cell.internal]
sela = "!enB*!S"
selb = "!enA*S"
sela1 = "!RA*(!CLKA*sela+CLKA*sela1)"
sela2 = "!RA*(CLKA*sela1+!CLKA*sela2)"
enA   = "!RA*(!CLKA*sela2+CLKA*enA)"
selb1 = "!RB*(!CLKB*selb+CLKB*selb1)"
selb2 = "!RB*(CLKB*selb1+!CLKB*selb2)"
enB   = "!RB*(!CLKB*selb2+CLKB*enB)"
[cell.outputs]
GCLK = "enA*CLKA+enB*CLKB"
"#,
        );
        let m = build_state_model(&cell).expect("ICM is sequential");
        // The surviving state nodes are EXACTLY the four shared-boundary registers.
        assert_eq!(
            node_names(&m).into_iter().collect::<HashSet<_>>(),
            ["sela2", "enA", "selb2", "enB"]
                .into_iter()
                .collect::<HashSet<_>>(),
        );
        for gone in ["sela1", "selb1"] {
            assert!(node_of(&m, gone).is_none());
        }
        // Both a rising (sela2/selb2) and a falling (enA/enB) capture token are present.
        assert!(m.edge_rows.iter().any(|r| r.token == EdgeTok::Rise));
        assert!(m.edge_rows.iter().any(|r| r.token == EdgeTok::Fall));
    }

    #[test]
    fn mut_joint_table_split_race_rows() {
        let cell = analyse(
            r#"
[[cell]]
name = "MUT"
inputs = ["A", "B"]
[cell.outputs]
Qa = "!Qb * A"
Qb = "!Qa * B"
"#,
        );
        let m = build_state_model(&cell).expect("MUT is sequential");
        assert_eq!(multiset(node_names(&m)), ["Qa_st", "Qb_st"]);
        // The joint race resolves into two per-output rows: each grant drives high off its own request
        // and the other grant being currently low, the other slot deferred `-`. Read over inputs [A, B]
        // and states [Qa, Qb].
        let rows = level_rows_over(&m, &["A", "B"], &["Qa", "Qb"]);
        assert!(rows.contains(&row(&[T, X], &[X, F], &[HI, DC])));
        assert!(rows.contains(&row(&[X, T], &[F, X], &[DC, HI])));
    }

    #[test]
    fn sr_input_and_node_headers() {
        let cell = analyse(
            r#"
[[cell]]
name = "SR"
inputs = ["S", "R"]
[cell.outputs]
Q = "!(R + Qn)"
Qn = "!(S + Q)"
"#,
        );
        let m = build_state_model(&cell).expect("SR is sequential");
        assert_eq!(multiset(names(&m.input_nodes)), ["R", "S"]);
        assert_eq!(multiset(node_names(&m)), ["Q_st", "Qn_st"]);
    }

    #[test]
    fn minted_node_escalates_past_a_real_signal_of_that_name() {
        // Output Q would mint `Q_st`, but the cell already declares an input by that name. The mint
        // escalates to `Q_st2` rather than colliding with the input, and the input keeps its own column.
        let cell = analyse(
            r#"
[[cell]]
name = "COLL"
inputs = ["A", "Q_st"]
[cell.outputs]
Q = "A*Q_st + Q*(A+Q_st)"
"#,
        );
        let m = build_state_model(&cell).expect("COLL is sequential");
        assert_eq!(node_names(&m), ["Q_st2"]);
        assert_eq!(node_of(&m, "Q"), Some("Q_st2"));
        // The colliding input is untouched: still a plain input column under its own name.
        assert!(names(&m.input_nodes).contains(&"Q_st"));
        // The signal side of the column is the OUTPUT, not the like-named input.
        assert_eq!(signal_names(&m), ["Q"]);
    }

    #[test]
    fn gated_latch_combinational_output_absent_from_nodes() {
        // GL: internal L self-holds (state), output Y = C*L is combinational (no cycle). Only L is a
        // node; Y is not in node_of, but the cell is still sequential.
        let cell = analyse(
            r#"
[[cell]]
name = "GL"
inputs = ["C", "D"]
[cell.internal]
L = "!C*D + C*L"
[cell.outputs]
Y = "C*L"
"#,
        );
        let m = build_state_model(&cell).expect("GL is sequential");
        assert_eq!(node_names(&m), ["L"]);
        assert!(node_of(&m, "Y").is_none());
        assert_eq!(node_of(&m, "L"), Some("L"));
    }

    #[test]
    fn combinational_cell_has_no_model() {
        let cell = analyse(
            r#"
[[cell]]
name = "ND2"
inputs = ["A", "B"]
[cell.outputs]
Y = "!(A*B)"
"#,
        );
        assert!(build_state_model(&cell).is_none());
    }

    /// Rebuild a BDD from `m`'s level rows selecting one per-node action at state slot `node`: the ON-set
    /// of the cover whose cubes are exactly those rows, each re-paired with the columns of `m` it was
    /// written positionally over — the input nodes, then the state columns under their SIGNAL names. A row
    /// that fixes no column is the all-don't-care cube, and no selected row at all is the empty cover,
    /// which `build_cover` reads as `true` and `false` respectively.
    fn reconstruct_action<B: Brand, C: ManagerCell>(
        builder: &BddBuilder<B, C>,
        m: &StateModel,
        node: usize,
        want: Next,
    ) -> Bdd<B, C> {
        let header: Vec<&Symbol> = m
            .input_nodes
            .iter()
            .chain(m.state_nodes.iter().map(|col| &col.signal))
            .collect();
        let cubes = m
            .rows
            .iter()
            .filter(|r| r.next[node] == Some(want))
            .map(|r| {
                let literals: Vec<(Symbol, Option<bool>)> = header
                    .iter()
                    .zip(r.inputs.iter().chain(r.current.iter()))
                    .map(|(&col, val)| (col.clone(), *val))
                    .collect();
                Cube::new(
                    Minterm::labeled(&literals).expect("the joint header names each column once"),
                    OutputSet::anonymous(&[true]),
                    CubeType::F,
                )
            });
        builder.build_cover(&Cover::from_cubes(CoverType::F, cubes))
    }

    /// The crux of the cover construction: for every state signal of every fixture, the BDD
    /// reconstructed from the emitted joint rows carrying that node's `H`/`L`/`N` action must be
    /// logically equivalent to that signal's reference on/off/hold region — proving the per-node
    /// next-state functions survive the joint multi-output minimisation and the `-`-deferred fold. The
    /// fixtures include the shapes the classifier leaves level ([`NON_COLLAPSIBLE`]).
    #[test]
    fn emitted_rows_reconstruct_per_node_regions() {
        let cells = [
            r#"
[[cell]]
name = "C2"
inputs = ["A", "B"]
[cell.outputs]
Q = "A*B + Q*(A+B)"
"#,
            // The two-latch DFF stays in the level-row reconstruction with collapse opted out
            // (the reconstruction covers level rows only; the edge form is asserted separately).
            r#"
[[cell]]
name = "DFF"
inputs = ["CLK", "D"]
clock = ["CLK"]
no_edge_collapse = true
[cell.internal]
M = "!CLK*D + CLK*M"
[cell.outputs]
Q = "CLK*M + !CLK*Q"
"#,
            r#"
[[cell]]
name = "MUT"
inputs = ["A", "B"]
[cell.outputs]
Qa = "!Qb * A"
Qb = "!Qa * B"
"#,
            r#"
[[cell]]
name = "SR"
inputs = ["S", "R"]
[cell.outputs]
Q = "!(R + Qn)"
Qn = "!(S + Q)"
"#,
            r#"
[[cell]]
name = "GL"
inputs = ["C", "D"]
[cell.internal]
L = "!C*D + C*L"
[cell.outputs]
Y = "C*L"
"#,
        ];

        for src in cells.into_iter().chain(NON_COLLAPSIBLE) {
            let cell = analyse(src);
            let m = build_state_model(&cell).expect("fixture is sequential");

            // Emitted rows carry unique (inputs, current) keys. `inputs`/`current` have a fixed width
            // per model, so their concatenation is an unambiguous key.
            let mut keys: HashSet<Vec<Option<bool>>> = HashSet::new();
            for r in &m.rows {
                let mut key = r.inputs.clone();
                key.extend(r.current.iter().copied());
                assert!(
                    keys.insert(key),
                    "duplicate (inputs, current) row key in {}",
                    cell.repr_name()
                );
            }

            // Each hysteretic signal's slot, read by name off the model's own state columns.
            for (sig, _) in cell.signal_regions().filter(|(_, sr)| sr.hysteretic) {
                let i = index_of_node(&m, sig.name.as_str());
                // Reference on/off/hold BDDs, built exactly as `state_regions` does, on one builder so
                // `equivalent_to` shares a manager with the reconstruction.
                let builder = bdd_builder!();
                let f = builder.build(&sig.expr);
                let self_state: Vec<&str> = if sig.feedback.contains(&sig.name) {
                    vec![sig.name.as_str()]
                } else {
                    vec![]
                };
                let on_bdd = f.forall(&self_state);
                let off_bdd = (!f.clone()).forall(&self_state);
                let hold_bdd = !on_bdd.or(&off_bdd);

                for (want, reference, label) in [
                    (Next::High, &on_bdd, "on"),
                    (Next::Low, &off_bdd, "off"),
                    (Next::Hold, &hold_bdd, "hold"),
                ] {
                    let got = reconstruct_action(&builder, &m, i, want);
                    assert!(
                        got.equivalent_to(reference),
                        "{} region mismatch for {}.{}",
                        label,
                        cell.repr_name(),
                        sig.name
                    );
                }
            }
        }
    }

    /// Three shapes the behavioural classifier leaves fully level (no register, no fold) even under
    /// default (on) collapse: a single latch (no active edge to sample), a gated latch (self-referencing
    /// transparent cofactor), and a two-latch DFF whose clock is never declared. MCDFF and EMDFF have
    /// their own fixtures instead: MCDFF's two-clock slave stays level
    /// (`mcdff_two_clock_pair_stays_level`), while EMDFF's slave is recognised as an edge register
    /// (`emdff_recognises_slave_over_surviving_master`).
    const NON_COLLAPSIBLE: [&str; 3] = [
        // Single latch: Q has no master edge register, so no clock edge captures it.
        r#"
[[cell]]
name = "DLAT"
inputs = ["CLK", "D"]
clock = ["CLK"]
[cell.outputs]
Q = "CLK*D + !CLK*Q"
"#,
        // Gated latch: D is transparent to Q while CLK high -- level, never a register.
        r#"
[[cell]]
name = "GLAT"
inputs = ["CLK", "D"]
clock = ["CLK"]
[cell.outputs]
Q = "CLK*(D+Q) + !CLK*Q"
"#,
        // Undeclared-clock DFF: the two-latch shape, but CLK is never declared a clock, so no edge.
        r#"
[[cell]]
name = "UCDFF"
inputs = ["CLK", "D"]
[cell.internal]
M = "!CLK*D + CLK*M"
[cell.outputs]
Q = "CLK*M + !CLK*Q"
"#,
    ];

    /// `no_edge_collapse` suppresses the behavioural edge classification, "leaving every arc in its
    /// combinational form" (`Cell::no_edge_collapse`), and the annotation it suppresses,
    /// `AnalysedCell::edge`, "never alters the exploration". The state table reads three parts of that
    /// annotation — the recognised registers, the masters folded into them and the derived read-gate
    /// registers — so where classification finds none of the three, the switch permits no change to the
    /// table. What the table holds is pinned directly, for these fixtures, by
    /// `emitted_rows_reconstruct_per_node_regions` and `rendered_rows_replay_machine_settled_values`.
    #[test]
    fn non_collapsible_suite_edge_rows_empty_with_and_without_the_flag() {
        for src in NON_COLLAPSIBLE {
            let AnalysedPair { default, forced } = analyse_both(src);
            let name = default.repr_name();
            assert!(
                default.edge.captures.is_empty(),
                "unexpected edge register recognised in {name}"
            );
            assert!(
                default.edge.folded.is_empty(),
                "unexpected master folded in {name}"
            );
            assert!(
                default.edge.derived.is_empty(),
                "unexpected read-gate register derived in {name}"
            );
            let m_default = build_state_model(&default).expect("fixture is sequential");
            let m_forced = build_state_model(&forced).expect("fixture is sequential");
            assert!(m_default.edge_rows.is_empty());
            assert!(m_forced.edge_rows.is_empty());
            assert_same_level_table(&m_default, &m_forced);
        }
    }

    #[test]
    fn dff_opt_out_restores_level_rows_via_either_switch() {
        // The two-latch DFF, opted out directly (`no_edge_collapse = true` in the TOML) versus opted
        // out via the CLI-flag-equivalent blanket mutation over the whole spec: both switches restore
        // the SAME level (non-edge) joint table -- Q and M both nodes, six rows, no edge rows. The flag
        // acts "exactly as if each had declared `no_edge_collapse = true`" (`apply_overrides`), so the two
        // switches permit no difference at all. The table itself is pinned directly, from the declared
        // form, by `dff_joint_table_internal_unaliased`.
        const DFF: &str = r#"
[[cell]]
name = "DFF"
inputs = ["CLK", "D"]
clock = ["CLK"]
[cell.internal]
M = "!CLK*D + CLK*M"
[cell.outputs]
Q = "CLK*M + !CLK*Q"
"#;
        const DECLARED: &str = r#"
[[cell]]
name = "DFF"
inputs = ["CLK", "D"]
clock = ["CLK"]
no_edge_collapse = true
[cell.internal]
M = "!CLK*D + CLK*M"
[cell.outputs]
Q = "CLK*M + !CLK*Q"
"#;
        let direct = analyse(DECLARED);
        let via_flag = {
            // Mirrors apply_overrides's blanket application of `--no-edge-collapse` over every cell.
            let mut spec = crate::model::parse_spec(DFF).unwrap();
            for c in &mut spec.cells {
                c.no_edge_collapse = true;
            }
            spec.cells.remove(0).analyse().unwrap()
        };

        for cell in [&direct, &via_flag] {
            assert!(cell.edge.captures.is_empty());
            let m = build_state_model(cell).expect("DFF is sequential");
            assert!(
                m.edge_rows.is_empty(),
                "level rows must return, not edge rows"
            );
            assert_eq!(multiset(node_names(&m)), ["M", "Q_st"]);
            assert_eq!(m.rows.len(), 6);
        }
        let m_direct = build_state_model(&direct).expect("DFF is sequential");
        let m_via_flag = build_state_model(&via_flag).expect("DFF is sequential");
        assert_same_level_table(&m_direct, &m_via_flag);
    }

    // Exposed-master DFF: M is a declared output (never foldable). The behavioural classifier recognises
    // the slave Q as a rising-edge register keyed off CLK, over the surviving master M, from its observed
    // toggle-and-settle behaviour.
    const EMDFF: &str = r#"
[[cell]]
name = "EMDFF"
inputs = ["CLK", "D"]
clock = ["CLK"]
[cell.outputs]
Q = "CLK*M + !CLK*Q"
M = "!CLK*D + CLK*M"
"#;

    #[test]
    fn emdff_recognises_slave_over_surviving_master() {
        // Q is an edge register keyed off CLK; the master M -- a surviving declared output -- keeps its
        // own level column and is never folded. Q contributes edge rows, M the level rows.
        let cell = analyse(EMDFF);
        let q = cell
            .edge
            .captures
            .iter()
            .find(|r| r.node == "Q")
            .expect("Q is recognised as an edge register");
        assert_eq!(
            q.clocks()
                .into_iter()
                .map(Symbol::as_str)
                .collect::<Vec<_>>(),
            ["CLK"]
        );
        assert!(
            !cell.edge.folded.iter().any(|f| f == "M"),
            "M survives as a level node, never folded"
        );
        let m = build_state_model(&cell).expect("sequential");
        assert!(node_of(&m, "M").is_some(), "M is a surviving level column");
        assert!(node_names(&m).contains(&"M_st"));
        assert!(!m.edge_rows.is_empty(), "Q contributes edge rows");
        assert!(!m.rows.is_empty(), "M contributes level rows");
        // Both outputs are state outputs, so each mints its node.
        assert_eq!(multiset(names(&m.input_nodes)), ["CLK", "D"]);
        assert_eq!(multiset(node_names(&m)), ["M_st", "Q_st"]);
        // Rows read over inputs [CLK, D] and states [M, Q]. Q captures the INPUT D at the rising edge (the
        // capture cover prefers the input over M, the two coinciding over the CLK=0 capture domain) and
        // holds on the `~R` face, M's slot deferred throughout.
        let edge = edge_rows_over(&m, &["CLK", "D"], &["M", "Q"]);
        let q_row = |token, d, next| EdgeRow {
            clock: Symbol::from("CLK"),
            token,
            inputs: vec![X, d],
            current: vec![X, X],
            next: vec![DC, next],
        };
        assert!(edge.contains(&q_row(EdgeTok::Rise, T, HI)), "{edge:?}");
        assert!(edge.contains(&q_row(EdgeTok::Rise, F, LO)), "{edge:?}");
        assert!(edge.contains(&q_row(EdgeTok::NotRise, X, NO)), "{edge:?}");
        // M is a level latch on CLK, sampling D while CLK is low, Q's slot deferred.
        let level = level_rows_over(&m, &["CLK", "D"], &["M", "Q"]);
        assert!(
            level.contains(&row(&[F, T], &[X, X], &[HI, DC])),
            "{level:?}"
        );
        assert!(
            level.contains(&row(&[F, F], &[X, X], &[LO, DC])),
            "{level:?}"
        );
    }

    // Master/slave pair split across two DIFFERENT declared clocks: M latches on CLKA, Q on CLKB. Q tracks
    // live data through CLKB's transparent phase, so its active-edge set empties under the active-edge
    // filter: the classifier recognises NO register and Q stays fully level.
    const MCDFF: &str = r#"
[[cell]]
name = "MCDFF"
inputs = ["CLKA", "CLKB", "D"]
clock = ["CLKA", "CLKB"]
[cell.internal]
M = "!CLKA*D + CLKA*M"
[cell.outputs]
Q = "CLKB*M + !CLKB*Q"
"#;

    #[test]
    fn mcdff_two_clock_pair_stays_level() {
        let cell = analyse(MCDFF);
        assert!(
            cell.edge.captures.is_empty(),
            "a two-clock pair keys off no single clock: {:?}",
            cell.edge
                .captures
                .iter()
                .map(|r| r.node.as_str())
                .collect::<Vec<_>>()
        );
        let m = build_state_model(&cell).expect("sequential");
        assert!(m.edge_rows.is_empty(), "no edge rows: stays level");
        // Both latches keep their own level columns, over both clocks and the data input.
        assert_eq!(multiset(node_names(&m)), ["M", "Q_st"]);
        assert_eq!(multiset(names(&m.input_nodes)), ["CLKA", "CLKB", "D"]);
    }

    // Cross-coupled-NAND master-slave flop: the mutually referencing master pair M/Mn folds as the pass
    // DFF's lone M does, and the outputs Q and Qn survive as two edge registers.
    const NDFF: &str = r#"
[[cell]]
name = "NDFF"
inputs = ["CLK", "D"]
clock = ["CLK"]
[cell.internal]
Mn = "!( !(!D*!CLK) * M )"
M = "!( !(D*!CLK) * Mn )"
[cell.outputs]
Qn = "!( !(!M*CLK) * Q )"
Q = "!( !(M*CLK) * Qn )"
"#;

    #[test]
    fn ndff_keeps_both_outputs_as_nodes_over_the_folded_master_pair() {
        let cell = analyse(NDFF);
        let m = build_state_model(&cell).expect("NDFF is sequential");
        // The two outputs mint their nodes; the folded masters keep no column.
        assert_eq!(multiset(names(&m.input_nodes)), ["CLK", "D"]);
        assert_eq!(multiset(node_names(&m)), ["Q_st", "Qn_st"]);
    }

    // Dual-edge mux-DET: two transparent-opposite latches feed a mux; Q captures D on BOTH clock edges and
    // L1/L2 fold away. Q is a combinational output made sequential (its region is non-hysteretic).
    const DET: &str = r#"
[[cell]]
name = "DET"
inputs = ["CLK", "D"]
clock = ["CLK"]
[cell.internal]
L1 = "!CLK*D + CLK*L1"
L2 = "CLK*D + !CLK*L2"
[cell.outputs]
Q = "CLK*L1 + !CLK*L2"
"#;

    #[test]
    fn det_dual_edge_emits_both_tokens_then_level_hold() {
        let cell = analyse(DET);
        let m = build_state_model(&cell).expect("DET is sequential");
        // Q is a state-table node despite its non-hysteretic (combinational-output) region; L1/L2 fold.
        assert_eq!(node_names(&m), ["Q_st"]);
        assert!(
            m.rows.is_empty(),
            "no level rows: L1/L2 folded, Q is the register"
        );

        let cap = |token, d, next| EdgeRow {
            clock: Symbol::from("CLK"),
            token,
            inputs: vec![X, d],
            current: vec![X],
            next: vec![next],
        };
        // Both clock faces capture D. Read over inputs [CLK, D] and states [Q].
        let rows = edge_rows_over(&m, &["CLK", "D"], &["Q"]);
        assert!(rows.contains(&cap(EdgeTok::Rise, T, HI)));
        assert!(rows.contains(&cap(EdgeTok::Rise, F, LO)));
        assert!(rows.contains(&cap(EdgeTok::Fall, T, HI)));
        assert!(rows.contains(&cap(EdgeTok::Fall, F, LO)));
        // Between edges the register holds: a Level (`-` clock column) off-edge row.
        assert!(rows.contains(&cap(EdgeTok::Level, None, NO)));
        // The Level off-edge rows land AFTER every capture row (Liberty first-match priority).
        let first_level = m
            .edge_rows
            .iter()
            .position(|r| r.token == EdgeTok::Level)
            .expect("a Level off-edge row");
        let last_cap = m
            .edge_rows
            .iter()
            .rposition(|r| matches!(r.token, EdgeTok::Rise | EdgeTok::Fall))
            .expect("capture rows");
        assert!(
            last_cap < first_level,
            "captures precede the Level off-edge"
        );
    }

    // Inverting DFF: the slave captures !M (=!D) on the rising edge -- inversion recorded verbatim.
    const INVERTING_DFF: &str = r#"
[[cell]]
name = "IDFF"
inputs = ["CLK", "D"]
clock = ["CLK"]
[cell.internal]
M = "!CLK*D + CLK*M"
[cell.outputs]
Q = "CLK*!M + !CLK*Q"
"#;

    #[test]
    fn inverting_dff_emits_not_d_capture_rows() {
        let cell = analyse(INVERTING_DFF);
        let m = build_state_model(&cell).expect("IDFF is sequential");
        assert_eq!(node_names(&m), ["Q_st"]);
        assert!(m.rows.is_empty());
        // Rising capture is !D: D low drives Q high, D high drives Q low.
        let rise = |d, next| EdgeRow {
            clock: Symbol::from("CLK"),
            token: EdgeTok::Rise,
            inputs: vec![X, d],
            current: vec![X],
            next: vec![next],
        };
        // Read over inputs [CLK, D] and states [Q].
        let rows = edge_rows_over(&m, &["CLK", "D"], &["Q"]);
        assert!(rows.contains(&rise(F, HI)));
        assert!(rows.contains(&rise(T, LO)));
        // Single-edge register: the off-edge holds on the inactive (~R) face, never a Level row.
        assert!(rows.contains(&EdgeRow {
            clock: Symbol::from("CLK"),
            token: EdgeTok::NotRise,
            inputs: vec![X, X],
            current: vec![X],
            next: vec![NO],
        }));
        assert!(!m.edge_rows.iter().any(|r| r.token == EdgeTok::Level));
    }

    // Toggle flop: the self-fed master M and slave Q form a ring. With an async reset resolving the state,
    // it decomposes into TWO edge registers -- Q captures M on the rising edge, M captures !Q (=!M) on the
    // falling edge -- neither folds. M's capture references its OWN node (a current-state self column).
    const TOGGLE_FLOP: &str = r#"
[[cell]]
name = "TFF"
inputs = ["CLK", "R"]
clock = ["CLK"]
async = ["R"]
[cell.internal]
M = "!R*(!CLK*!Q + CLK*M)"
[cell.outputs]
Q = "!R*(CLK*M + !CLK*Q)"
"#;

    #[test]
    fn toggle_flop_capture_stamps_own_current_column() {
        let cell = analyse(TOGGLE_FLOP);
        let m = build_state_model(&cell).expect("TFF is sequential");
        // Two edge registers survive; the ring does NOT fold the self-fed master.
        assert_eq!(multiset(node_names(&m)), ["M", "Q_st"]);
        let qi = index_of_node(&m, "Q");
        let mi = index_of_node(&m, "M");
        // Both captures are the toggle ring `!R*!Q` over cols [R, Q]: they drive their node's next off Q's
        // OWN current column (the master M is dropped from the cover in favour of the output Q). Q's rising
        // capture is thus the self-column path — a capture cube carrying the register's own node.
        assert!(
            m.edge_rows.iter().any(|r| r.token == EdgeTok::Rise
                && r.next[qi].is_some()
                && r.current[qi].is_some()),
            "Q's rising capture stamps its OWN current column (the toggle ring)"
        );
        // M's falling-edge capture closes the same ring on Q's current column.
        assert!(
            m.edge_rows.iter().any(|r| r.token == EdgeTok::Fall
                && r.next[mi].is_some()
                && r.current[qi].is_some()),
            "toggle-flop M capture closes the ring on Q's current column"
        );
    }

    // DCMUX: a genuinely independent two-clock capture. Q captures each independently-clocked master at
    // that clock's own edge, holding otherwise.
    const DCMUX: &str = r#"
[[cell]]
name = "DCMUX"
inputs = ["CLKA", "CLKB", "DA", "DB"]
clock = ["CLKA", "CLKB"]
[cell.internal]
MA = "!CLKA*DA + CLKA*MA"
MB = "!CLKB*DB + CLKB*MB"
[cell.outputs]
Q = "CLKA*MA + CLKB*MB + !CLKA*!CLKB*Q"
"#;

    #[test]
    fn dcmux_is_a_level_model_no_edge_rows() {
        // DCMUX collapses to a LEVEL model: its falls are combinational and the active-edge filter
        // empties Q's set, so nothing contributes an edge capture row -- the whole cell renders as level
        // rows. The two rises stay `-type edge` DELAY arcs (covered in the arcs_tcl emitter tests).
        let cell = analyse(DCMUX);
        let m = build_state_model(&cell).expect("DCMUX has level state (MA/MB/Q)");
        assert!(
            !m.edge_rows
                .iter()
                .any(|r| matches!(r.token, EdgeTok::Rise | EdgeTok::Fall)),
            "a level model carries no edge capture rows"
        );
    }

    // Hierarchical master-slave across two clocks (HPIPE): a CLKA rising-edge master pair feeds a CLKB
    // slave latch on Q. The slave keeps BOTH clocks' arcs -- CLKA:Rise and CLKB:Fall on the same node.
    const HPIPE: &str = r#"
[[cell]]
name = "HPIPE"
inputs = ["CLKA", "CLKB", "D"]
clock = ["CLKA", "CLKB"]
[cell.internal]
M1 = "!CLKA*D + CLKA*M1"
M2 = "CLKA*M1 + !CLKA*M2"
[cell.outputs]
Q = "!CLKB*M2 + CLKB*Q"
"#;

    #[test]
    fn hierarchical_slave_keeps_both_clock_edge_rows() {
        let cell = analyse(HPIPE);
        let m = build_state_model(&cell).expect("HPIPE is sequential");
        let qi = index_of_node(&m, "Q");
        // The slave Q's own next-slot is stamped by BOTH the conditioned CLKA:Rise capture AND its own
        // CLKB:Fall opening (the master-slave reveal): the CLKB reveal is a first-class capture row, so the
        // emitted statetable carries the CLKB-fall rows directly.
        assert!(
            m.edge_rows
                .iter()
                .any(|r| r.clock == "CLKA" && r.token == EdgeTok::Rise && r.next[qi].is_some()),
            "Q carries a CLKA:Rise capture row"
        );
        assert!(
            m.edge_rows
                .iter()
                .any(|r| r.clock == "CLKB" && r.token == EdgeTok::Fall && r.next[qi].is_some()),
            "Q carries a CLKB:Fall capture row (its own latch opening)"
        );
    }

    /// The node-order slot of a state SIGNAL in the joint model (`current`/`next` index). Keyed by signal
    /// name, not table node, since callers name the cell's signals.
    fn index_of_node(m: &StateModel, name: &str) -> usize {
        signal_names(m)
            .iter()
            .position(|n| *n == name)
            .unwrap_or_else(|| panic!("{name} is a state node"))
    }

    // A rising-edge DFF with a MASTER-ONLY (phase-conditioned) clear: R clears only the master M, so Q
    // clears only while the slave is transparent (CLK high). The clear cover is `CLK*R`; its row
    // must not render as `~R - H : - : L`.
    const MOR: &str = r#"
[[cell]]
name = "MOR"
inputs = ["CLK", "D", "R"]
clock = ["CLK"]
[cell.internal]
M = "!R*(!CLK*D + CLK*M)"
[cell.outputs]
Q = "CLK*M + !CLK*Q"
"#;

    // The same master-only clear with R declared async — identical statetable, distinct code path.
    const MORA: &str = r#"
[[cell]]
name = "MORA"
inputs = ["CLK", "D", "R"]
clock = ["CLK"]
async = ["R"]
[cell.internal]
M = "!R*(!CLK*D + CLK*M)"
[cell.outputs]
Q = "CLK*M + !CLK*Q"
"#;

    // A cross-coupled set/reset latch: a two-node LEVEL model whose settle takes several steps, exercising
    // deferral (`-`) and multi-step first-match jointly.
    const SR_FLOP: &str = r#"
[[cell]]
name = "SR"
inputs = ["S", "R"]
[cell.outputs]
Q = "!(R + Qn)"
Qn = "!(S + Q)"
"#;

    // The canonical single rising-edge DFF (master folds; Q is the register).
    const DFF: &str = r#"
[[cell]]
name = "DFF"
inputs = ["CLK", "D"]
clock = ["CLK"]
[cell.internal]
M = "!CLK*D + CLK*M"
[cell.outputs]
Q = "CLK*M + !CLK*Q"
"#;

    // A rising-edge DFF with a FULL-async clear (R clears Q directly) declared alongside CLK as a clock.
    // R is level-acting on Q, so its clear is the free-clock `~R - H` row.
    const RDFF: &str = r#"
[[cell]]
name = "RDFF"
inputs = ["CLK", "D", "R"]
clock = ["CLK", "R"]
[cell.internal]
M = "!R*(!CLK*D + CLK*M)"
[cell.outputs]
Q = "!R*(CLK*M + !CLK*Q)"
"#;

    /// One rendered statetable token: a level (`H`/`L`), a don't-care (`-`), a clock-edge token
    /// (`R`/`F`/`~R`/`~F`), or hold (`N`) in the next field.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Token {
        Dash,
        High,
        Low,
        Rise,
        Fall,
        NotRise,
        NotFall,
        Hold,
    }

    /// Parse one rendered statetable token. This replay only ever reads text our own emitter wrote, so
    /// an unrecognised token is a failure to report, not a case to accommodate.
    fn parse(tok: &str) -> Token {
        match tok {
            "-" => Token::Dash,
            "H" => Token::High,
            "L" => Token::Low,
            "R" => Token::Rise,
            "F" => Token::Fall,
            "~R" => Token::NotRise,
            "~F" => Token::NotFall,
            "N" => Token::Hold,
            other => panic!("unrecognised rendered statetable token {other:?}"),
        }
    }

    /// One rendered statetable row as its emitted tokens: `H`/`L`/`-` levels, the clock-edge tokens
    /// `R`/`F`/`~R`/`~F`, and `N` (hold) in the next field.
    struct RenderedRow {
        inputs: Vec<Token>,
        current: Vec<Token>,
        next: Vec<Token>,
    }

    /// The `statetable` block parsed out of a rendered cell: the two header node lists and the rows.
    struct RenderedStatetable {
        input_names: Vec<Symbol>,
        state_names: Vec<Symbol>,
        rows: Vec<RenderedRow>,
    }

    /// Parse the `statetable ("<inputs>", "<nodes>") { table : "..."; }` block out of a rendered cell: the
    /// two header node lists and the rows, each field split into its emitted tokens. Reads the RENDERED
    /// output (not the model), so it is the one place `EdgeInputs`'s clock-column rendering is
    /// exercised behaviourally — a dropped clock literal reaches the replay through here.
    fn parse_rendered_statetable(liberty: &str) -> RenderedStatetable {
        let start = liberty
            .find("statetable (")
            .expect("fixture renders a statetable");
        let block = &liberty[start..];
        let brace = block.find('{').expect("statetable header brace");
        // The header carries exactly two quoted fields: the input nodes then the state nodes.
        let quoted: Vec<&str> = block[..brace].split('"').collect();
        let names_of = |f: &str| {
            f.split_whitespace()
                .map(Symbol::from)
                .collect::<Vec<Symbol>>()
        };
        let input_names = names_of(quoted[1]);
        let state_names = names_of(quoted[3]);

        // Search past the header brace so the `table :` attribute is not confused with `statetable`.
        let table_at = brace + block[brace..].find("table").expect("a table attribute");
        let rest = &block[table_at..];
        let q1 = rest.find('"').expect("table opening quote");
        let q2 = rest[q1 + 1..].find('"').expect("table closing quote") + q1 + 1;
        // Rows are comma-separated, fields colon-separated; drop the line-continuation backslashes first.
        let content = rest[q1 + 1..q2].replace('\\', " ");
        let rows = content
            .split(',')
            .map(|row| {
                let fields: Vec<&str> = row.split(':').collect();
                assert_eq!(fields.len(), 3, "malformed statetable row {row:?}");
                RenderedRow {
                    inputs: fields[0].split_whitespace().map(parse).collect(),
                    current: fields[1].split_whitespace().map(parse).collect(),
                    next: fields[2].split_whitespace().map(parse).collect(),
                }
            })
            .collect();
        RenderedStatetable {
            input_names,
            state_names,
            rows,
        }
    }

    /// Does a rendered row match one machine event `(cur, toggled input, destination)`? Input columns
    /// match the destination's steady input level (`H`/`L`) or the toggled clock's edge (`R`/`F` fire only
    /// for the toggled clock on this step; `~R`/`~F` match every event that is NOT that rising/falling
    /// edge); current-state columns match the evolving node vector `cur`. `-` matches anything — a level
    /// don't-care, or the free clock column of the off-edge row of a register with more than one capture.
    fn row_matches(
        input_names: &[Symbol],
        row: &RenderedRow,
        cur: &[bool],
        event: Option<&str>,
        dest: &Minterm<Symbol>,
    ) -> bool {
        for (name, tok) in input_names.iter().zip(&row.inputs) {
            let toggled_here = event == Some(name.as_str());
            let rose = toggled_here && dest.value_of(name.as_str()) == Some(true);
            let fell = toggled_here && dest.value_of(name.as_str()) == Some(false);
            let ok = match tok {
                Token::Dash => true,
                Token::High => dest.value_of(name.as_str()) == Some(true),
                Token::Low => dest.value_of(name.as_str()) == Some(false),
                Token::Rise => rose,
                Token::Fall => fell,
                Token::NotRise => !rose,
                Token::NotFall => !fell,
                Token::Hold => panic!("a hold token in an input field"),
            };
            if !ok {
                return false;
            }
        }
        for (idx, tok) in row.current.iter().enumerate() {
            let ok = match tok {
                Token::Dash => true,
                Token::High => cur[idx],
                Token::Low => !cur[idx],
                other => panic!("token {other:?} in a current-state field"),
            };
            if !ok {
                return false;
            }
        }
        true
    }

    /// The rendered rows' first-match next value for one node under a single event: scan rows in emission
    /// order (level rows then edge rows), skip any that defer this node (`-`) or fail to match, and take
    /// the first definite action. No matching row leaves the node held.
    fn predict_node(
        input_names: &[Symbol],
        rows: &[RenderedRow],
        node: usize,
        cur: &[bool],
        event: Option<&str>,
        dest: &Minterm<Symbol>,
    ) -> bool {
        for row in rows {
            match row.next[node] {
                Token::Dash => continue, // deferred to a lower-priority row per Liberty per-output resolution
                action if row_matches(input_names, row, cur, event, dest) => {
                    return match action {
                        Token::High => true,
                        Token::Low => false,
                        Token::Hold => cur[node],
                        other => panic!("token {other:?} in a next-state field"),
                    };
                }
                _ => {}
            }
        }
        cur[node] // no row decides this node: it holds
    }

    /// Settle the rendered statetable as a next-state machine: apply the joint first-match next-state, with
    /// the toggled input's clock edge live only on the first step (later steps are quiescent settling), to
    /// a stable state. Mirrors the async cell's own `settle`, so the stable state is comparable to the
    /// machine's settled state; an oscillation where the machine settled is a faithfulness failure.
    fn settle_rendered(
        input_names: &[Symbol],
        rows: &[RenderedRow],
        cur0: Vec<bool>,
        toggled: &str,
        dest: &Minterm<Symbol>,
    ) -> Vec<bool> {
        let mut cur = cur0;
        let mut event = Some(toggled);
        let mut seen: HashSet<Vec<bool>> = HashSet::new();
        loop {
            let next: Vec<bool> = (0..cur.len())
                .map(|i| predict_node(input_names, rows, i, &cur, event, dest))
                .collect();
            if next == cur {
                return cur;
            }
            assert!(
                seen.insert(next.clone()),
                "rendered statetable oscillates where the machine settled"
            );
            cur = next;
            event = None; // the clock edge is a one-time event; later settle steps are quiescent
        }
    }

    /// Replay the RENDERED statetable of one fixture against its machine: for every reachable-stable
    /// transition, settle the rendered rows (level and edge, jointly, under Liberty first-match) and check
    /// the settled node values against the machine's own settled state. This is the joint edge+level
    /// coverage `emitted_rows_reconstruct_per_node_regions` lacks — the only test that fails when
    /// `EdgeInputs` drops a clock literal.
    fn replay_rendered_statetable(src: &str) {
        let cell = analyse(src);
        // The rendered rows are the device under test — the sole path through `EdgeInputs`.
        let liberty =
            liberty_parser::liberty::Liberty(crate::emit::liberty::cell_liberty(&cell)).to_string();
        let RenderedStatetable {
            input_names,
            state_names,
            rows,
        } = parse_rendered_statetable(&liberty);
        let model = build_state_model(&cell).expect("fixture is sequential");
        assert_eq!(
            input_names.iter().map(Symbol::as_str).collect::<Vec<_>>(),
            names(&model.input_nodes),
        );
        assert_eq!(
            state_names.iter().map(Symbol::as_str).collect::<Vec<_>>(),
            node_names(&model),
        );
        // The rendered header carries TABLE-NODE names; the machine below answers only to SIGNAL names,
        // and the two differ for every state output. Column i of the rendered rows is `state_sigs[i]`.
        let state_sigs = signal_names(&model);

        // Rebuild the machine from the folded cell to read its settled reference values. `build_signal_bdds`
        // is pure over the folded `expr`s, so this reproduces the machine `analyse` explored.
        let builder = sync_bdd_builder!();
        let bdds = crate::model::build_signal_bdds(&cell, &builder);
        let machine = crate::logic::analysis::Machine::build(
            &cell,
            &bdds,
            crate::logic::analysis::Exploration::Fresh(
                &crate::logic::machine::ExplorationBudget::default(),
            ),
        )
        .expect("fixture is explored");

        // Per-node async-forcing covers (the off-edge set/clear), used below to detect a node whose async
        // force lapses between the start and destination state. A node with no edge-register entry (a
        // pure level node) has no forcing and never triggers that skip.
        let forcing: HashMap<&str, _> = cell
            .edge
            .captures
            .iter()
            .map(|er| {
                (
                    er.node.as_str(),
                    (
                        builder.build_cover(&er.off_edge.on),
                        builder.build_cover(&er.off_edge.off),
                    ),
                )
            })
            .collect();
        // `forced(node, s)` = the constant the async set/clear clamps `node` to at `s`, or `None` when
        // nothing forces it there.
        let forced = |node: &str, s: &Minterm<Symbol>| -> Option<bool> {
            forcing.get(node).and_then(|(on, off)| {
                if on.evaluate_fast(s) == Some(true) {
                    Some(true)
                } else if off.evaluate_fast(s) == Some(true) {
                    Some(false)
                } else {
                    None
                }
            })
        };

        // Eligible = every STATE column determinate; an uninitialised start is traversal-only, per the
        // measurement-eligibility filter, and a partial destination is likewise not a measurement context.
        let eligible = |s: &Minterm<Symbol>| {
            machine
                .state_vars
                .iter()
                .all(|w| s.value_of(w.as_str()).is_some())
        };

        // Both coordinate halves, stepped together: a narrower settle would leave a combinational
        // coordinate's column at its stale pre-toggle value, so the replayed destination would not
        // match the state the rendered rows are checked against.
        let deltas = machine.coordinate_deltas();
        for s in &machine.explored.order {
            if !eligible(s) {
                continue;
            }
            for x in &cell.inputs {
                let toggled = crate::logic::machine::toggle(s, &[x.as_str()]);
                let Some(dest) = crate::logic::machine::settle(&deltas, &toggled) else {
                    continue; // the toggle oscillates ⇒ not a measurable transition
                };
                if !eligible(&dest) {
                    continue;
                }
                let cur0: Vec<bool> = state_sigs
                    .iter()
                    .map(|n| {
                        machine
                            .output_value(n, s)
                            .expect("eligible start is determinate")
                    })
                    .collect();
                let got = settle_rendered(&input_names, &rows, cur0, x.as_str(), &dest);
                for (i, node) in state_sigs.iter().enumerate() {
                    // When the async set/clear forcing `node` at the start state stops forcing it by the
                    // destination, the node re-acquires its value through level transparency the edge model
                    // abstracts away (TFF's master re-tracking `!Q` when R de-asserts at CLK=0). The
                    // edge-arc replay harness (`assert_captures_faithful` clause 4, in `edge.rs`)
                    // checks only determinism there, never the exact value, and the statetable is
                    // deterministic by construction — so skip the exact check when the force
                    // lapses.
                    if forced(node, s).is_some() && forced(node, &dest).is_none() {
                        continue;
                    }
                    let want = machine.output_value(node, &dest);
                    assert_eq!(
                        Some(got[i]),
                        want,
                        "replay unfaithful: {} node {node} from {s:?} toggling {x} settled to {dest:?}: \
                         rendered rows predict {:?} != machine {want:?}",
                        cell.repr_name(),
                        got[i],
                    );
                }
            }
        }
    }

    /// The rendered-row replay over the joint level+edge first-match semantics, for the fixtures that
    /// carry the phase-conditioned clear (MOR/MORA), a multi-step two-node level model (SR), a dual-edge
    /// register (DET), a toggle register decomposing into two edge registers (TFF), the canonical DFF,
    /// a full-async clear DFF (RDFF), and the shapes the classifier leaves level ([`NON_COLLAPSIBLE`]).
    /// Fails against an `EdgeInputs` that drops the `CLK*R` clock literal (which would make MOR/MORA
    /// clear on any non-rising event with R high, including CLK=0 where the cell holds).
    #[test]
    fn rendered_rows_replay_machine_settled_values() {
        let fixtures = [MOR, MORA, SR_FLOP, TOGGLE_FLOP, DET, DFF, RDFF];
        for src in fixtures.into_iter().chain(NON_COLLAPSIBLE) {
            replay_rendered_statetable(src);
        }
    }
}
