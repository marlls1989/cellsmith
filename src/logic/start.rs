//! What a block sets to put the cell in the state it starts from.
//!
//! The inputs a block holds drive the cell, and every node that follows from them settles on its own.
//! Where they leave a node able to rest at either level, the block sets the state: a `define_arc` in its
//! `-ic`, a `define_leakage` in the `-when` naming its pins and the `-vector` forcing an internal node.
//!
//! A level set on a node reaches what the node drives and nothing that drives it. So a node settles where
//! its own function, as the spec writes it, leaves it one level to rest at once the nodes set are at
//! theirs. Setting `QN` of a C-element written `QN = !(A*B + IQ*(A+B))`, `IQ = !QN`, `Q = !QN` settles
//! `Q`; setting `Q` leaves `QN` and `IQ` holding either value between them. The functions are read before
//! the state-space minimisation, which rewrites one node of such a loop as an alias of another and with it
//! which of them drives which.
//!
//! The exposed nodes set are the fewest that settle every node the block can list. An output is itself the
//! state where no exposed node settles it, and is then set beside them.
//!
//! The functions of the signals, each held equal to its own signal, are one Boolean function true at every
//! point the cell can rest at. Setting a node puts its level in place of its function. With one variable
//! per exposed node choosing between the two, quantifying the signals away leaves the function of the
//! choices that settle the cell, whose smallest is taken ([`smallest_set`]).

use std::collections::{BTreeMap, HashMap, HashSet};

use espresso_logic::bdd::{Bdd, Brand, ManagerCell};
use espresso_logic::{Minterm, Symbol};
use rayon::prelude::*;

use crate::logic::constraint::Constraint;
use crate::logic::edge::points_bdd;
use crate::logic::identify::smallest_set;
use crate::model::AnalysedCell;

/// The state one block starts from, by the nodes it can list. Every row is over the cell's own names.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct StartRow {
    inputs: Minterm<Symbol>,
    outputs: Minterm<Symbol>,
    /// The nodes the block probes that are no outputs. It lists them whatever its start.
    probed: Minterm<Symbol>,
    /// The exposed nodes the block does not probe, which it lists where it has to set them.
    exposed: Minterm<Symbol>,
}

impl StartRow {
    /// The start of a block measuring from `state` and probing no internal node: a transition, a hidden arc
    /// or a rest state.
    pub(crate) fn of(cell: &AnalysedCell, state: &Minterm<Symbol>) -> Self {
        StartRow::probing(cell, state, &[])
    }

    /// The start of a constraint's block, which probes its victims.
    pub(crate) fn constraint(cell: &AnalysedCell, c: &Constraint) -> Self {
        StartRow::probing(cell, &c.state, c.victim_names())
    }

    fn probing(cell: &AnalysedCell, state: &Minterm<Symbol>, probed: &[Symbol]) -> Self {
        let outputs = || cell.outputs.iter().map(|o| &o.name);
        let internal = |node: &&Symbol| !outputs().any(|output| output == *node);
        let exposed = cell.exposed_signals().filter(|node| !probed.contains(node));
        StartRow {
            inputs: state.project_to(&cell.inputs),
            outputs: state.project_to(outputs()),
            probed: state.project_to(probed.iter().filter(internal)),
            exposed: state.project_to(exposed),
        }
    }

    /// Every node the block can list beside its inputs, at its level.
    fn levels(&self) -> impl Iterator<Item = Minterm<Symbol>> + '_ {
        [&self.outputs, &self.probed, &self.exposed]
            .into_iter()
            .flat_map(|row| row.vars().iter().map(|node| row.project_to([node])))
    }
}

/// Whether the inputs a block holds settle the state it starts from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Start {
    /// Every node the block can list follows from the inputs.
    Settled,
    /// Some node can rest at either level under the inputs, so the block sets the state. `nodes` are the
    /// exposed nodes it lists to do so; where there are none, the outputs and probed nodes are the state.
    Open { nodes: Vec<Symbol> },
}

impl Start {
    /// The exposed nodes the block lists.
    pub(crate) fn nodes(&self) -> &[Symbol] {
        match self {
            Start::Settled => &[],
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
    /// Work out the start of each of `rows` over `written`, each signal's function as the spec writes it.
    pub(crate) fn of<B: Brand, C: ManagerCell + Send + Sync>(
        written: &BTreeMap<Symbol, Bdd<B, C>>,
        rows: HashSet<StartRow>,
    ) -> Self {
        Starts {
            rows: rows
                .into_par_iter()
                .map(|row| {
                    let start = start(written, &row);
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

/// The start of a block at `row`, over `written`, the functions of the cell's signals.
fn start<B: Brand, C: ManagerCell>(written: &BTreeMap<Symbol, Bdd<B, C>>, row: &StartRow) -> Start {
    // A cell with no function has nothing but inputs.
    let Some(function) = written.values().next() else {
        return Start::Settled;
    };
    let builder = function.builder();
    let all = |parts: &mut dyn Iterator<Item = Bdd<B, C>>| {
        parts.fold(builder.constant(true), |all, part| &all & &part)
    };
    // Each signal resting where its function puts it, under the inputs held.
    let follows: BTreeMap<&Symbol, Bdd<B, C>> = written
        .iter()
        .map(|(signal, function)| {
            let function = match function.evaluate(&row.inputs) {
                Ok(constant) => builder.constant(constant),
                Err(left) => left,
            };
            let equation = builder.var(signal).ite(&function, &!&function);
            (signal, equation)
        })
        .collect();
    let level: BTreeMap<Symbol, Bdd<B, C>> = row
        .levels()
        .map(|level| (level.vars()[0].clone(), points_bdd(&builder, [level])))
        .collect();
    // The points the cell can rest at with `set` at their levels, and the nodes those leave open.
    let resting = |set: &[Symbol]| {
        all(&mut follows.iter().map(|(signal, equation)| {
            let set = set.contains(signal);
            if set { &level[*signal] } else { equation }.clone()
        }))
    };
    let unsettled = |set: &[Symbol]| -> Vec<Symbol> {
        let resting = resting(set);
        let elsewhere = |at: &Bdd<B, C>| &resting & &!at;
        level
            .iter()
            .filter(|(_, at)| !elsewhere(at).equivalent_to(&builder.constant(false)))
            .map(|(node, _)| node.clone())
            .collect()
    };
    if unsettled(&[]).is_empty() {
        return Start::Settled;
    }

    // What the block sets whichever exposed nodes it lists: the nodes it probes, and each output that
    // setting every exposed node still leaves open.
    let exposed = row.exposed.vars();
    let mut set: Vec<Symbol> = row.probed.vars().iter().chain(exposed).cloned().collect();
    loop {
        let open = unsettled(&set);
        if open.is_empty() {
            break;
        }
        set.extend(open);
    }
    set.retain(|node| !exposed.contains(node));

    // One variable per exposed node, true where it is set. A signal's name holds no space.
    let choices: Vec<Symbol> = exposed
        .iter()
        .map(|node| Symbol::from(format!("set {node}")))
        .collect();
    let resting = all(&mut follows.iter().map(|(signal, equation)| {
        if set.contains(signal) {
            return level[*signal].clone();
        }
        match exposed.iter().position(|node| node == *signal) {
            Some(i) => builder.var(&choices[i]).ite(&level[*signal], equation),
            None => equation.clone(),
        }
    }));
    let own = all(&mut level.values().cloned());
    let leaves_open = (&resting & &!&own).exists(written.keys());
    let nodes = smallest_set(&!&leaves_open, &choices);
    Start::Open {
        nodes: nodes.into_iter().map(|i| exposed[i].clone()).collect(),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use espresso_logic::{bdd_builder, Minterm, Symbol};
    use rayon::prelude::*;

    use super::{Start, StartRow};
    use crate::model::{
        analyse_one, build_signal_bdds, parse_spec, AnalysedCell, Cell, ConstraintPins,
    };

    /// The start of every block `cell` can state.
    fn rows(cell: &AnalysedCell) -> HashSet<StartRow> {
        let states = cell.leakage.iter().map(|l| &l.state);
        let states = states.chain(cell.arcs.iter().map(|arc| &arc.start));
        let states = states.chain(cell.hidden_arcs.iter().map(|h| &h.start));
        let constraints = cell.constraints.iter();
        states
            .map(|state| StartRow::of(cell, state))
            .chain(constraints.map(|c| StartRow::constraint(cell, c)))
            .collect()
    }

    /// One combination of levels over a cell's signals, a bit per signal: the levels, and the signals
    /// whose own function puts them at the other level there.
    struct Point {
        levels: u32,
        moved: u32,
    }

    /// Every combination of levels over the signals of a cell under one row of inputs.
    struct Points {
        signals: Vec<Symbol>,
        points: Vec<Point>,
    }

    impl Points {
        fn of(spec: &Cell, inputs: &Minterm<Symbol>) -> Self {
            let builder = bdd_builder!();
            let written = spec.analyse_signals().expect("the example is valid");
            let functions = build_signal_bdds(&written, &builder);
            let signals: Vec<Symbol> = functions.keys().cloned().collect();
            let points = (0..1u32 << signals.len()).map(|levels| {
                let held = |i: usize| levels >> i & 1 == 1;
                let inputs = inputs
                    .vars()
                    .iter()
                    .map(|pin| (pin.clone(), inputs.value_of(pin)));
                let signals = signals.iter().enumerate();
                let row: Vec<_> = inputs
                    .chain(signals.map(|(i, signal)| (signal.clone(), Some(held(i)))))
                    .collect();
                let point = Minterm::labeled(&row).expect("no signal is an input");
                let moved = functions.values().enumerate().filter(|(i, function)| {
                    let Ok(level) = function.evaluate(&point) else {
                        panic!("a point fixes every signal");
                    };
                    level != held(*i)
                });
                let moved = moved.map(|(i, _)| 1 << i).sum();
                Point { levels, moved }
            });
            let points = points.collect();
            Points { signals, points }
        }

        fn mask<'a>(&self, nodes: impl IntoIterator<Item = &'a Symbol>) -> u32 {
            let bit = |node: &Symbol| self.signals.iter().position(|signal| signal == node);
            let bits = nodes
                .into_iter()
                .map(|node| 1 << bit(node).expect("a signal"));
            bits.sum()
        }

        /// The nodes among `listed` left open once those in `set` are at their levels in `state`: the ones
        /// at another level at some point where every signal but those set rests.
        fn open(&self, state: u32, set: u32, listed: u32) -> u32 {
            let points = self.points.iter();
            points
                .filter(|p| p.moved & !set == 0 && (p.levels ^ state) & set == 0)
                .fold(0, |open, p| open | (p.levels ^ state) & listed)
        }
    }

    /// Hold every start of `spec` to the walk over its signals' levels. Returns the exposed nodes named.
    fn check(mut spec: Cell) -> usize {
        spec.constraint_arcs = ConstraintPins::All;
        let analysed = spec.analyse().expect("the example analyses");
        let cell = analysed.arc_view();
        let rows = rows(cell);
        let held: HashSet<Minterm<Symbol>> = rows.iter().map(|row| row.inputs.clone()).collect();
        let named = held.into_par_iter().map(|inputs| {
            let points = Points::of(&spec, &inputs);
            let rows = rows.iter().filter(|row| row.inputs == inputs);
            let named = rows.map(|row| {
                let nodes = [&row.outputs, &row.probed, &row.exposed];
                let listed = points.mask(nodes.iter().flat_map(|row| row.vars()));
                let high = nodes.iter().flat_map(|row| {
                    let vars = row.vars().iter();
                    vars.filter(|node| row.value_of(*node) == Some(true))
                });
                let state = points.mask(high);
                let open = |set| points.open(state, set, listed);
                let start = cell.starts.at(row);
                assert_eq!(
                    *start == Start::Settled,
                    open(0) == 0,
                    "{:?}: {row:?}",
                    cell.name
                );
                if *start == Start::Settled {
                    return 0;
                }
                // The outputs no exposed node settles are the state beside the nodes named.
                let probed = points.mask(row.probed.vars());
                let exposed = points.mask(row.exposed.vars());
                let outputs = open(probed | exposed);
                assert_eq!(outputs & !points.mask(row.outputs.vars()), 0);
                let named = points.mask(start.nodes());
                let settles = |nodes: u32| open(probed | outputs | nodes) == 0;
                assert!(
                    settles(named),
                    "{:?} is left open: {row:?} {start:?}",
                    cell.name
                );
                for fewer in 0..=exposed {
                    let fewer_nodes =
                        fewer & !exposed == 0 && fewer.count_ones() < named.count_ones();
                    assert!(
                        !(fewer_nodes && settles(fewer)),
                        "{:?} names more than it needs: {row:?} {start:?}",
                        cell.name
                    );
                }
                start.nodes().len()
            });
            named.sum::<usize>()
        });
        named.sum()
    }

    #[test]
    fn the_nodes_set_settle_every_example_and_no_fewer_do() {
        let named: usize = [
            include_str!("../../examples/cells.toml"),
            include_str!("../../examples/sequentials.toml"),
        ]
        .into_par_iter()
        .flat_map(|src| parse_spec(src).expect("the example parses").cells)
        .map(check)
        .sum();
        assert!(named > 0, "the examples name exposed nodes");
    }

    /// The nodes the C-element of `functions` sets where its inputs differ, whichever block starts there.
    /// Checks that every block starting there sets the state, and that none does where the inputs agree.
    fn held_c_element(functions: &str) -> Vec<Symbol> {
        let analysed = analyse_one(&format!(
            "[[cell]]\nname = \"C2\"\ninputs = [\"A\", \"B\"]\nconstraint_arcs = true\n{functions}"
        ));
        let cell = analysed.arc_view();
        let mut held = HashSet::new();
        for row in rows(cell) {
            let differ = row.inputs.value_of("A") != row.inputs.value_of("B");
            match cell.starts.at(&row) {
                Start::Settled => assert!(!differ, "{row:?}"),
                Start::Open { nodes } => {
                    assert!(differ, "{row:?}");
                    if row.probed.vars().is_empty() {
                        held.insert(nodes.clone());
                    }
                }
            }
        }
        assert_eq!(held.len(), 1, "{held:?}");
        held.into_iter().next().expect("one set")
    }

    #[test]
    fn an_output_is_the_state_where_no_node_is_exposed() {
        let own = "[cell.outputs]\nQ = \"A*B + Q*(A+B)\"";
        assert!(held_c_element(own).is_empty());
        let internal = "[cell.internal]\nIQ = \"!QN\"\nQN = \"!(A*B + IQ*(A+B))\"\n[cell.outputs]\nQ = \"!QN\"";
        assert!(held_c_element(internal).is_empty());
    }

    #[test]
    fn an_exposed_node_upstream_of_the_output_is_set() {
        for (expose, set) in [("\"QN\"", "QN"), ("\"IQ\"", "IQ"), ("\"QN\", \"IQ\"", "QN")] {
            let functions = format!(
                "expose = [{expose}]\n[cell.internal]\nIQ = \"!QN\"\nQN = \"!(A*B + IQ*(A+B))\"\n\
                 [cell.outputs]\nQ = \"!QN\""
            );
            assert_eq!(
                held_c_element(&functions),
                [Symbol::from(set)],
                "exposing {expose}"
            );
        }
    }

    #[test]
    fn an_exposed_node_downstream_of_the_output_is_not_set() {
        let functions =
            "expose = [\"W\"]\n[cell.internal]\nW = \"!Q\"\n[cell.outputs]\nQ = \"A*B + Q*(A+B)\"";
        assert!(held_c_element(functions).is_empty());
    }
}
