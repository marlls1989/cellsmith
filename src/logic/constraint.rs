//! The **constraints** generated from a cell's detected hazards: the record every constraint arc is
//! rendered from, and the pass that derives them.
//!
//! Detection ([`super::confluence`] and [`super::width`]) reports what the machine does under
//! closely-timed input changes; generation here states the timing that removes it. A constraint follows
//! the hazard's [`Cause`] — what the timing is between — and nothing else: the
//! [`Outcome`](super::hazard::Outcome) is what told detection there was a hazard at all, and the same
//! timing removes a race whether it settles indeterminately or never settles.
//!
//! - [`Cause::Toggle`] yields no constraint: a separation states that two edges stay apart, and a lone
//!   toggle names one edge, with nothing to be separated from.
//! - [`Cause::Race`] is a **separation** between its two pins: a directed
//!   [`ConstraintKind::SetupHold`] (clock ← data — the DFF's `D` around `CLK`) where exactly one of the
//!   pair is a declared clock, else a symmetric [`ConstraintKind::NonSeq`] (a mutex's `A`/`B`, a
//!   C-element's `A↓`/`B↑`, an SR latch's simultaneous release). Clocks are *declared* inputs; the race
//!   geometry is left out of the decision because inferring a clock from race order would be
//!   state-dependent — the same pins read one way from one held state and the other way from another —
//!   so it would distinguish nothing real.
//! - [`Cause::Pulse`] is a [`ConstraintKind::MinPulseWidth`]: the width a pulse on that one pin must
//!   have for the nodes the record names to reach the outcome the reference close settles to (see
//!   [`super::width`] for the reference). Liberate measures that width off the emitted block, narrowing
//!   the pulse until the probed behaviour fails.
//!
//! [`Constraint::pin`] is the pin the constraint constrains — the emitted block's `-pin` — under every
//! kind. What a kind adds is the OTHER pin of a separation, which a minimum pulse width does not have.
//! Which pins a NAMED selection reaches a constraint by is the kind's to state as well, and
//! [`Constraint::selected_by`] states it.
//!
//! **One constraint per situation, and a situation is a CAUSE.** A cause is a starting state and a
//! transition, so `Situation` is the kind with its pins and the edge each makes, plus the state the
//! probe acted from. What is NOT in it is the effect: which node suffers what. Several records read one
//! situation — a pair that both diverges and never settles, a pulse that both rings and lands somewhere
//! its reference does not — and one constraint removes them all, because the timing that removes a
//! cause removes every consequence of it. They meet here as that constraint, whose `nodes` are the
//! UNION of the victims each of them named: one block, probing every node any outcome of the cause
//! attacks.
//!
//! The STATE is the key, not the input condition it projects to. Every other arc kind in this tool keys
//! on the state a measurement is taken from, and a state-holding cell reaches one input assignment in
//! several stored states: keying on the condition would fold those together here, before emission had a
//! chance to see them. Emission is where that fold belongs — two constraints its `-ic` and `-vector`
//! cannot tell apart render one block, and the masked-arc warning names them, which is how a spec author
//! learns that the nodes the cell exposes do not distinguish two situations it is being asked to
//! characterise.

use espresso_logic::bdd::{Brand, ManagerCell};
use espresso_logic::{Minterm, Symbol};
use indexmap::map::Entry;
use indexmap::IndexMap;

use crate::logic::analysis::Machine;
use crate::logic::arcs::{ArcLevels, PinEdge};
use crate::logic::hazard::{Cause, Hazard};
use crate::logic::machine::Delta;
use crate::model::ConstraintPins;

/// What a constraint relates its pin to: the other pin of a separation, or the pin itself.
///
/// Picking the variant IS the classification — a minimum pulse width holds one pin against its own
/// second edge, so there is no second pin for it to name.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum ConstraintKind {
    /// A directed separation: the constrained pin is data, and this is the declared clock it is held
    /// around, with the edge that clock makes.
    SetupHold { clock: PinEdge },
    /// A symmetric separation between two requests, neither of which is a declared clock: the other
    /// request, with the edge it makes.
    NonSeq { other: PinEdge },
    /// A minimum pulse width on the constrained pin, which the emitted block names on both `-pin` and
    /// `-related_pin`: the constraint relates the pin to itself.
    MinPulseWidth,
}

/// One constraint generated to remove a detected hazard, rendered by the arcs emitter as the
/// `define_arc` block(s) its kind calls for.
///
/// ONE PROBED STATE, as on the [`Hazard`] the views are inherited from: `prevector` walks to `state`,
/// `levels` are the pin levels read there and `nodes` the victim levels read there, so the block's
/// `-vector` and its `-ic` describe one and the same starting point. A situation keys on that state, so
/// the readings it merges were all measured at it — which is why [`merged_victims`] can name the victims
/// of every reading and still read each of their levels off the one state.
#[derive(Debug, Clone)]
pub(crate) struct Constraint {
    pub(crate) kind: ConstraintKind,
    /// The pin this constraint constrains — the block's `-pin` — with the edge it makes: the data edge
    /// of a separation, or the pulse's OPENING polarity, rise meaning the pulse is high and fall low. A
    /// minimum-pulse-width block states that one edge, and Liberate searches the width itself.
    pub(crate) pin: PinEdge,
    /// The prevector: the input-assignment path that drives every state variable into the state where
    /// the constraint manifests (each node projected onto the inputs).
    pub(crate) prevector: Vec<Minterm<Symbol>>,
    /// The levels the cell's outputs hold in that state — the constraint arc's `-ic` initial condition,
    /// sampled at the same probed state as `prevector`.
    pub(crate) levels: ArcLevels,
    /// The `-when` condition every block of the constraint carries: the inputs it does not switch, and
    /// each held output they leave unsettled ([`Machine::condition`]). A constraint `-vector` marks every
    /// output `X` — the block states when the switching edges may land and measures nothing the cell does
    /// in response — so those outputs are what tells two contexts of a state-holding cell apart, one
    /// input assignment reaching each over a different stored value.
    pub(crate) condition: Minterm<Symbol>,
    /// The nodes the constrained cause attacks — each a state variable whose settled value it puts at
    /// risk, a flop's master latch under the race between its clock and its data — at the level it holds
    /// at the probed state. The row's variables ARE the victims: the union of the victims every outcome
    /// of that cause named, in signal declaration order, which is the order the hazard's group sampled
    /// them in. The emitted block gives each a column of its own and names them all in one Liberate
    /// `-probe`, so the characterisation measures every node the cause puts at risk, and `-ic`
    /// initialises each of those columns to the level standing beside its name here.
    pub(crate) nodes: Minterm<Symbol>,
    /// The probed state itself: every input and coordinate at the level it holds there. The
    /// prevector reaches it and the levels sample its pins, but only this names the internal nodes no
    /// emitted column carries.
    pub(crate) state: Minterm<Symbol>,
    /// Index of the probed state in the sequential BFS exploration order — the tie-break key the
    /// situation collapse and emission's general-block choice both land on one representative by.
    pub(crate) discovered: usize,
    /// Which rank the observations this constraint was generated from occupy, as [`Hazard::ordinal`]
    /// numbers them: three causes crossed with two outcomes give six (cause, outcome) pairs, which
    /// `Hazard::ordinal` collapses into four ranks by giving a toggle and a race at the same outcome the
    /// same number — the lowest rank among them, where a cause showed more than one outcome. The
    /// constraint follows the cause alone, so nothing here decides what is constrained; it is the last
    /// component of the total order emission picks a representative by.
    pub(crate) ordinal: u8,
}

impl Constraint {
    /// The names alone of the nodes this constraint's cause attacks, in `nodes` order — what the emitted
    /// `-probe` lists and the order the block's victim columns are minted in.
    ///
    /// Emission identifies a constraint by `nodes` whole, names and levels: a victim holding 0 and the
    /// same victim holding 1 are two conditions the timing protects, and each is characterised in its
    /// own right. The names alone serve where a position is read — the `-probe` line and the columns.
    pub(crate) fn victim_names(&self) -> &[Symbol] {
        self.nodes.vars()
    }

    /// Does `selection` ask for this constraint? The pins that reach it are the ones its KIND gives a
    /// role to, so the answer is read off the variant rather than off whichever end happens to be
    /// stored in [`Constraint::pin`].
    ///
    /// A [`ConstraintKind::NonSeq`] is symmetric — its two pins are equals — so naming EITHER end names
    /// the separation that holds them apart. A [`ConstraintKind::SetupHold`] is directed: the data pin
    /// is constrained with respect to the clock, so the data pin selects it and the clock does not.
    /// Naming a clock asks for what that clock is itself subject to — its own minimum pulse width — and
    /// not for the separations other pins are held around it by. A [`ConstraintKind::MinPulseWidth`]
    /// names one pin, which is the pin that selects it.
    pub(crate) fn selected_by(&self, selection: &ConstraintPins) -> bool {
        match &self.kind {
            ConstraintKind::NonSeq { other } => {
                selection.selects(&self.pin.pin) || selection.selects(&other.pin)
            }
            ConstraintKind::SetupHold { .. } | ConstraintKind::MinPulseWidth => {
                selection.selects(&self.pin.pin)
            }
        }
    }
}

/// Generate the constraints that avoid a cell's detected hazards: one [`Constraint`] per detected
/// [`Hazard`] whose cause calls for one, deduplicated per situation (see the module note). `m` is the
/// machine they were detected on. The constraints come out in the order `hazards` first reaches each
/// situation, so one input always gives one order.
pub(crate) fn constrain<B: Brand, C: ManagerCell>(
    m: &Machine<B, C>,
    hazards: &[Hazard],
) -> Vec<Constraint> {
    let deltas = m.coordinate_deltas();
    let mut found: IndexMap<Situation, Constraint> = IndexMap::new();
    for hazard in hazards {
        if let Some(c) = remedy(m, &deltas, hazard) {
            record(&mut found, c);
        }
    }
    found.into_values().collect()
}

/// The constraint that removes `hazard`, or `None` where its cause states no timing to constrain — a
/// lone toggle, which names one edge and so no separation.
///
/// The views the constraint inherits are the hazard's samples of its one probed state (see [`Hazard`]),
/// and this is where they are copied onward, so it is where the prevector is checked against that state:
/// its last step is the probed state's input projection, so the state fixes every input that step names
/// and fixes it the same way — set-wise, the state's assignments are contained in the step's.
fn remedy<B: Brand, C: ManagerCell>(
    m: &Machine<B, C>,
    deltas: &[Delta<B, C>],
    hazard: &Hazard,
) -> Option<Constraint> {
    debug_assert!(
        hazard.state.is_subset_of(hazard.pre_state()),
        "a hazard's prevector must end at the state it was probed from",
    );
    // The declared clocks decide a separation's kind and nothing else.
    let clock_pins = &m.cell.clock_pins;
    let SeparationRole { kind, pin } = match &hazard.cause {
        // A separation states that two edges stay apart, and one edge has nothing to be separated from.
        Cause::Toggle { .. } => return None,
        Cause::Race { pins: [x, y] } => separation(x, y, clock_pins),
        Cause::Pulse { pin } => SeparationRole {
            kind: ConstraintKind::MinPulseWidth,
            pin: pin.clone(),
        },
    };
    let condition = match &kind {
        ConstraintKind::SetupHold { clock: other } | ConstraintKind::NonSeq { other } => {
            m.condition(deltas, &hazard.state, &[&other.pin, &pin.pin])
        }
        ConstraintKind::MinPulseWidth => m.condition(deltas, &hazard.state, &[&pin.pin]),
    };
    Some(Constraint {
        kind,
        pin,
        condition,
        prevector: hazard.prevector.clone(),
        levels: hazard.levels.clone(),
        nodes: hazard.node_levels(),
        state: hazard.state.clone(),
        discovered: hazard.discovered,
        ordinal: hazard.ordinal(),
    })
}

/// The role a pair of racing pins takes in the separation that holds them apart: the [`ConstraintKind`]
/// it becomes, and the pin that becomes the constrained one — a directed setup/hold when exactly one of
/// the pair is a declared clock, with the other pin the data that clock is constrained against, else a
/// symmetric non_seq of the two as they were probed.
struct SeparationRole {
    kind: ConstraintKind,
    pin: PinEdge,
}

/// The role two racing pins take in the separation that holds them apart. See [`SeparationRole`].
fn separation(x: &PinEdge, y: &PinEdge, clock_pins: &[Symbol]) -> SeparationRole {
    let is_clock = |r: &PinEdge| clock_pins.contains(&r.pin);
    if is_clock(x) ^ is_clock(y) {
        let (clk, data) = if is_clock(x) { (x, y) } else { (y, x) };
        SeparationRole {
            kind: ConstraintKind::SetupHold { clock: clk.clone() },
            pin: data.clone(),
        }
    } else {
        SeparationRole {
            kind: ConstraintKind::NonSeq { other: x.clone() },
            pin: y.clone(),
        }
    }
}

/// The pins one situation is about, each with the edge it makes: a constraint's kind carrying EVERY pin
/// it names, the constrained one included, so no pin sits outside the variant that gives it its role.
///
/// A symmetric separation is symmetric in the type. [`SituationKind::NonSeq`] holds its two ends as one
/// sorted pair, so the pair a probe reached one way round and the pair another reached the other way
/// round are the same value by construction, and which end a record calls its constrained pin settles
/// nothing.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum SituationKind {
    /// A directed separation. Its two ends have different roles — data held around a declared clock — so
    /// each keeps a field of its own.
    SetupHold { data: PinEdge, clock: PinEdge },
    /// A symmetric separation, as the unordered pair of the two edges it holds apart.
    NonSeq { pair: [PinEdge; 2] },
    /// A minimum pulse width, on the one pin it holds against that pin's own second edge.
    MinPulseWidth { pin: PinEdge },
}

impl SituationKind {
    fn of(c: &Constraint) -> Self {
        match &c.kind {
            ConstraintKind::SetupHold { clock } => SituationKind::SetupHold {
                data: c.pin.clone(),
                clock: clock.clone(),
            },
            ConstraintKind::NonSeq { other } => {
                let mut pair = [c.pin.clone(), other.clone()];
                pair.sort();
                SituationKind::NonSeq { pair }
            }
            ConstraintKind::MinPulseWidth => SituationKind::MinPulseWidth { pin: c.pin.clone() },
        }
    }
}

/// The CAUSE two observations share when they are readings of ONE situation, and so state one
/// constraint: the pins with the edge each makes and the kind that gives them their roles, plus the
/// state the probe acted from.
///
/// The effect is deliberately absent. Two readings of one cause endanger their own nodes — a ring is not
/// a disagreement between landing points — and the constraint that removes the cause removes both, so
/// the victims merge into the one record rather than splitting it in two.
///
/// The starting state carries the discrimination the input condition would: a condition is that state's
/// input projection, and a state-holding cell reaches one condition in several stored states, which the
/// state tells apart and the condition does not.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Situation {
    kind: SituationKind,
    state: Minterm<Symbol>,
}

impl Situation {
    fn of(c: &Constraint) -> Self {
        Situation {
            kind: SituationKind::of(c),
            state: c.state.clone(),
        }
    }
}

/// Record a generated constraint into the dedup map, merging it into any reading of the same situation
/// already there.
///
/// A situation keys on the probed state, so every reading of one was measured at that single state and
/// carries the same prevector, output levels, input condition and exploration index. What two readings
/// genuinely differ in is the victims they name and which (cause, outcome) cell they were read from: the
/// victims merge, so the block probes every node any outcome of the cause attacks, and the ordinal keeps
/// the lower, which lands emission's representative choice on one answer. Neither states a preference —
/// the merge is a union and the ordinal a fixed numbering of the four ranks the six (cause, outcome)
/// pairs collapse into, a toggle and a race sharing a rank at the same outcome — and the order the
/// surviving constraints come out in states nothing.
fn record(found: &mut IndexMap<Situation, Constraint>, c: Constraint) {
    match found.entry(Situation::of(&c)) {
        Entry::Occupied(mut e) => {
            let kept = e.get_mut();
            kept.nodes = merged_victims(&kept.nodes, &c.nodes, &kept.state);
            kept.ordinal = kept.ordinal.min(c.ordinal);
        }
        Entry::Vacant(e) => {
            e.insert(c);
        }
    }
}

/// The victims of two readings of one situation, merged: every node either names, in the probed state's
/// own column order — which for a state variable is signal declaration order, the order each reading's
/// own row is already in.
///
/// Both readings were measured at `state`, since the situation keys on it, so every node either names
/// holds one level there and the merge cannot disagree with itself. Each level comes from that state:
/// [`Minterm::or`] states WHICH nodes the union names — a variable defined in either row is a column of
/// the result — and combines their values as TRUTH values, so its Kleene table reads a node only one of
/// the two names as `0 | -`, the don't-care. A victim node is a `-probe` column, and `-ic` has to
/// initialise that column to a level.
fn merged_victims(
    kept: &Minterm<Symbol>,
    other: &Minterm<Symbol>,
    state: &Minterm<Symbol>,
) -> Minterm<Symbol> {
    let both = kept.or(other);
    let named = both.vars();
    state.project_to_labels(
        state
            .vars()
            .iter()
            .filter(|&node| named.contains(node))
            .cloned(),
    )
}
