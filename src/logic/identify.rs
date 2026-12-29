//! The outputs a condition names to identify a rest state, for each row of inputs a block holds.
//!
//! A block's condition names every input it holds, and as few outputs as tell apart the rest states the
//! cell has under those inputs. Where every one of them holds the same output levels the inputs identify
//! the state on their own and no output is named; where one output follows another, naming one is enough.
//!
//! Two rest states are told apart by any output they hold at different levels. A set of outputs therefore
//! fails exactly where it leaves out every output some pair of states disagrees on, which is one cube per
//! pair, and the sets that succeed are the complement. That function only ever gains by naming one more
//! output, so its minimised cover is the collection of all its primes, and each prime is a set no output
//! can be dropped from. The smallest is the one named.
//!
//! One set serves every state under a row of inputs, so two conditions over that row always contradict
//! each other on some output they both name, and no combination of levels satisfies both.

use std::collections::{BTreeSet, HashMap, HashSet};

use espresso_logic::bdd::{Bdd, BddBuilder, Brand, ManagerCell};
use espresso_logic::{Minterm, Symbol};
use rayon::prelude::*;

use crate::logic::analysis::Machine;
use crate::logic::edge::points_bdd;
use crate::logic::leakage::LeakageState;
use crate::logic::regions;

/// The outputs named beside each row of held inputs, read by key alone.
#[derive(Debug, Default)]
pub(crate) struct IdentifyingOutputs {
    rows: HashMap<Minterm<Symbol>, Vec<Symbol>>,
}

impl IdentifyingOutputs {
    /// Work out the outputs to name beside each row in `held`, from `rest`, every rest state of `m`.
    ///
    /// Rows naming the same inputs are read off the rest states together, and rows whose states hold the
    /// same output levels share one answer.
    pub(crate) fn of<B: Brand, C: ManagerCell + Send + Sync>(
        m: &Machine<B, C>,
        rest: &[LeakageState],
        held: &HashSet<Minterm<Symbol>>,
    ) -> Self {
        let columns: HashSet<&[Symbol]> = held.iter().map(|row| row.vars()).collect();
        let levels: HashMap<Minterm<Symbol>, BTreeSet<&Minterm<Symbol>>> = columns
            .into_par_iter()
            .flat_map_iter(|inputs| {
                let mut rows: HashMap<_, BTreeSet<_>> = HashMap::new();
                for state in rest {
                    rows.entry(state.inputs.project_to(inputs))
                        .or_default()
                        .insert(&state.levels.outputs);
                }
                rows
            })
            .collect();
        let distinct: HashSet<&BTreeSet<&Minterm<Symbol>>> = levels.values().collect();
        let outputs: Vec<Symbol> = m.cell.outputs.iter().map(|o| o.name.clone()).collect();
        let named: HashMap<_, Vec<Symbol>> = distinct
            .into_par_iter()
            .map(|states| {
                // One state has nothing to be told apart from. Two differ in some output, so the cell has
                // a function to take the builder from.
                let named = if states.len() == 1 {
                    Vec::new()
                } else {
                    let function = m
                        .deltas
                        .iter()
                        .chain(&m.combinational)
                        .next()
                        .expect("a cell with an output has a function");
                    identifying(&function.delta.builder(), &outputs, states)
                };
                (states, named)
            })
            .collect();
        IdentifyingOutputs {
            rows: levels
                .iter()
                .map(|(row, states)| (row.clone(), named[states].clone()))
                .collect(),
        }
    }

    /// The outputs a condition holding the inputs `held` names.
    pub(crate) fn beside(&self, held: &Minterm<Symbol>) -> &[Symbol] {
        self.rows
            .get(held)
            .expect("the table is built over the held inputs of every record")
    }
}

/// The fewest of `outputs` that tell every two of `states` apart, each state the levels it holds them at.
/// Any set of that size serves; taking the first in the order of `outputs` makes every run name the same.
fn identifying<B: Brand, C: ManagerCell>(
    builder: &BddBuilder<B, C>,
    outputs: &[Symbol],
    states: &BTreeSet<&Minterm<Symbol>>,
) -> Vec<Symbol> {
    let states: Vec<_> = states.iter().collect();
    // A variable states that its output is named, so a pair left alike is a cube of negations.
    let left_alike = states.iter().enumerate().flat_map(|(i, a)| {
        states[..i].iter().map(move |b| {
            let unnamed: Vec<_> = a.disagreement(b).map(|o| (o, Some(false))).collect();
            Minterm::labeled(&unnamed).expect("two rows disagree on an output once")
        })
    });
    let tells_apart = !&points_bdd(builder, left_alike);
    let smallest = smallest_set(&tells_apart, outputs);
    smallest.into_iter().map(|i| outputs[i].clone()).collect()
}

/// The smallest set `sets` holds, as indices into `members`. `sets` is a function over `members`, true at
/// each set that serves, a member being true where the set takes it. Any set of that size serves; taking
/// the first in the order of `members` makes every run choose the same.
pub(crate) fn smallest_set<B: Brand, C: ManagerCell>(
    sets: &Bdd<B, C>,
    members: &[Symbol],
) -> Vec<usize> {
    regions::minimise_bdd(sets)
        .cubes()
        .map(|cube| -> Vec<usize> {
            (0..members.len())
                .filter(|&i| cube.inputs().value_of(&members[i]) == Some(true))
                .collect()
        })
        .min_by(|a, b| a.len().cmp(&b.len()).then_with(|| a.cmp(b)))
        .expect("taking every member serves")
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use espresso_logic::{bdd_builder, Minterm, Symbol};

    use super::identifying;

    /// [`identifying`] over states written as one digit per output, in the order `outputs` lists them.
    fn named(outputs: &str, states: &[&str]) -> String {
        let outputs: Vec<Symbol> = outputs
            .chars()
            .map(|o| Symbol::from(o.to_string()))
            .collect();
        let states: Vec<Minterm<Symbol>> = states
            .iter()
            .map(|levels| {
                let row: Vec<_> = outputs
                    .iter()
                    .cloned()
                    .zip(levels.chars().map(|level| Some(level == '1')))
                    .collect();
                Minterm::labeled(&row).unwrap()
            })
            .collect();
        let builder = bdd_builder!();
        identifying(&builder, &outputs, &states.iter().collect::<BTreeSet<_>>())
            .iter()
            .map(Symbol::as_str)
            .collect()
    }

    #[test]
    fn one_set_of_outputs_serves_every_state() {
        // One output high at a time: each state has an output of its own to be known by, and the set that
        // tells all three apart takes two, whichever two they are.
        let named = named("PQR", &["100", "010", "001"]);
        assert!(["PQ", "PR", "QR"].contains(&named.as_str()), "{named}");
    }

    #[test]
    fn the_smallest_set_is_named_over_an_earlier_one() {
        // P, Q and R are high one at a time or not at all, which takes all three, and S and T number the
        // same four states in two.
        assert_eq!(named("PQRST", &["00000", "10001", "01010", "00111"]), "ST");
    }

    #[test]
    fn an_output_every_state_holds_alike_is_not_named() {
        assert_eq!(named("PQR", &["101", "110", "100"]), "QR");
    }
}
