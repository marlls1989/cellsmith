//! What a cell's inputs settle on their own, for each input row a condition names.
//!
//! A block's condition names the inputs it holds and the outputs those inputs leave open. An output is
//! settled by the held inputs where settling from them alone, with every other column absent, defines
//! it — the settle that seeds the exploration ([`super::machine::explore`]). It runs until nothing more
//! propagates, so an input that decides an output through the cell's own state, a cleared master
//! deciding the slave it feeds, settles that output. A pin the block switches is absent like the state,
//! since the condition does not name it.
//!
//! The answer depends on the held inputs and on nothing else about the state a record was measured at, so
//! it is worked out once per distinct input row and shared by every record that names it.

use std::collections::{HashMap, HashSet};

use espresso_logic::bdd::{Brand, ManagerCell};
use espresso_logic::{Minterm, Symbol};
use rayon::prelude::*;

use crate::logic::analysis::Machine;
use crate::logic::machine;

/// The output levels each row of held inputs settles, read by key alone.
#[derive(Debug, Default)]
pub(crate) struct SettledOutputs {
    /// A row of held inputs, to the row of outputs it settles: an output it leaves open is absent there.
    rows: HashMap<Minterm<Symbol>, Minterm<Symbol>>,
}

impl SettledOutputs {
    /// Settle each of `rows` on the machine `m`.
    pub(crate) fn of<B: Brand, C: ManagerCell + Send + Sync>(
        m: &Machine<B, C>,
        rows: HashSet<Minterm<Symbol>>,
    ) -> Self {
        let deltas = m.coordinate_deltas();
        let columns: Vec<&Symbol> = m
            .cell
            .inputs
            .iter()
            .chain(deltas.iter().map(|c| &c.signal))
            .collect();
        let outputs: Vec<&Symbol> = m.cell.outputs.iter().map(|o| &o.name).collect();
        SettledOutputs {
            rows: rows
                .into_par_iter()
                .map(|held| {
                    // A step from absent columns only defines more of them and never moves one already
                    // defined, so the settle always arrives.
                    let settled = machine::settle(&deltas, &held.project_to(&columns))
                        .expect("a settle from absent columns cannot cycle");
                    let settled = settled.project_to(&outputs);
                    (held, settled)
                })
                .collect(),
        }
    }

    /// The outputs `held` leaves open, a row the table was built over.
    pub(crate) fn unsettled_by(&self, held: &Minterm<Symbol>) -> impl Iterator<Item = &Symbol> {
        let settled = self
            .rows
            .get(held)
            .expect("the table is built over the held inputs of every record");
        settled
            .vars()
            .iter()
            .zip(settled.iter())
            .filter_map(|(output, level)| level.is_none().then_some(output))
    }
}
