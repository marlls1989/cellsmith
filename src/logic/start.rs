//! What a block states of the state it starts from, beside its vector.
//!
//! A `-vector` states the level each input starts at, and the level of every output it does not leave
//! `X`. Where the cell rests in one state under those levels, the vector identifies that state and the
//! block states nothing else. Where it rests in several, the block has to say which of them it starts
//! from, and it does so through its columns: a `define_arc` in an `-ic`, a `define_leakage` in its
//! `-vector`.
//!
//! The rest states of the cell are one Boolean function over its signals, true at each state the cell
//! rests in. Fixing the levels the vector states leaves the function of the states it leaves open, and
//! the vector identifies the block's state exactly where that function is the state's own point.
//!
//! A block stating its start state states every input and output, and every node it probes. What is left
//! to tell apart is the states that agree on all of those, and the exposed nodes named are the fewest
//! that do ([`identifying`]). A signal that is neither a pin, nor exposed, nor probed has no column in
//! the block, so states differing only there are one state to it.

use std::collections::{BTreeSet, HashMap, HashSet};

use espresso_logic::bdd::{Bdd, Brand, ManagerCell};
use espresso_logic::{Minterm, Symbol};
use rayon::prelude::*;

use crate::logic::analysis::Machine;
use crate::logic::arcs::{Arc, HiddenArc};
use crate::logic::constraint::Constraint;
use crate::logic::edge::points_bdd;
use crate::logic::identify::identifying;
use crate::logic::leakage::LeakageState;
use crate::model::AnalysedCell;

/// The state one block starts from, as the block can address it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct StartRow {
    /// The levels the vector states: every input, and the outputs it does not leave `X`.
    stated: Minterm<Symbol>,
    /// The levels of every node the block lists whatever its start: the inputs, the outputs and the nodes
    /// it probes.
    listed: Minterm<Symbol>,
    /// The levels of every node the block can list: those, and the cell's exposed nodes.
    reached: Minterm<Symbol>,
}

impl StartRow {
    fn of<'a>(
        cell: &'a AnalysedCell,
        state: &Minterm<Symbol>,
        stated: impl Iterator<Item = &'a Symbol>,
        probed: &[Symbol],
    ) -> Self {
        let listed = || {
            let unlisted = probed.iter().filter(|node| !is_output(cell, node));
            cell.inputs.iter().chain(outputs(cell)).chain(unlisted)
        };
        let exposed = cell.exposed_signals().filter(|node| !probed.contains(node));
        StartRow {
            stated: state.project_to(cell.inputs.iter().chain(stated)),
            listed: state.project_to(listed()),
            reached: state.project_to(listed().chain(exposed)),
        }
    }

    /// Where a transition starts: its vector leaves every output but the measured one `X`.
    pub(crate) fn transition(cell: &AnalysedCell, arc: &Arc) -> Self {
        let measured = outputs(cell).filter(|output| **output == arc.output.pin);
        StartRow::of(cell, &arc.start, measured, &[])
    }

    /// Where a hidden arc starts: its vector holds every output.
    pub(crate) fn hidden(cell: &AnalysedCell, h: &HiddenArc) -> Self {
        StartRow::of(cell, &h.start, outputs(cell), &[])
    }

    /// Where a constraint starts: its vector leaves every output `X`.
    pub(crate) fn constraint(cell: &AnalysedCell, c: &Constraint) -> Self {
        StartRow::of(cell, &c.state, std::iter::empty(), c.victim_names())
    }

    /// The state a leakage block rests in, whose condition names the inputs and the outputs that follow
    /// from no others.
    pub(crate) fn leakage(cell: &AnalysedCell, l: &LeakageState) -> Self {
        StartRow::of(cell, &l.state, outputs(cell), &[])
    }
}

fn outputs(cell: &AnalysedCell) -> impl Iterator<Item = &Symbol> {
    cell.outputs.iter().map(|o| &o.name)
}

fn is_output(cell: &AnalysedCell, node: &Symbol) -> bool {
    outputs(cell).any(|output| output == node)
}

/// Whether a block's vector identifies the state it starts from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Start {
    /// The cell rests in one state under the levels the vector states.
    Identified,
    /// The cell rests in several, so the block states the level of each node it lists. `nodes` are the
    /// exposed nodes it lists to tell apart the states its pins and probed nodes do not.
    Open { nodes: Vec<Symbol> },
}

impl Start {
    /// The exposed nodes the block lists.
    pub(crate) fn nodes(&self) -> &[Symbol] {
        match self {
            Start::Identified => &[],
            Start::Open { nodes } => nodes,
        }
    }
}

/// The start of every block a cell states, read by key alone.
#[derive(Debug, Default)]
pub(crate) struct Starts {
    rows: HashMap<StartRow, Start>,
}

impl Starts {
    /// Work out the start of each of `rows` from `rest`, every rest state of `m`.
    pub(crate) fn of<B: Brand, C: ManagerCell + Send + Sync>(
        m: &Machine<B, C>,
        rest: &[LeakageState],
        rows: HashSet<StartRow>,
    ) -> Self {
        // A cell with no function has no signal beside its inputs, and every vector states those.
        let Some(function) = m.deltas.iter().chain(&m.combinational).next() else {
            let identified = rows.into_iter().map(|row| (row, Start::Identified));
            return Starts {
                rows: identified.collect(),
            };
        };
        let builder = function.delta.builder();
        let rest = points_bdd(&builder, rest.iter().map(|l| l.state.clone()));
        Starts {
            rows: rows
                .into_par_iter()
                .map(|row| {
                    let start = start(&rest, &row);
                    (row, start)
                })
                .collect(),
        }
    }

    pub(crate) fn at(&self, row: &StartRow) -> &Start {
        self.rows
            .get(row)
            .expect("the table is built over the start of every record")
    }
}

/// The start of a block at `row`, over `rest`, the function of the cell's rest states.
fn start<B: Brand, C: ManagerCell>(rest: &Bdd<B, C>, row: &StartRow) -> Start {
    let builder = rest.builder();
    // The states left open once `known` is fixed, over the nodes the block can list.
    let open = |known: &Minterm<Symbol>| {
        let left = match rest.evaluate(known) {
            Ok(constant) => builder.constant(constant),
            Err(left) => left,
        };
        let unlisted: Vec<Symbol> = left
            .variables()
            .filter(|signal| !row.reached.vars().contains(signal))
            .collect();
        left.exists(unlisted)
    };
    let beside = |known: &Minterm<Symbol>| -> Vec<Symbol> {
        let nodes = row.reached.vars().iter();
        nodes
            .filter(|node| !known.vars().contains(node))
            .cloned()
            .collect()
    };
    let own = points_bdd(&builder, [row.reached.project_to(beside(&row.stated))]);
    if open(&row.stated).equivalent_to(&own) {
        return Start::Identified;
    }
    let nodes = beside(&row.listed);
    let states = open(&row.listed).cover_over(&nodes).maximize();
    let states: BTreeSet<&Minterm<Symbol>> = states.cubes().map(|state| state.inputs()).collect();
    Start::Open {
        nodes: identifying(&builder, &nodes, &states),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::LazyLock;

    use espresso_logic::{Minterm, Symbol};
    use rayon::prelude::*;

    use super::{outputs, Start, StartRow};
    use crate::logic::arcs::PinEdge;
    use crate::model::{analyse_one, parse_spec, AnalysedCell, ConstraintPins};

    /// Every example cell with its constraints generated, so each kind of record is present.
    static EXAMPLES: LazyLock<Vec<AnalysedCell>> = LazyLock::new(|| {
        [
            include_str!("../../examples/cells.toml"),
            include_str!("../../examples/sequentials.toml"),
        ]
        .into_par_iter()
        .flat_map(|src| parse_spec(src).expect("the example parses").cells)
        .map(|mut cell| {
            cell.constraint_arcs = ConstraintPins::All;
            cell.analyse().expect("the example analyses")
        })
        .collect()
    });

    /// Every example cell's arc view with the start of each block it can state.
    fn starts() -> impl ParallelIterator<Item = (&'static AnalysedCell, StartRow)> {
        EXAMPLES.par_iter().flat_map(|cell| {
            let cell = cell.arc_view();
            rows(cell).into_par_iter().map(move |row| (cell, row))
        })
    }

    /// The start of every block `cell` can state.
    fn rows(cell: &AnalysedCell) -> Vec<StartRow> {
        let leakage = cell.leakage.iter().map(|l| StartRow::leakage(cell, l));
        let arcs = cell.arcs.iter().map(|arc| StartRow::transition(cell, arc));
        let hidden = cell.hidden_arcs.iter().map(|h| StartRow::hidden(cell, h));
        let constraints = cell.constraints.iter();
        let constraints = constraints.map(|c| StartRow::constraint(cell, c));
        leakage
            .chain(arcs)
            .chain(hidden)
            .chain(constraints)
            .collect()
    }

    /// The rest states of `cell` agreeing with `known`, each at the levels of the nodes `row` reaches.
    fn agreeing(
        cell: &AnalysedCell,
        row: &StartRow,
        known: &Minterm<Symbol>,
    ) -> HashSet<Minterm<Symbol>> {
        cell.leakage
            .iter()
            .filter(|l| l.state.is_subset_of(known))
            .map(|l| l.state.project_to(row.reached.vars()))
            .collect()
    }

    #[test]
    fn a_vector_identifies_a_start_where_one_rest_state_agrees_with_it() {
        let identified: HashSet<bool> = starts()
            .map(|(cell, row)| {
                let one = agreeing(cell, &row, &row.stated).len() == 1;
                let start = cell.starts.at(&row);
                assert_eq!(*start == Start::Identified, one, "{:?}: {row:?}", cell.name);
                one
            })
            .collect();
        assert_eq!(identified.len(), 2, "the examples cover both verdicts");
    }

    #[test]
    fn the_nodes_named_tell_apart_every_state_the_listed_nodes_leave_open_and_none_is_spare() {
        let named: usize = starts()
            .map(|(cell, row)| {
                let start = cell.starts.at(&row);
                let nodes = start.nodes();
                let states = agreeing(cell, &row, &row.listed);
                let told_apart = |nodes: &[Symbol]| {
                    let levels: HashSet<_> = states.iter().map(|s| s.project_to(nodes)).collect();
                    levels.len()
                };
                assert_eq!(told_apart(nodes), states.len(), "{:?}: {row:?}", cell.name);
                for (i, node) in nodes.iter().enumerate() {
                    let mut fewer = nodes.to_vec();
                    fewer.remove(i);
                    assert!(
                        told_apart(&fewer) < states.len(),
                        "{:?} names {node} for nothing: {row:?}",
                        cell.name
                    );
                }
                nodes.len()
            })
            .sum();
        assert!(named > 0, "the examples name exposed nodes");
    }

    #[test]
    fn an_output_left_unstated_leaves_the_start_open_and_names_no_node() {
        // A C-element holds either level where its inputs differ. Its constraints leave Q unstated there,
        // so their start is open, and stating Q is all it takes; a transition states Q by its edge.
        let src = r#"
[[cell]]
name = "C2"
inputs = ["A", "B"]
constraint_arcs = true
[cell.outputs]
Q = "A*B + Q*(A+B)"
"#;
        let cell = analyse_one(src);
        assert!(!cell.constraints.is_empty(), "the C-element is constrained");
        for c in &cell.constraints {
            let a = c.state.value_of("A");
            let start = cell.starts.at(&StartRow::constraint(&cell, c));
            if a == c.state.value_of("B") {
                assert_eq!(*start, Start::Identified, "{c:?}");
            } else {
                assert_eq!(*start, Start::Open { nodes: Vec::new() }, "{c:?}");
            }
        }
        for arc in &cell.arcs {
            let start = cell.starts.at(&StartRow::transition(&cell, arc));
            assert_eq!(*start, Start::Identified, "{arc:?}");
        }
    }

    #[test]
    fn the_edge_an_output_makes_does_not_identify_the_state_it_starts_from() {
        // A clock gated by a latch on another clock: GCLK rests low with CLK low whatever EN holds, and
        // rises with CLK only where EN is high. EN is what the start leaves to state.
        let src = r#"
[[cell]]
name = "GATE"
inputs = ["CLK", "G", "D"]
expose = ["EN"]
[cell.internal]
EN = "G*D + !G*EN"
[cell.outputs]
GCLK = "CLK*EN"
"#;
        let cell = analyse_one(src);
        let cell = cell.arc_view();
        let rises = |edge: &PinEdge| edge.edge.settled_level();
        let held = cell.arcs.iter().filter(|arc| {
            arc.related == "CLK" && rises(&arc.output) && arc.start.value_of("G") == Some(false)
        });
        let mut seen = 0;
        for arc in held {
            let start = cell.starts.at(&StartRow::transition(cell, arc));
            let nodes = vec![Symbol::from("EN")];
            assert_eq!(*start, Start::Open { nodes }, "{arc:?}");
            seen += 1;
        }
        assert!(seen > 0, "CLK drives GCLK up while the latch holds");
        assert_eq!(outputs(cell).count(), 1);
    }
}
