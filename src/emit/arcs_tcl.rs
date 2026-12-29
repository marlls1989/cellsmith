//! Emit Cadence Liberate `define_arc` and `define_leakage` blocks for a cell.
//!
//! A block states its start condition and its stimulus, and nothing about how the cell was walked
//! there: `-type` leads, then the pins.
//!
//! What the emitter produces is [`Block`] VALUES, one per emitted command, in the order the cell states
//! them; the deck's characters are written at the sink, where each block displays itself. The nine
//! `define_arc` variants ARE Liberate's `-type` taxonomy — the three measured transitions, the hidden
//! arc and the five constraint types — and the two `define_leakage` variants are the two forms that
//! command takes, the condition alone where the pins are all there is to set and the columns setting an
//! internal node where one holds the state. What the constructors here have in common they take from helpers naming no kind,
//! `ConstraintColumns` among them — the columns one constraint block carries, under the model's names
//! and the netlist's alike, with the level `-ic` starts each probed victim node at.
//!
//! Arc typing follows the per-arc labels in `crate::logic::edge`, which are SOURCED FROM the arc
//! pipeline itself: each emitted delay arc looks up its own `(output, related clock, clock direction)`
//! key in `crate::logic::edge::EdgeArcs::labels`. A labelled arc is a clock edge after which the value
//! holds independently of the clock level, and Liberate has one token for it: `-type edge`. An
//! unlabelled arc — a data change propagating through an already-transparent latch, or a clock acting by
//! its level rather than being held — stays `-type combinational`, and a declared-async related pin
//! takes precedence with `-type async`. `TransitionIdentity::of` applies that rule, and is the one
//! place a measured transition's kind is decided; picking the variant IS the classification, so the
//! `-type` a block writes and the identity the emitter grouped it under agree by construction.
//! `HiddenIdentity` — a toggled pin and the edge it makes — is a hidden arc's identity in the same
//! way, one kind of block with nothing to classify.
//!
//! **No `define_arc` carries a `-prevector`. That is a DELIBERATE CHOICE, not an omission: `-ic` is
//! cheaper than a prevector.** A prevector is a simulation the characterisation run has to perform to
//! arrive at the start state; `-ic` states that state outright.
//!
//! A block carries an `-ic` where the inputs it holds do not settle the state it starts from (`Start`),
//! and it then gives each `-pinlist` entry the voltage it starts the measured vector at (see
//! `start_voltage`). A purely combinational cell rests in one state under any inputs, so none of its blocks
//! carries one.
//!
//! What `-ic` reaches is exactly the `-pinlist`, so the price is that an internal node the spec does not
//! `expose` has no column and its level goes unstated. That is the trade taken, and it is reported
//! rather than hidden: see [`Conflation`]. The walk is internal to the model — it is what identifies the
//! start state, and `-ic` and the vector's held columns are read off its last step.
//!
//! A cell that exposes internal nodes (`expose = [...]`) is rendered from its ARC VIEW
//! ([`crate::model::AnalysedCell::arc_view`]), the analysis that keeps those nodes as model coordinates.
//! An exposed node is not a pin, so a block that sets the start state through it gives it a
//! `-pinlist` column of its own (see `columns`) between the inputs and the outputs, which `-vector` and
//! `-ic` line up with. On a block MEASURING A TRANSITION that column reads `X`: the vector is stimulus,
//! and a node the cell drives cannot be forced without overriding the behaviour being measured — `-ic`
//! carries its start level instead. A `define_leakage` measures no transition, so its vector states the
//! rest state itself and the column carries the level the node holds there (see `leakage_columns`). Only
//! the arc emitter reads that view — the `define_cell` pinlist (`pinlist`) and every other artifact keep
//! to the cell's actual pins.

use std::collections::hash_map::Entry;
use std::collections::HashMap;
use std::fmt;
use std::hash::Hash;

use espresso_logic::{Minterm, Symbol};
use indexmap::IndexMap;

use crate::emit::block::{
    Block, Column, Condition, Held, LevelColumn, Pulse, RacingPins, Resting, Separation, Toggle,
    Transition,
};
use crate::emit::tcl::{IcColumn, VectorValue};
// `Edge` and `PinEdge` come from their own module, not through `block`: block.rs keeps its `use`
// of them private, so `crate::logic::arcs` stays the one path every consumer reaches them by.
use crate::logic::arcs::{Arc, Edge, HiddenArc, PinEdge};
use crate::logic::constraint::{Constraint, ConstraintKind};
use crate::logic::edge::EdgeLabel;
use crate::logic::leakage::LeakageState;
use crate::logic::start::{Start, StartRow};
use crate::logic::Literal;
use crate::model::{AnalysedCell, ArcClass};

/// Knobs for the arc emitter.
#[derive(Debug, Clone, Copy)]
pub struct ArcsTclOptions {
    /// Emit hidden (whole-cell internal-power) arcs — an input toggles but no output changes — as
    /// `-type hidden` blocks. **On by default.**
    pub emit_internal: bool,
    /// Emit `define_leakage` blocks — one per rest state of the cell, conditioned on the inputs it holds
    /// there and the levels its outputs settle at. **On by default.**
    pub emit_leakage: bool,
}

impl Default for ArcsTclOptions {
    fn default() -> Self {
        Self {
            emit_internal: true,
            emit_leakage: true,
        }
    }
}

/// One emitted block and the cell states it conflates: it was stated once, and several firings rendered
/// it. Every block should express the cell state it measures from, and its columns reach exactly its
/// `-pinlist` — so a firing differing only in an internal node with no column says nothing new, and the
/// node to expose is what the states differ in.
#[derive(Debug)]
pub struct Conflation {
    /// The block that came out, which is the subject a diagnostic names — through
    /// [`Description`](crate::emit::block::Description), read off this same value.
    pub block: Block,
    /// The cell states the one block conflates. None of them is the block's: which firing reached the
    /// emitter first decides nothing, since the block says the same of every one. Read against each
    /// other they agree on what the block states and differ on what it cannot.
    pub states: Vec<Minterm<Symbol>>,
}

/// A cell's `define_arc` and `define_leakage` blocks, in the order the cell first stated each, with the
/// measurements that went unstated for want of a column to tell them apart (see [`Conflation`]). The
/// order carries no meaning; it is the same on every run over one input.
pub struct CellArcs {
    pub blocks: Vec<Block>,
    pub conflations: Vec<Conflation>,
}

/// A run's Liberate blocks as the text they write: every cell's blocks in turn, written into the
/// writer the `arcs.tcl` is going out on. The cells come in the order they were analysed and each
/// cell's blocks in the order [`CellArcs::blocks`] holds them.
pub struct Deck<'a>(pub &'a [CellArcs]);

impl fmt::Display for Deck<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for cell in self.0 {
            for block in &cell.blocks {
                write!(f, "{block}")?;
            }
        }
        Ok(())
    }
}

/// All the blocks a cell states, and the ones that conflate more than one measurement.
///
/// The general arcs are ALWAYS emitted — one representative per transition, rendered without a `-when`
/// line; an arc class the cell selected in its resolved `when` set ADDS its conditioned blocks on top,
/// so the same arc can appear twice. Any derived constraint arcs the cell opted into — its
/// `constraint_arcs` was set, so generation populated `cell.constraints` — follow the delay arcs,
/// through those same two passes: the setup/hold and non_seq pairs holding two pins apart, and the
/// single-pin min_pulse_width blocks. The deck states blocks and nothing else: the hazards the
/// constraints answer to are reported to the user on stderr.
pub fn cell_arcs(cell: &AnalysedCell, opts: ArcsTclOptions) -> CellArcs {
    // Everything below renders the arc view: for a cell that exposes internal nodes that is the analysis
    // carrying them as model coordinates, so its arcs, hazards and leakage states are the ones an
    // exposed column can be read off; for every other cell it IS the cell.
    let cell = cell.arc_view();
    // Each arc class is emitted in two passes. The GENERAL pass comes out ALWAYS: one representative per
    // transition — a related pin's edge driving an output pin's edge — rendered with no `-when` line, so
    // the block generalises over the side inputs' held levels, the held outputs and the internal state
    // the transition was measured from, keeping the member with the shortest prevector (see
    // `generalised`, which also returns how many firings each representative stands for). A class the
    // cell selected in its resolved `when` set then ADDS a `-when` block for every one of its arcs, on
    // top of the general ones, so one arc can appear twice: once as its transition's general
    // representative, once carrying its own condition. The conditioned pass skips a representative whose
    // conditioned block adds nothing over the general one: the transition has a single case (its one
    // context is already what the general block stands for), or the representative renders no `-when` (so
    // the two blocks would be identical). Any non-representative firing renders its own block and is
    // emitted whether or not it carries a condition.
    //
    // One redundancy here is deliberate — do not "optimise" it away. On a transition with more than
    // one context, the representative's OWN conditioned block restates the context its general block
    // already pins, yet it is emitted: the conditioned pass names every context of a multi-context
    // transition explicitly and symmetrically, the representative's included. The two blocks differ —
    // one carries the `-when` — so each is stated in its own right.
    //
    // A CELL STATES EACH BLOCK ONCE ([`Blocks::state`]). Firings that differ only in state the block cannot
    // carry — an internal node with no column, since `-ic` and `-vector` reach exactly the `-pinlist` —
    // render the same block, and repeating it would hand Liberate the same measurement several times
    // over rather than characterising the contexts apart. They are distinct arcs in the model and stay
    // so; what is deduplicated is the emitted block, keyed on everything it states.
    //
    // A block addresses its columns by name, so the aliases it may name together are those whose
    // netlist agrees on the columns IT carries — its [`Group`]. That is asked per block rather than per
    // cell: a block carries the exposed nodes its start state needs and, under a constraint, the nodes
    // its own cause attacks, and it is no business of any other block how those are spelled. A cell that
    // maps no node per alias has one group, holding every alias, for every block.
    let general = generalised(
        &cell.arcs,
        |arc| TransitionIdentity::of(cell, arc),
        |arc| arc.prevector.len(),
    );
    let general_hidden = generalised(&cell.hidden_arcs, HiddenIdentity::of, |h| h.prevector.len());
    let mut blocks = Blocks::new();
    for (i, arc) in cell.arcs.iter().enumerate() {
        if general.contains_key(&i) {
            state_transition(&mut blocks, cell, arc, None);
        }
    }
    if cell.when.contains(ArcClass::Transition) {
        for (i, arc) in cell.arcs.iter().enumerate() {
            // The condition is read once and both used and tested, so the skip rule and the emitted
            // line cannot come apart.
            let when = when(&arc.end, &arc.related);
            let redundant = general
                .get(&i)
                .is_some_and(|&cases| cases == 1 || when.is_none());
            if !redundant {
                state_transition(&mut blocks, cell, arc, when);
            }
        }
    }
    if opts.emit_internal {
        for (i, h) in cell.hidden_arcs.iter().enumerate() {
            if general_hidden.contains_key(&i) {
                state_hidden(&mut blocks, cell, h, None);
            }
        }
        if cell.when.contains(ArcClass::Hidden) {
            // The same rule as the transition pass, over the hidden class's own condition (which
            // names the outputs that identify the state beside the other inputs): a representative whose pin
            // toggles from a single context, or which renders no `-when`, is fully characterised by
            // its general block.
            for (i, h) in cell.hidden_arcs.iter().enumerate() {
                let when = hidden_when(cell, h);
                let redundant = general_hidden
                    .get(&i)
                    .is_some_and(|&cases| cases == 1 || when.is_none());
                if !redundant {
                    state_hidden(&mut blocks, cell, h, when);
                }
            }
        }
    }
    if opts.emit_leakage {
        for l in &cell.leakage {
            for block in leakage_blocks(cell, l) {
                blocks.state(block, l.state.clone());
            }
        }
    }
    // Constraint arcs emit whatever generation produced: `cell.constraints` is populated only when the
    // cell opted in (per-cell `constraint_arcs`, or the global `--constraints` flag), and is empty
    // otherwise — so these loops are their own gate. How many blocks a constraint comes out as is its
    // KIND's (see [`constraint_blocks`]): a separation is characterised from both sides and a minimum
    // pulse width from the one it has.
    //
    // The two passes are the delay arcs': one general block per [`ConstraintIdentity`], rendered from the
    // representative [`constraint_selection`] picked, and — where the cell selected the constraint class —
    // a conditioned block per observation on top, the representative's own included. The skip rule is the
    // same too: a representative standing for a single observation, or rendering no `-when`, is already
    // fully characterised by its general block.
    //
    // Every observation reaches the conditioned pass, an observation another one dominates included: it
    // renders no general block ([`dominates`]) and is still characterised in the input context it was
    // observed in, which is the whole point of that pass. A conditioned block can therefore carry a
    // `-probe` narrower than any general block's.
    let general_constraints = constraint_selection(&cell.constraints);
    for (i, c) in cell.constraints.iter().enumerate() {
        if general_constraints.contains_key(&i) {
            state_constraint(&mut blocks, cell, c, None);
        }
    }
    if cell.when.contains(ArcClass::Constraint) {
        for (i, c) in cell.constraints.iter().enumerate() {
            // One condition per constraint, its members switching the same pins at the same observation
            // (see [`constraint_when`]), so testing it once answers for the whole fan-out.
            let when = constraint_when(cell, c);
            let redundant = general_constraints
                .get(&i)
                .is_some_and(|&cases| cases == 1 || when.is_none());
            if !redundant {
                state_constraint(&mut blocks, cell, c, when);
            }
        }
    }
    blocks.finish()
}

/// The blocks a cell states, each remembering every firing that rendered it. A block says its `-type`,
/// its columns and their `-ic` and `-vector`, its `-when` and the pins it relates — so two firings
/// rendering the same block are one measurement, however they differ in the model.
///
/// The BLOCK ITSELF is the key. Everything a block states is a field of it, so two firings that collide
/// here write the same text — the conditions among those fields being built from sorted literals, and
/// `espresso_logic::BoolExpr`'s equality being structural over its token stream.
///
/// The other direction is not the type's to give: a [`PinEdge`] field is compared whole while the text
/// names its pin alone, so nothing in [`Block`] itself stops two firings differing in an edge from
/// writing one text and being stated twice. What rules that out is the column list. A pin the block
/// switches always carries a column of its own, and that column's [`VectorValue`] IS the edge — `R` for
/// a rise, `F` for a fall — under a measured transition's related pin and output
/// ([`transition_columns`]), a hidden arc's toggled pin ([`hidden_columns`]) and both pins a constraint
/// holds apart ([`constraint_columns`], through [`RacingPins::edge_of`]). Two firings whose text agrees
/// therefore agree on the `-vector` beneath the pins that text names, and so on the edges themselves.
///
/// The map folds a repeated block onto the one already stated and keeps the order each was first stated
/// in. Emission order carries no meaning in the deck; keeping one is what makes the deck the same on
/// every run over one input.
struct Blocks {
    stated: IndexMap<Block, Vec<Minterm<Symbol>>>,
}

impl Blocks {
    fn new() -> Self {
        Blocks {
            stated: IndexMap::new(),
        }
    }

    /// State `block` if the cell has not, and record `firing` — the one state this rendering measures
    /// from — among the states that block covers.
    fn state(&mut self, block: Block, firing: Minterm<Symbol>) {
        self.stated.entry(block).or_default().push(firing);
    }

    /// The cell's blocks, in the order each was first stated, with the conflations among them: a block
    /// covering more than one state expresses none of them (see [`Conflation`]).
    fn finish(self) -> CellArcs {
        let mut blocks = Vec::with_capacity(self.stated.len());
        let mut conflations = Vec::new();
        for (block, states) in self.stated {
            if states.len() > 1 {
                conflations.push(Conflation {
                    block: block.clone(),
                    states,
                });
            }
            blocks.push(block);
        }
        CellArcs {
            blocks,
            conflations,
        }
    }
}

/// What one identity holds while the fold runs: the lowest-rank item met so far, by rank and by index,
/// and how many items the identity has taken.
struct Incumbent<R> {
    rank: R,
    index: usize,
    count: usize,
}

/// One representative per identity: each identity's lowest-rank index into `items`, mapped to how many
/// items carry that identity. `key` states the identity an item falls under and `rank` orders the items
/// within it. Only a strictly lower rank displaces the incumbent, so where several items tie at the
/// minimum any one of them may be kept. A caller reads the map by index: `contains_key` recognises a
/// representative, and the count tells it how many items that representative speaks for.
///
/// `items` arrives enumerated, so a caller that drops items before the fold still keys the map on the
/// position an item holds in the collection it came from (see [`constraint_selection`]).
fn representatives<T, K: Hash + Eq, R: Ord>(
    items: impl Iterator<Item = (usize, T)>,
    key: impl Fn(&T) -> K,
    rank: impl Fn(&T) -> R,
) -> HashMap<usize, usize> {
    let mut groups: HashMap<K, Incumbent<R>> = HashMap::new();
    for (index, item) in items {
        let rank = rank(&item);
        match groups.entry(key(&item)) {
            Entry::Occupied(mut group) => {
                let group = group.get_mut();
                group.count += 1;
                if rank < group.rank {
                    group.rank = rank;
                    group.index = index;
                }
            }
            Entry::Vacant(group) => {
                group.insert(Incumbent {
                    rank,
                    index,
                    count: 1,
                });
            }
        }
    }
    groups
        .into_values()
        .map(|group| (group.index, group.count))
        .collect()
}

/// The general arcs of one class: each identity's representative index into `items`, mapped to the
/// number of firings that identity has. `key` groups the firings — every firing carrying one identity,
/// a [`TransitionIdentity`] for a measured transition and a [`HiddenIdentity`] for a toggle, falls in a
/// single group and one block comes out of it, generalising over the contexts the firings differed in.
/// The rank [`representatives`] picks the representative by is the prevector
/// length, so the representative is one with the SHORTEST prevector: only a strictly shorter prevector
/// displaces the incumbent, and where several firings tie at the minimum any one may be kept. The
/// conditioned pass reads this map by index: `contains_key` recognises a representative, and the firing
/// count tells it whether the representative stands for a single context (see [`cell_arcs`]).
fn generalised<T, K: Hash + Eq>(
    items: &[T],
    key: impl Fn(&T) -> K,
    prevector_len: impl Fn(&T) -> usize,
) -> HashMap<usize, usize> {
    representatives(
        items.iter().enumerate(),
        |item| key(item),
        |item| prevector_len(item),
    )
}

/// The event a transition arc measures, as two [`PinEdge`]s: the driven output with the edge it makes,
/// and the related pin with the edge IT makes — the direction [`related_edge`] reads off the arc's end
/// state. The side inputs' held levels, the held outputs and the internal state are the firing's
/// CONDITION rather than part of the event, so they are absent — one transition yields ONE general block
/// however many contexts it was measured from, and every one of those contexts returns as its own
/// conditioned block under `--when`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct TransitionEvent {
    output: PinEdge,
    related: PinEdge,
}

/// A transition arc's identity. The variant IS Liberate's `-type` taxonomy for a measured transition,
/// and it carries the [`TransitionEvent`] the arc measures.
///
/// The kind is part of the identity because `-type` declares the arc's nature to Liberate and is decided
/// per firing, from the full machine start state (see [`TransitionIdentity::of`]): a transition that
/// classifies differently from different start states is two arc kinds, and collapsing across it would
/// delete one of them from the output.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum TransitionIdentity {
    Async(TransitionEvent),
    Edge(TransitionEvent),
    Combinational(TransitionEvent),
}

impl TransitionIdentity {
    /// A transition arc's identity, and the one place its kind is decided. Async is a
    /// declaration the spec makes about a PIN, so it is read off the cell's `async_pins`: every arc
    /// the pin relates is [`TransitionIdentity::Async`]. Failing that the arc is
    /// [`TransitionIdentity::Edge`] when its FULL context `(output, related, direction, machine start)`
    /// is labelled a clock-edge timing arc in [`crate::logic::edge::EdgeArcs::labels`], else
    /// [`TransitionIdentity::Combinational`]. There is ONE edge category, so two firings that differ
    /// only in internal state can classify differently.
    ///
    /// Classification sits downstream of arc derivation because those labels are derived FROM the
    /// arcs — [`crate::logic::analysis::analyse_machine`] classifies the arc list it has just built —
    /// so a kind exists only once the whole list does.
    fn of(cell: &AnalysedCell, arc: &Arc) -> Self {
        let related_edge = related_edge(arc);
        let transition = TransitionEvent {
            output: arc.output.clone(),
            related: PinEdge {
                pin: arc.related.clone(),
                edge: related_edge,
            },
        };
        if cell.async_pins.contains(&arc.related) {
            TransitionIdentity::Async(transition)
        } else if cell.edge.labels.contains(&EdgeLabel {
            output: arc.output.pin.clone(),
            clock: transition.related.clone(),
            start: arc.start.clone(),
        }) {
            TransitionIdentity::Edge(transition)
        } else {
            TransitionIdentity::Combinational(transition)
        }
    }
}

/// A hidden arc's identity: the toggled [`PinEdge`]. That pin with its edge IS the event; the other
/// inputs' held levels and the held outputs are its condition and ride in [`hidden_when`], so they
/// are absent here for the same reason as in [`TransitionEvent`]. A hidden arc is one kind of block, so
/// nothing here classifies — a toggle no output follows structurally holds no related pin either.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct HiddenIdentity {
    pin: PinEdge,
}

impl HiddenIdentity {
    fn of(h: &HiddenArc) -> Self {
        HiddenIdentity { pin: h.pin.clone() }
    }
}

/// The block a measured transition renders as, classified by [`TransitionIdentity::of`] — the one place
/// a transition's kind is decided, so the block's `-type` and everything else read off this arc agree by
/// construction.
///
/// `when` selects which of [`cell_arcs`]'s two passes the block belongs to: the conditioned one names
/// the context this firing was measured in, the general one carries `None`. The block renders THIS arc's
/// own concrete `-ic` and `-vector` either way — `-vector` is the stimulus Liberate drives and `X` is
/// legal only in the unmonitored-output columns (see [`transition_columns`]), so a general block's
/// generality lives in the ABSENCE of the condition, not in a relaxed vector.
fn transition_block(
    cell: &AnalysedCell,
    group: &Group,
    start: &Start,
    arc: &Arc,
    when: Option<Condition>,
) -> Block {
    let transition = Transition {
        columns: transition_columns(cell, group, start, arc),
        when,
        related: PinEdge {
            pin: arc.related.clone(),
            edge: related_edge(arc),
        },
        output: arc.output.clone(),
        names: group.names.clone(),
    };
    match TransitionIdentity::of(cell, arc) {
        TransitionIdentity::Async(_) => Block::Async(transition),
        TransitionIdentity::Edge(_) => Block::Edge(transition),
        TransitionIdentity::Combinational(_) => Block::Combinational(transition),
    }
}

/// The block one hidden arc renders as: an input toggle that settles with no output following it, drawn
/// for its internal power. There is nothing to classify — the toggle is the whole of the event — so
/// there is one form and one arm.
fn hidden_block(
    cell: &AnalysedCell,
    group: &Group,
    start: &Start,
    h: &HiddenArc,
    when: Option<Condition>,
) -> Block {
    Block::Hidden(Toggle {
        columns: hidden_columns(cell, group, start, h),
        when,
        pin: h.pin.clone(),
        names: group.names.clone(),
    })
}

/// State one measured transition's block over every alias group whose netlist agrees on the columns it
/// carries. `when` selects the pass (see [`transition_block`]).
fn state_transition(blocks: &mut Blocks, cell: &AnalysedCell, arc: &Arc, when: Option<Condition>) {
    let start = cell.starts.at(&StartRow::of(cell, &arc.start));
    for group in &groups(cell, start.nodes()) {
        blocks.state(
            transition_block(cell, group, start, arc, when.clone()),
            arc.start.clone(),
        );
    }
}

/// State one hidden arc's block, as [`state_transition`] does a transition's.
fn state_hidden(blocks: &mut Blocks, cell: &AnalysedCell, h: &HiddenArc, when: Option<Condition>) {
    let start = cell.starts.at(&StartRow::of(cell, &h.start));
    for group in &groups(cell, start.nodes()) {
        blocks.state(
            hidden_block(cell, group, start, h, when.clone()),
            h.start.clone(),
        );
    }
}

/// The drive-strength aliases a block can name together, with the netlist nodes its internal columns
/// address.
///
/// A block addresses an internal node by ONE name, so it can only name aliases that agree on it. Where
/// `[cell.nodes]` maps a node per alias — the same held state sitting on a differently-spelled node in
/// each alias's netlist — the aliases that disagree cannot share a block carrying that node, and it fans
/// out into one per group, as `define_cell` fans out per template triple. A block carrying no internal
/// node, and every block of a cell that maps nothing, has one group holding every alias.
struct Group {
    /// The aliases of this group, in the cell's declared order.
    names: Vec<Symbol>,
    /// What this group's netlist calls each node the block was grouped on.
    nodes: HashMap<Symbol, Symbol>,
}

impl Group {
    /// What this group's netlist calls `node`. A block asks after the nodes it was grouped on, so the
    /// lookup cannot miss. Falling back to the spec's own name would hand Liberate a node its netlist does
    /// not have.
    fn listed(&self, node: &Symbol) -> Symbol {
        self.nodes
            .get(node)
            .cloned()
            .expect("a group resolves every node its block carries")
    }
}

/// The alias groups for a block carrying `nodes` beside the cell's pins — the exposed nodes its start
/// state needs and the victim nodes its own constraint probes — in first-appearance order.
fn groups(cell: &AnalysedCell, nodes: &[Symbol]) -> Vec<Group> {
    // The netlist names one drive strength's block addresses are what decides whether two of them can
    // share it.
    let mut by_nodes: IndexMap<Vec<Symbol>, Vec<Symbol>> = IndexMap::new();
    for alias in &cell.name {
        let listed = nodes.iter().map(|node| cell.nodes.of(alias, node));
        by_nodes
            .entry(listed.collect())
            .or_default()
            .push(alias.clone());
    }
    by_nodes
        .into_iter()
        .map(|(listed, names)| Group {
            names,
            nodes: nodes.iter().cloned().zip(listed).collect(),
        })
        .collect()
}

/// The pins every block of `c` switches: the pair a separation holds apart — the kind naming the related
/// half and the edge it makes — or, for a minimum pulse width, the constrained pin related to itself
/// ([`RacingPins::pulse`]).
///
/// A constraint's members all switch the same pins, what differs between them being the `-type`, so this
/// is read once per constraint and the members cannot be handed different pins.
fn switching_pins(c: &Constraint) -> RacingPins {
    let separation = |related: &PinEdge| RacingPins {
        related: related.clone(),
        pin: c.pin.clone(),
    };
    match &c.kind {
        ConstraintKind::SetupHold { clock } => separation(clock),
        ConstraintKind::NonSeq { other } => separation(other),
        ConstraintKind::MinPulseWidth => RacingPins::pulse(&c.pin),
    }
}

/// The blocks one constraint renders over one alias group, in emission order — how many its kind fans
/// out to, and which. The kind deciding the fan-out is the kind naming the related pin, and both are
/// read here in one match, so no member can be handed the pins of another kind.
///
/// A SEPARATION is a pair — the setup member and the hold member, which Liberate characterises as
/// separate arcs: `setup`/`hold` for a directed clock↔data constraint, `non_seq_setup`/`non_seq_hold`
/// for a symmetric (oscillation / mutual-exclusion) one. The two members state the same thing of the
/// same observation and differ in that word alone, so one body serves both.
///
/// A MINIMUM PULSE WIDTH is ONE block: the constrained pin's column carries the pulse's OPENING edge
/// alone, and Liberate searches for the width at which the probed nodes stop behaving. There is no pair
/// here — a pair's two members are the two sides of a separation between two pins, and a pulse has one
/// pin, which the block names on both `-related_pin` and `-pin`.
///
/// Liberate cannot infer how to prepare these non-standard state-holding cells, so every pin is listed
/// and the full `-vector` carries the switching pins as `R`/`F`, the other inputs at their held value,
/// and the outputs as `X`. Where the inputs do not settle the start state, `-ic` states the pre-toggle condition
/// of every column.
/// A general block stands for the constraint however it was reached and generalises solely by carrying
/// no condition; a conditioned one names the input context this observation was made in
/// ([`constraint_when`]).
fn constraint_blocks(
    cell: &AnalysedCell,
    group: &Group,
    start: &Start,
    c: &Constraint,
    when: Option<Condition>,
) -> Vec<Block> {
    let pins = switching_pins(c);
    let cols = ConstraintColumns::of(cell, group, start, c);
    let columns = constraint_columns(cell, &cols, start, &pins, c);
    let probe = cols.probe;
    match &c.kind {
        ConstraintKind::SetupHold { .. } => {
            let member = Separation {
                columns,
                when,
                pins,
                probe,
                names: group.names.clone(),
            };
            vec![Block::Setup(member.clone()), Block::Hold(member)]
        }
        ConstraintKind::NonSeq { .. } => {
            let member = Separation {
                columns,
                when,
                pins,
                probe,
                names: group.names.clone(),
            };
            vec![
                Block::NonSeqSetup(member.clone()),
                Block::NonSeqHold(member),
            ]
        }
        ConstraintKind::MinPulseWidth => vec![Block::MinPulseWidth(Pulse {
            columns,
            when,
            pin: pins.pin,
            probe,
            names: group.names.clone(),
        })],
    }
}

/// What an emitted constraint block states of the arc it renders: the constraint's kind, the pin it
/// constrains with the edge that pin makes, and the nodes it probes with the level each holds. The kind
/// is the whole of the classification: it decides which `-type`s the constraint fans out to and which
/// pin each of those blocks relates to, with the edge THAT pin makes ([`constraint_blocks`] and
/// [`switching_pins`] read both off it) — a separation's related half is the pin its kind names, and a
/// minimum pulse width relates the constrained pin to itself, which is the `pin` already here.
/// Everything else a block carries — the `-ic` levels of the nodes it does not probe, the `-vector`'s
/// held digits and the `-when` — names the OBSERVATION it was measured from, so one identity comes out
/// as one general block however many observations were made of it, and each of those observations
/// returns as its own conditioned block under `--when`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ConstraintIdentity {
    kind: ConstraintKind,
    pin: PinEdge,
    /// The victim nodes probed, each at the level it holds where the observation was made
    /// ([`Constraint::nodes`]). The levels are the condition the timing protects — a hold keeping a 0
    /// captured and a hold keeping a 1 captured are two conditions — so observations whose victims hold
    /// different levels are two identities, each with a general block of its own. The rest of the
    /// probed state stays out of the key: an observation differing from another only in nodes it does
    /// not probe or in inputs it does not switch is the same constraint reached along another walk.
    /// `Minterm` equality and hashing align variables by name, so the order the row stores them in
    /// decides nothing here.
    nodes: Minterm<Symbol>,
}

impl ConstraintIdentity {
    fn of(c: &Constraint) -> Self {
        ConstraintIdentity {
            kind: c.kind.clone(),
            pin: c.pin.clone(),
            nodes: c.nodes.clone(),
        }
    }
}

/// The tie-break among EQUALLY DOMINANT observations: the exploration index of the probed state, then
/// the (cause, outcome) cell it occupies ([`crate::logic::hazard::Hazard::ordinal`]).
///
/// What decides which observations supply a general block is containment between their victim
/// assignments ([`dominates`]); this settles the choice between the ones that come out equally
/// dominant. Neither component states a preference — `discovered` is a breadth-first exploration index,
/// not stable between runs, and the ordinal is a fixed numbering of the four ranks the six (cause,
/// outcome) cells collapse into, a toggle and a race sharing a rank at the same outcome — so this is no
/// quality judgement. Two observations of one probed state tie on the first component and differ only
/// in which of the four ranks they were read from; which of the equals supplies the general block
/// carries nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct ConstraintRank {
    discovered: usize,
    ordinal: u8,
}

impl ConstraintRank {
    fn of(c: &Constraint) -> Self {
        ConstraintRank {
            discovered: c.discovered,
            ordinal: c.ordinal,
        }
    }
}

/// Does `outer` speak for `inner` — is `inner` an observation of the same constraint whose victim
/// assignment `outer`'s strictly refines: `outer` probes every node `inner` probes, each at the same
/// level, and at least one node more?
///
/// The comparison is [`ConstraintIdentity`] minus its `nodes`: the kind, the constrained pin and the
/// edge that pin makes, compared field for field. What is left to order within such a group is the
/// victim assignments, by containment of the sets of states they denote. A victim row is a cube over the
/// nodes it fixes, and [`Minterm::is_subset_of`] aligns two rows by name, reading a node one row does not
/// define as a don't-care — so `outer ⊆ inner` holds exactly when `outer` fixes every node `inner` fixes,
/// at the same level, and the reverse failing is what makes `outer` fix at least one node more. Two
/// observations probing the same nodes at the same levels are one identity, settled by
/// [`ConstraintRank`]; two disagreeing on the level of a node both probe protect different conditions,
/// so neither speaks for the other.
///
/// One constraint decides different nodes from different states, and on a cell whose internals form a
/// chain those node sets nest — one set per depth the cascade was cut at, every one of them the same
/// constraint seen from further in. The **maximal** assignments under that order are the ones that supply
/// a general block, which stands for the constraint however it was reached: a block names the nodes it
/// probes in Liberate's `-probe` and initialises each through `-ic`, so a block probing a strict superset
/// at the same levels states everything the subset's does and more. Two assignments that nest neither way
/// ask different questions, so both are maximal and each supplies a general block of its own.
///
/// Being dominated is a DEMOTION, not a drop. The observation renders no general block and still renders
/// its own conditioned block under `--when`, characterised in the input context it was observed in — so
/// a conditioned block can carry a `-probe` narrower than any general block's.
fn dominates(outer: &Constraint, inner: &Constraint) -> bool {
    (&outer.kind, &outer.pin) == (&inner.kind, &inner.pin)
        && outer.nodes.is_subset_of(&inner.nodes)
        && !inner.nodes.is_subset_of(&outer.nodes)
}

/// Which of a cell's constraints supply the general blocks: each such identity's representative index
/// into the cell's constraints, mapped to the number of observations that identity carries — read
/// exactly as the delay arcs read [`generalised`]'s map.
///
/// An observation another one dominates — same kind and pin, victim assignment strictly refined by the
/// other's — supplies no general block ([`dominates`]) and is dropped before the fold; what is left goes
/// to [`representatives`] keyed by [`ConstraintIdentity`], so observations whose victims are the same
/// nodes at the same levels share one general block and any difference in a victim's level gives each
/// its own. Ranked by [`ConstraintRank`], each group's representative — the observation its general
/// block is rendered from — is its minimum rank. Every observation renders a conditioned block
/// regardless, so nothing here decides whether one is characterised, only how.
fn constraint_selection(constraints: &[Constraint]) -> HashMap<usize, usize> {
    representatives(
        constraints
            .iter()
            .enumerate()
            .filter(|(_, c)| !constraints.iter().any(|o| dominates(o, c))),
        |c| ConstraintIdentity::of(c),
        |c| ConstraintRank::of(c),
    )
}

/// State one constraint's blocks: its kind's fan-out, over every alias group whose netlist agrees on the
/// columns they carry. `when` selects the pass, as it does for the measured blocks.
fn state_constraint(
    blocks: &mut Blocks,
    cell: &AnalysedCell,
    c: &Constraint,
    when: Option<Condition>,
) {
    let start = cell.starts.at(&StartRow::constraint(cell, c));
    let nodes: Vec<Symbol> = start
        .nodes()
        .iter()
        .chain(c.victim_names())
        .cloned()
        .collect();
    for group in &groups(cell, &nodes) {
        for block in constraint_blocks(cell, group, start, c, when.clone()) {
            blocks.state(block, c.state.clone());
        }
    }
}

/// Every block one rest state states, in emission order.
///
/// The condition sets the cell's pins, so it is the whole block wherever the pins are all there is to set.
/// Where the state rests on an exposed node, which no condition can name, the block sets that node through
/// columns of its own.
///
/// The held form carries those nodes under the names a group's netlist holds them on, so it fans out per
/// alias group exactly as a measured block does; the bare form carries no column, so it is the one block
/// naming every alias.
fn leakage_blocks(cell: &AnalysedCell, l: &LeakageState) -> Vec<Block> {
    // Both forms rest under the same condition, so it is stated once and each form carries it where it
    // puts it. It is the whole of what the bare form states, so it is always written: a cell with no
    // input and no output fixes no literal, and the block then rests under the tautology `1`.
    let when = held_condition(cell, &l.inputs, &l.state)
        .unwrap_or_else(|| crate::logic::product(&[]).as_syntax());
    let nodes = cell.starts.at(&StartRow::of(cell, &l.state)).nodes();
    if nodes.is_empty() {
        return vec![Block::LeakageResting(Resting {
            when,
            names: cell.name.clone(),
        })];
    }
    groups(cell, nodes)
        .iter()
        .map(|group| {
            Block::LeakageHeld(Held {
                columns: leakage_columns(cell, group, nodes, l),
                when: when.clone(),
                names: group.names.clone(),
            })
        })
        .collect()
}

/// One exposed column of a block, under both the namings it needs: the node as the MODEL holds it, which
/// the levels are read under, and as the group's netlist spells it, which the `-pinlist` prints. They
/// travel as one value, so a column cannot be listed under one node and initialised from another.
struct ExposedColumn {
    model: Symbol,
    listed: Symbol,
}

/// The exposed columns of a block over `group`: the exposed `nodes` its start state needs, each under
/// both namings.
fn exposed_columns(group: &Group, nodes: &[Symbol]) -> Vec<ExposedColumn> {
    nodes
        .iter()
        .map(|node| ExposedColumn {
            model: node.clone(),
            listed: group.listed(node),
        })
        .collect()
}

/// The columns one constraint `define_arc` carries between its inputs and its outputs, beside the start
/// level of every victim node that earned one and the `-probe` naming every victim.
struct ConstraintColumns {
    /// The exposed nodes the start state needs, then one column per victim node that is no output — each
    /// under both namings.
    exposed: Vec<ExposedColumn>,
    /// The level a victim node that earned a column holds at the probed state, read as `-ic` renders
    /// that column. A node the row does not define earned no column of its own.
    probed: Minterm<Symbol>,
    /// The `-probe` line's nodes: every victim node of the constraint under the group's netlist names,
    /// the ones that earned a column of their own and the ones that did not alike.
    probe: Vec<Symbol>,
}

impl ConstraintColumns {
    /// The columns a block over `group` carries for the victim nodes of `c`: the exposed nodes its start
    /// state needs first, then one per victim node that has no column yet.
    ///
    /// The victim nodes are measured, so each needs a column: one `-probe` names them all, and the
    /// columns are what `-ic` initialises them through. A victim that is an output pin has its column
    /// already, and a second would misalign every column after it, so only the rest are added. None of
    /// them is among the exposed nodes the start names, which are chosen beside the victims.
    ///
    /// [`Constraint::victim_names`] states the victim order ONCE, and the three parts below are three
    /// reads of that one list: the `-probe` line, the columns the block mints, and the level each of
    /// those columns starts at. The level is looked up by name ([`Minterm::value_of`]) rather than
    /// walked alongside the row, so how `c.nodes` happens to store its header reaches none of them —
    /// a variable the row leaves undefined answers `None`, which is the don't-care level and needs no
    /// case of its own.
    fn of(cell: &AnalysedCell, group: &Group, start: &Start, c: &Constraint) -> Self {
        let mut exposed = exposed_columns(group, start.nodes());
        let mut levels: Vec<(Symbol, Option<bool>)> = Vec::new();
        let mut probe: Vec<Symbol> = Vec::new();
        for node in c.victim_names() {
            let column = ExposedColumn {
                model: node.clone(),
                listed: group.listed(node),
            };
            probe.push(column.listed.clone());
            if cell.outputs.iter().any(|o| o.name == *node) {
                continue;
            }
            levels.push((column.model.clone(), c.nodes.value_of(node)));
            exposed.push(column);
        }
        let probed = Minterm::labeled(&levels).expect(
            "a constraint's victims are the distinct nodes of one group, so each names one column",
        );
        Self {
            exposed,
            probed,
            probe,
        }
    }
}

/// The voltage a column starts at, as the cell's `logic_low`/`logic_high` expression for `level` — or
/// nothing at all where the block's inputs settle the state it starts from.
///
/// The ONE source of an `-ic` column: every column of a block comes through here under the block's one
/// `start`, so the line covers all of them or is absent.
fn start_voltage(cell: &AnalysedCell, start: &Start, level: bool) -> Option<IcColumn> {
    match start {
        Start::Settled => None,
        Start::Open { .. } => Some(IcColumn(cell.voltages.of(level).to_owned())),
    }
}

/// The columns one measured transition's block carries: the related input pin and the measured output as
/// `R`/`F`, the other inputs at their `1`/`0` value in the end state, and every exposed node and other
/// output as `X`. A `-vector` column is a stimulus Liberate holds the node to, so an exposed internal —
/// which the cell drives — is left unstated and starts from its `-ic` level.
///
/// The inputs' `-ic` levels are read where the WALK leaves them (its last step); the outputs' and
/// exposed nodes' at the levels measured at the arc's start state. No `define_arc` renders that walk, so
/// an internal node the inputs do not settle is established through its column alone, having no pin to drive
/// it through.
fn transition_columns(cell: &AnalysedCell, group: &Group, start: &Start, arc: &Arc) -> Vec<Column> {
    let held = arc
        .prevector
        .last()
        .expect("path_to seeds its chain with the probed node itself");
    columns(
        cell,
        &exposed_columns(group, start.nodes()),
        |pin| {
            let value = arc
                .end
                .value_of(pin)
                .expect("every input is assigned in the arc's end state");
            Column {
                name: pin.clone(),
                ic: start_voltage(
                    cell,
                    start,
                    held.value_of(pin)
                        .expect("every input has a held value in the arc's prevector"),
                ),
                value: if *pin == arc.related {
                    VectorValue::from(Edge::from_settled_level(value))
                } else {
                    VectorValue::from(value)
                },
            }
        },
        |node| Column {
            name: node.listed.clone(),
            ic: start_voltage(
                cell,
                start,
                arc.levels
                    .exposed_start
                    .value_of(&node.model)
                    .expect("the arc's levels define every exposed node"),
            ),
            value: VectorValue::Unstated,
        },
        |name| Column {
            name: name.clone(),
            ic: start_voltage(
                cell,
                start,
                arc.levels
                    .outputs
                    .value_of(name)
                    .expect("the arc's levels define every output"),
            ),
            value: if *name == arc.output.pin {
                VectorValue::from(arc.output.edge)
            } else {
                VectorValue::Unstated
            },
        },
    )
}

/// The columns one hidden arc's block carries: the toggled pin as its `R`/`F` edge, every other input at
/// its held `1`/`0` value in the end state, and every output pinned at its held `1`/`0` value (never `X`
/// — a hidden arc measures no output transition). An exposed node reads `X` for the same reason as in
/// [`transition_columns`], its start level reaching Liberate through `-ic` instead.
fn hidden_columns(cell: &AnalysedCell, group: &Group, start: &Start, h: &HiddenArc) -> Vec<Column> {
    let held = h
        .prevector
        .last()
        .expect("path_to seeds its chain with the probed node itself");
    columns(
        cell,
        &exposed_columns(group, start.nodes()),
        |pin| Column {
            name: pin.clone(),
            ic: start_voltage(
                cell,
                start,
                held.value_of(pin)
                    .expect("every input has a held value in the arc's prevector"),
            ),
            value: if *pin == h.pin.pin {
                VectorValue::from(h.pin.edge)
            } else {
                VectorValue::from(
                    h.end
                        .value_of(pin)
                        .expect("every input is assigned in the hidden arc's end state"),
                )
            },
        },
        |node| Column {
            name: node.listed.clone(),
            ic: start_voltage(
                cell,
                start,
                h.levels
                    .exposed_start
                    .value_of(&node.model)
                    .expect("the arc's levels define every exposed node"),
            ),
            value: VectorValue::Unstated,
        },
        |name| {
            let level = h
                .levels
                .outputs
                .value_of(name)
                .expect("hidden arc defines every output");
            Column {
                name: name.clone(),
                ic: start_voltage(cell, start, level),
                value: VectorValue::from(level),
            }
        },
    )
}

/// The columns one constraint `define_arc` carries: each switching pin as its `R`/`F` edge, every other
/// input at its held value in the pre-toggle state (the prevector's last step), and every output as `X`
/// (a constraint arc measures no output transition). An exposed node reads `X` alongside them: the block
/// constrains WHEN the switching edges may land — relative to each other for a pair, relative to one
/// another edge of the same pin for a pulse — and measures nothing the cell does in response, so the
/// same column that leaves the outputs unstated leaves the internals unstated too. Every column's start
/// level still reaches Liberate through `-ic`, a victim node's from the level it holds at the probed
/// state.
fn constraint_columns(
    cell: &AnalysedCell,
    cols: &ConstraintColumns,
    start: &Start,
    pins: &RacingPins,
    c: &Constraint,
) -> Vec<Column> {
    let held = c
        .prevector
        .last()
        .expect("path_to seeds its chain with the probed node itself");
    columns(
        cell,
        &cols.exposed,
        |pin| {
            let level = held
                .value_of(pin)
                .expect("every input has a held value in the constraint prevector");
            Column {
                name: pin.clone(),
                ic: start_voltage(cell, start, level),
                value: match pins.edge_of(pin.as_str()) {
                    Some(edge) => VectorValue::from(edge),
                    None => VectorValue::from(level),
                },
            }
        },
        |node| Column {
            name: node.listed.clone(),
            // A constraint's victim node earns its column from the block rather than from the cell's
            // exposures, so its level comes with it rather than from the sampled exposures.
            ic: start_voltage(
                cell,
                start,
                match cols.probed.value_of(&node.model) {
                    Some(level) => level,
                    None => c
                        .levels
                        .exposed_start
                        .value_of(&node.model)
                        .expect("the arc's levels define every exposed node"),
                },
            ),
            value: VectorValue::Unstated,
        },
        |name| Column {
            name: name.clone(),
            ic: start_voltage(
                cell,
                start,
                c.levels
                    .outputs
                    .value_of(name)
                    .expect("the arc's levels define every output"),
            ),
            value: VectorValue::Unstated,
        },
    )
}

/// The columns one rest state's held block carries: every column at the level the state holds it at. A
/// rest state is static — the block measures no transition — so no column is ever `X`, `R` or `F`; on a
/// cell whose state variable is its own output the output column is the only one separating the two hold
/// states.
fn leakage_columns(
    cell: &AnalysedCell,
    group: &Group,
    nodes: &[Symbol],
    l: &LeakageState,
) -> Vec<LevelColumn> {
    columns(
        cell,
        &exposed_columns(group, nodes),
        |pin| LevelColumn {
            name: pin.clone(),
            level: l
                .inputs
                .value_of(pin)
                .expect("every input is assigned in a leakage state"),
        },
        |node| LevelColumn {
            name: node.listed.clone(),
            level: l
                .levels
                .exposed
                .value_of(&node.model)
                .expect("every exposed node is defined at a fully-initialised leakage state"),
        },
        |name| LevelColumn {
            name: name.clone(),
            level: l
                .levels
                .outputs
                .value_of(name)
                .expect("every output is defined at a fully-initialised leakage state"),
        },
    )
}

/// The cell's pins: inputs then outputs. This is what `define_cell` declares the
/// cell by, so it names PINS only — an exposed internal node has no pin and never appears here.
pub(crate) fn pinlist(cell: &AnalysedCell) -> Vec<Symbol> {
    let mut pins = cell.inputs.clone();
    pins.extend(cell.outputs.iter().map(|o| o.name.clone()));
    pins
}

/// One column per input (cell.inputs order), then one per exposed column — the cell's exposed internal
/// nodes in declared order, and whatever the block adds behind them — then one per output (cell.outputs
/// order).
///
/// This walk IS the `-pinlist` order, and a block's whole column list comes through it once, so
/// `-pinlist`, `-ic` and `-vector` are three projections of one list rather than three renderers
/// happening to walk alike. What a column holds is the caller's — a [`Column`] for a measured block, a
/// [`LevelColumn`] for a rest state — and the walk is the same either way, which is what makes the
/// positions line up.
///
/// A constraint block's `-probe` names its victim nodes instead of listing a column apiece, so Liberate
/// resolves it by name; every node it names still holds exactly one column of this walk, which is the
/// column that node's `-ic` level reaches it through ([`ConstraintColumns::of`]).
///
/// An exposed node is listed under the name its netlist holds it on ([`ExposedColumn`]), which is what
/// Liberate has to be handed; the pins keep the cell's own names, which the netlist shares. Every other
/// artifact reads the spec's names throughout. A `-vector` cannot address a node with no column and an
/// `-ic` cannot initialise one, which is what an exposed internal needs a column FOR; it is still no pin
/// of the cell, so it stays out of [`pinlist`] and hence out of `define_cell`.
fn columns<C>(
    cell: &AnalysedCell,
    exposed: &[ExposedColumn],
    input: impl Fn(&Symbol) -> C,
    exposed_col: impl Fn(&ExposedColumn) -> C,
    output: impl Fn(&Symbol) -> C,
) -> Vec<C> {
    let mut cols = Vec::with_capacity(cell.inputs.len() + exposed.len() + cell.outputs.len());
    for pin in &cell.inputs {
        cols.push(input(pin));
    }
    for node in exposed {
        cols.push(exposed_col(node));
    }
    for pin in &cell.outputs {
        cols.push(output(&pin.name));
    }
    cols
}

/// The edge the arc's `related` clock pin makes, read from its value in the end state — the same
/// derivation the vector uses to render its `R`/`F`. `Rise` when the clock settles high, `Fall` when it
/// settles low. Together with the output and related pin it is the arc's identity in
/// [`crate::logic::edge::EdgeArcs::labels`], the per-arc label map the classifier sourced from these
/// same pipeline arcs.
fn related_edge(arc: &Arc) -> Edge {
    Edge::from_settled_level(
        arc.end
            .value_of(&arc.related)
            .expect("the arc's related clock pin is assigned in its end state"),
    )
}

/// The condition a row states: every variable it fixes, as a product of literals — a `1` yields `var`
/// and a `0` its negation, while a don't-care yields nothing, a variable a row leaves unstated being no
/// part of a condition. `None` where the row fixes nothing.
///
/// The literals are SORTED before the product is built: the expression's equality is structural over its
/// token stream, so sorting is what makes two conditions naming the same literals one condition — and
/// the block a firing renders is what tells two firings apart ([`Blocks::state`]).
fn condition(row: &Minterm<Symbol>) -> Option<Condition> {
    let mut lits: Vec<Literal> = row
        .vars()
        .iter()
        .zip(row.iter())
        .filter_map(|(var, val)| {
            val.map(|positive| Literal {
                var: var.clone(),
                positive,
            })
        })
        .collect();
    if lits.is_empty() {
        return None;
    }
    lits.sort_unstable();
    Some(crate::logic::product(&lits).as_syntax())
}

/// A transition arc's `-when` condition: the other inputs' fixed values in the end state. `None` when no
/// other input is fixed (the arc is unconditional).
fn when(end: &Minterm<Symbol>, exclude: &str) -> Option<Condition> {
    condition(&end.project_to(end.vars().iter().filter(|var| *var != exclude)))
}

/// The condition a block stated at `state` is conditioned on: the inputs it holds, and the outputs that
/// identify the state beside them, each at the level the state holds.
fn held_condition(
    cell: &AnalysedCell,
    held: &Minterm<Symbol>,
    state: &Minterm<Symbol>,
) -> Option<Condition> {
    condition(&state.project_to(held.vars().iter().chain(cell.identifying.beside(held))))
}

/// A hidden arc's `-when` condition, at the state it toggles from.
fn hidden_when(cell: &AnalysedCell, h: &HiddenArc) -> Option<Condition> {
    held_condition(cell, &h.held_inputs(&cell.inputs), &h.start)
}

/// The `-when` condition every block of one constraint carries, at the state it was observed at. One
/// condition per constraint, its members switching the same pins.
fn constraint_when(cell: &AnalysedCell, c: &Constraint) -> Option<Condition> {
    held_condition(cell, &c.held_inputs(&cell.inputs), &c.state)
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeSet, HashMap, HashSet};

    use super::*;
    use crate::emit::block::tests::Trailer;
    use crate::emit::block::Description;
    use crate::emit::tcl::tests::{AwkwardVoltage, AWKWARD_VOLTAGES};
    use crate::model::{
        analyse_both, analyse_one as analyse, parse_spec, AnalysedPair, ArcClasses,
    };

    /// A cell's deck as the text the sink writes: the cell is rendered, then its blocks written in
    /// turn.
    fn emit(cell: &AnalysedCell, opts: ArcsTclOptions) -> String {
        deck(&cell_arcs(cell, opts))
    }

    #[test]
    fn c_element_emits_well_formed_arcs() {
        let cell = analyse(
            r#"
[[cell]]
name = "C2"
inputs = ["A", "B"]
[cell.outputs]
Q = "A*B + Q*(A+B)"
"#,
        );
        let tcl = emit(&cell, ArcsTclOptions::default());
        eprintln!("{tcl}"); // visible with `cargo test -- --nocapture`

        assert!(tcl.contains("define_arc \\"));
        assert!(tcl.contains("-related_pin A"));
        assert!(tcl.contains("-related_pin B"));
        assert!(tcl.contains("-pin Q"));
        assert!(tcl.contains("-pinlist {A B Q}"));
        assert!(blocks(&tcl)
            .iter()
            .any(|b| Trailer::of(b).aliases == ["C2"]));
        // every transition block is balanced and combinational here
        assert_eq!(
            tcl.matches("-type combinational").count(),
            tcl.matches("-pin Q").count()
        );
        assert_eq!(
            tcl.matches("define_arc").count(),
            tcl.matches("-pin Q").count() + tcl.matches("-type hidden").count()
        );
        assert!(!tcl.contains("-type async"));
        // The default emits the general arcs only, so no ARC block carries a `-when` line — read off a
        // leakage-free render, since `define_leakage` is inherently `-when`-conditioned.
        let arcs_only = emit(&cell, NO_LEAKAGE);
        assert!(!arcs_only
            .lines()
            .any(|l| l.trim_start().starts_with("-when")));
    }

    #[test]
    fn and2_hidden_toggles_are_single_context() {
        // A stateless AND has no stored value, so each input toggle that holds `Y` fires from exactly one
        // context. Under `when = "hidden"` those single-context toggles are fully characterised by their
        // general block — the held output is already pinned in its `-vector` — so their conditioned copies
        // are suppressed and no hidden block carries a `-when`.
        let cell = analyse(
            r#"
[[cell]]
name = "AND2"
inputs = ["A", "B"]
when = "hidden"
[cell.outputs]
Y = "A*B"
"#,
        );
        let tcl = emit(&cell, NO_LEAKAGE);
        eprintln!("{tcl}");
        for frag in arc_texts(&tcl) {
            if !frag.contains("-type hidden") {
                continue;
            }
            // Hidden arcs never carry a related pin.
            assert!(!frag.contains("-related_pin"));
            // The toggled input is named by `-pin`.
            assert!(frag.contains("-pin A") || frag.contains("-pin B"));
            // Every output is pinned at its held value — never X.
            assert!(!frag.contains("X"));
            // Single-context toggle: only the general block, no conditioned copy.
            assert!(
                !has_when(frag),
                "single-context hidden toggle emits no -when: {frag}"
            );
        }
        // The A-falls-while-B=0 general block holds Y at 0 — the held output rides in the `-vector`,
        // which is why the conditioned `-when` would add nothing.
        assert!(arc_texts(&tcl).any(|frag| frag.contains("-type hidden")
            && frag.contains("-vector {F 0 0}")
            && frag.contains("-pin A")));
    }

    #[test]
    fn dlatch_hidden_when_carries_held_output() {
        // Transparent-high D-latch: a D toggle in hold (E=0) leaves Q unchanged, but the two stored-value
        // contexts differ in the held Q. Both must be emitted as hidden `-pin D` arcs and disambiguated by
        // the held Q literal folded into `-when` — which the hidden class's conditioned pass renders, so
        // the cell opts in with `when = "hidden"`.
        let cell = analyse(
            r#"
[[cell]]
name = "DLAT"
inputs = ["E", "D"]
when = "hidden"
[cell.outputs]
Q = "E*D + !E*Q"
"#,
        );
        let tcl = emit(&cell, NO_LEAKAGE);
        eprintln!("{tcl}");
        let d_hidden: Vec<&str> = arc_texts(&tcl)
            .filter(|frag| frag.contains("-type hidden") && frag.contains("-pin D"))
            .collect();
        // The `-when` of one context holds Q true (the literal `Q`) and another holds Q false (`Q'`). Only
        // an arc's own `-when` line counts (a leakage `-when` rides on its `define_leakage` line).
        let states = |frag: &str, literal: &str| {
            frag.lines()
                .find_map(|l| l.trim().strip_prefix("-when \""))
                .and_then(|l| l.split('"').next())
                .is_some_and(|condition| condition.split(" * ").any(|lit| lit == literal))
        };
        assert!(
            d_hidden.iter().any(|frag| states(frag, "Q")),
            "expected a D hidden arc whose -when holds Q true"
        );
        assert!(
            d_hidden.iter().any(|frag| states(frag, "Q'")),
            "expected a D hidden arc whose -when holds Q false"
        );
    }

    #[test]
    fn no_internal_option_suppresses_hidden() {
        let cell = analyse(
            r#"
[[cell]]
name = "AND2"
inputs = ["A", "B"]
[cell.outputs]
Y = "A*B"
"#,
        );
        let off = emit(
            &cell,
            ArcsTclOptions {
                emit_internal: false,
                ..Default::default()
            },
        );
        let on = emit(&cell, ArcsTclOptions::default());
        assert_eq!(off.matches("-type hidden").count(), 0);
        assert!(on.matches("-type hidden").count() >= 1);
    }

    /// ONE PER PIN EDGE: the general pass emits exactly one hidden block per distinct `(pin, edge)` —
    /// the toggle event — whatever the other inputs and held outputs were when it was measured.
    #[test]
    fn hidden_general_arcs_are_one_per_pin_edge() {
        let cell = analyse(
            r#"
[[cell]]
name = "AND2"
inputs = ["A", "B"]
[cell.outputs]
Y = "A*B"
"#,
        );
        let default = emit(&cell, NO_LEAKAGE);
        eprintln!("{default}");
        assert!(!default.lines().any(|l| l.trim_start().starts_with("-when")));
        let events: HashSet<HiddenIdentity> =
            cell.hidden_arcs.iter().map(HiddenIdentity::of).collect();
        assert!(!events.is_empty(), "AND2 emits hidden arcs");
        let hidden = blocks(&default)
            .iter()
            .filter(|b| b.contains("-type hidden"))
            .count();
        assert_eq!(
            hidden,
            events.len(),
            "one general hidden block per distinct (pin, edge)"
        );
    }

    #[test]
    fn when_flag_adds_the_when_clause() {
        let cell = analyse(
            r#"
[[cell]]
name = "C2"
inputs = ["A", "B"]
[cell.outputs]
Q = "A*B + Q*(A+B)"
"#,
        );
        // The same cell but for `when = true`, which selects every arc class's conditioned blocks.
        let selected = analyse(
            r#"
[[cell]]
name = "C2"
inputs = ["A", "B"]
when = true
[cell.outputs]
Q = "A*B + Q*(A+B)"
"#,
        );
        let arc_when = |tcl: &str| {
            tcl.lines()
                .filter(|l| l.trim_start().starts_with("-when"))
                .count()
        };
        let off = emit(&cell, NO_LEAKAGE);
        let on = emit(&selected, NO_LEAKAGE);
        assert_eq!(arc_when(&off), 0);
        assert!(arc_when(&on) >= 1);
    }

    /// NOTHING IS LOST: a 3-input majority gate fires each of its transitions from several side-input
    /// contexts, so the default output carries one block per transition — strictly fewer than the
    /// discovered firings — and selecting every class brings every one of those firings back, each with
    /// its own `-when`.
    #[test]
    fn when_restores_every_discovered_firing() {
        let cell = analyse(MAJ3);
        let selected = analyse(&when_variant(MAJ3, "true"));
        let default = emit(&cell, NO_LEAKAGE);
        let on = emit(&selected, NO_LEAKAGE);
        eprintln!("{default}");

        let transitions: HashSet<_> = cell
            .arcs
            .iter()
            .map(|a| TransitionIdentity::of(&cell, a))
            .collect();
        let events: HashSet<_> = cell.hidden_arcs.iter().map(HiddenIdentity::of).collect();
        let firings = cell.arcs.len() + cell.hidden_arcs.len();
        assert_eq!(
            blocks(&default).len(),
            transitions.len() + events.len(),
            "the default output is one block per transition and per hidden event"
        );
        assert!(
            blocks(&default).len() < firings,
            "premise: MAJ3 fires a transition from several contexts, so the general pass collapses \
             {firings} firings"
        );

        // Every discovered firing is emitted with its own condition once the class is selected.
        for a in &selected.arcs {
            let conditioned = transition_text(&selected, a, when(&a.end, &a.related));
            assert!(
                has_when(&conditioned) && on.contains(&conditioned),
                "a discovered firing is missing under `when`:\n{conditioned}"
            );
        }
    }

    // ---- General-arc contract: shortest prevector, class selectivity ----

    /// A two-output cell that exhibits a transition-arc collision: `Y = A` is a plain rise/fall, and `Z`
    /// is a C-element whose held value renders as `X` in `Y`'s vector. With `B = 1` both `Z = 0` and
    /// `Z = 1` are reachable settled states, so the `A`-rise → `Y`-rise arc is measured from both.
    /// The two firings share a transition key, a `-vector` and a `-when`, and differ only in `Z`'s
    /// start state — the `Z` column of their `-ic`, and their model arcs' prevectors.
    const TWO: &str = r#"
[[cell]]
name = "TWO"
inputs = ["A", "B"]
[cell.outputs]
Y = "A"
Z = "A*B + Z*(A+B)"
"#;

    /// A 3-input majority gate: stateless, so a transition's context is entirely the other two inputs'
    /// held levels, and each transition fires from several of them.
    const MAJ3: &str = r#"
[[cell]]
name = "MAJ3"
inputs = ["A", "B", "C"]
[cell.outputs]
Y = "A*B + B*C + A*C"
"#;

    /// An OR-AND 2-2: `A` rising drives `Y` rising from every side-input context that holds `B` low and
    /// the other OR term satisfied — `(C,D)` at `01`, `10` or `11`. Three discovered firings of ONE
    /// transition.
    const OA22: &str = r#"
[[cell]]
name = "OA22"
inputs = ["A", "B", "C", "D"]
[cell.outputs]
Y = "(A+B)*(C+D)"
"#;

    /// A 2-input AND: each output edge needs the other input held high, so every transition fires from
    /// exactly one context — a single conditioned firing apiece.
    const AND2: &str = r#"
[[cell]]
name = "AND2"
inputs = ["A", "B"]
[cell.outputs]
Y = "A*B"
"#;

    /// `src` with a `when = <value>` key spliced into its `[[cell]]` table — just before its FIRST
    /// `[cell.…]` sub-table, so a fixture declaring `[cell.internal]` gets the key in the cell table
    /// rather than as an internal function. `value` is the raw TOML: `true`, `"hidden"`, `"transition"`.
    fn when_variant(src: &str, value: &str) -> String {
        let at = src
            .find("\n[cell.")
            .expect("the fixture declares a [cell.…] sub-table");
        format!("{}\nwhen = {value}{}", &src[..at], &src[at..])
    }

    /// The cell as the single group it is when no node is mapped per alias: every alias named together,
    /// every one of `nodes` under its own name.
    fn one_group(cell: &AnalysedCell, nodes: &[Symbol]) -> Group {
        let mut g = groups(cell, nodes);
        assert_eq!(g.len(), 1, "fixture has one alias group");
        g.remove(0)
    }

    /// The one block `state` states, on a fixture with one alias group.
    fn one_block(state: impl FnOnce(&mut Blocks)) -> Block {
        let mut blocks = Blocks::new();
        state(&mut blocks);
        let mut stated = blocks.finish().blocks;
        assert_eq!(stated.len(), 1, "one record states one block");
        stated.remove(0)
    }

    /// One measured transition's own block as the whole cell writes it. `when` selects the pass, as it
    /// does for the emitter: `None` is the general block, a condition the one that names its context.
    fn transition_text(cell: &AnalysedCell, arc: &Arc, when: Option<Condition>) -> String {
        one_block(|blocks| state_transition(blocks, cell, arc, when)).to_string()
    }

    /// One hidden arc's own general block as the whole cell writes it.
    fn hidden_text(cell: &AnalysedCell, h: &HiddenArc) -> String {
        one_block(|blocks| state_hidden(blocks, cell, h, None)).to_string()
    }

    /// Whether the block is a `define_leakage` in either of its two forms.
    fn is_leakage(block: &Block) -> bool {
        matches!(block, Block::LeakageHeld(_) | Block::LeakageResting(_))
    }

    /// The deck a rendered cell writes, for the tests that read one both as blocks and as text.
    fn deck(rendered: &CellArcs) -> String {
        Deck(std::slice::from_ref(rendered)).to_string()
    }

    /// The `-vector` values of a measured transition's block, in `-pinlist` order.
    fn transition_vector(cell: &AnalysedCell, arc: &Arc) -> Vec<VectorValue> {
        let start = cell.starts.at(&StartRow::of(cell, &arc.start));
        transition_columns(cell, &one_group(cell, start.nodes()), start, arc)
            .iter()
            .map(|c| c.value)
            .collect()
    }

    /// Isolate the arc passes from `define_leakage`, which is inherently `-when`-conditioned.
    const NO_LEAKAGE: ArcsTclOptions = ArcsTclOptions {
        emit_internal: true,
        emit_leakage: false,
    };

    /// The text of each emitted `define_arc` block: what follows the `define_arc` word, truncated at its
    /// trailing blank line (the block separator) and trimmed. The deck interleaves `define_arc` and
    /// `define_leakage` blocks in no particular order, so the cut is what keeps a `define_leakage` block
    /// that happens to follow an arc out of that arc's text.
    fn arc_texts(tcl: &str) -> impl Iterator<Item = &str> {
        tcl.split("define_arc")
            .skip(1)
            .map(|b| match b.find("\n\n") {
                Some(off) => &b[..off],
                None => b,
            })
            .map(str::trim)
    }

    /// The emitted `define_arc` blocks ([`arc_texts`]), owned. Block identity is the whole text, so the
    /// same arc emitted twice — once as its transition's general representative, once carrying its
    /// `-when` — yields two blocks differing by that one line.
    fn blocks(tcl: &str) -> Vec<String> {
        arc_texts(tcl).map(String::from).collect()
    }

    /// Whether a block carries an ARC `-when` line. The line start is the discriminator: an arc's `-when`
    /// is its own indented line, whereas `define_leakage` — inherently `-when`-conditioned — rides its
    /// condition on the `define_leakage` line itself.
    fn has_when(block: &str) -> bool {
        block.lines().any(|l| l.trim_start().starts_with("-when"))
    }

    /// [`blocks`], each with its own `-when` line dropped — what maps a conditioned block onto the
    /// general block it otherwise duplicates.
    fn strip_when(tcl: &str) -> Vec<String> {
        blocks(tcl)
            .iter()
            .map(|b| {
                b.lines()
                    .filter(|l| !l.trim_start().starts_with("-when"))
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .collect()
    }

    /// The number of arcs [`conditioned_counts`] finds a conditioned block for, per class.
    #[derive(Debug, PartialEq, Eq)]
    struct ConditionedCounts {
        transition: usize,
        hidden: usize,
    }

    /// The number of arcs the conditioned pass renders a block for, per class: every arc except one the
    /// general pass already emitted in the identical form — its transition's representative, which
    /// renders no `-when` to tell the two blocks apart.
    fn conditioned_counts(cell: &AnalysedCell) -> ConditionedCounts {
        let general = generalised(
            &cell.arcs,
            |a| TransitionIdentity::of(cell, a),
            |a| a.prevector.len(),
        );
        let general_hidden =
            generalised(&cell.hidden_arcs, HiddenIdentity::of, |h| h.prevector.len());
        // Mirror the emitter's skip rule: a representative is redundant — its conditioned block is not
        // emitted — when its identity has a single firing or it renders no condition.
        let redundant = |map: &HashMap<usize, usize>, i: usize, no_when: bool| {
            map.get(&i).is_some_and(|&cases| cases == 1 || no_when)
        };
        ConditionedCounts {
            transition: cell
                .arcs
                .iter()
                .enumerate()
                .filter(|(i, a)| !redundant(&general, *i, when(&a.end, &a.related).is_none()))
                .count(),
            hidden: cell
                .hidden_arcs
                .iter()
                .enumerate()
                .filter(|(i, h)| !redundant(&general_hidden, *i, hidden_when(cell, h).is_none()))
                .count(),
        }
    }

    /// The A→Y arcs of `cell`, grouped by [`TransitionIdentity`] — the source the general pass groups, so a
    /// premise read from it fails loudly on a fixture where nothing collides.
    fn ay_groups(cell: &AnalysedCell) -> HashMap<TransitionIdentity, Vec<&Arc>> {
        let mut groups: HashMap<_, Vec<&Arc>> = HashMap::new();
        for a in cell
            .arcs
            .iter()
            .filter(|a| a.output.pin == "Y" && a.related == "A")
        {
            groups
                .entry(TransitionIdentity::of(cell, a))
                .or_default()
                .push(a);
        }
        groups
    }

    /// COLLISION: the general pass collapses a transition measured from several contexts to a single
    /// block, on the DEFAULT output — the pass is unconditional, so no opt-in is involved.
    #[test]
    fn general_collapses_a_collision_to_one_block() {
        // PREMISE: at least two A→Y arcs share a transition key.
        let cell = analyse(TWO);
        let groups = ay_groups(&cell);
        let (_, group) = groups
            .iter()
            .find(|(_, g)| g.len() >= 2)
            .expect("premise: two A→Y arcs must share a transition key");

        // Exactly one member of the group is emitted, verbatim as its own arc.
        let default = emit(&cell, NO_LEAKAGE);
        eprintln!("{default}");
        let survivors = group
            .iter()
            .filter(|a| default.contains(&transition_text(&cell, a, None)))
            .count();
        assert_eq!(survivors, 1, "the colliding A→Y arcs collapse to one block");
    }

    /// SHORTEST PREVECTOR: in the DEFAULT output, the one block a group of A→Y arcs sharing a
    /// transition key comes out as is rendered from a model arc whose prevector is the group's
    /// shortest. The minimum is read FROM `cell.arcs` (never hardcoded), so a length tie cannot
    /// make the assertion vacuous.
    #[test]
    fn general_keeps_the_shortest_prevector() {
        let cell = analyse(TWO);
        let groups = ay_groups(&cell);
        let (_, group) = groups
            .iter()
            .find(|(_, g)| g.len() >= 2)
            .expect("premise: a colliding A→Y group");
        let min_len = group
            .iter()
            .map(|a| a.prevector.len())
            .min()
            .expect("a non-empty group");

        // In the default output, the member whose block is emitted has a model prevector of exactly
        // `min_len` steps.
        let default = emit(&cell, NO_LEAKAGE);
        let survivor = group
            .iter()
            .find(|a| default.contains(&transition_text(&cell, a, None)))
            .expect("the surviving A→Y block");
        assert_eq!(
            survivor.prevector.len(),
            min_len,
            "the shortest-prevector member survives"
        );
    }

    /// CONTRACT: the general block count equals the number of DISTINCT transitions — fixture independent,
    /// and the primary pin on the hidden side where a hand-picked collision is not reliably
    /// constructible. Asserted on the DEFAULT output, where the general blocks are all there is.
    #[test]
    fn general_count_equals_distinct_transitions() {
        for src in [TWO, MAJ3] {
            let cell = analyse(src);
            let tcl = emit(&cell, NO_LEAKAGE);

            // Transition side: one block per distinct transition.
            let non_hidden = arc_texts(&tcl)
                .filter(|b| !b.contains("-type hidden"))
                .count();
            let transitions: HashSet<_> = cell
                .arcs
                .iter()
                .map(|a| TransitionIdentity::of(&cell, a))
                .collect();
            assert_eq!(
                non_hidden,
                transitions.len(),
                "transition block count equals distinct transitions"
            );

            // Hidden side: one block per distinct (pin, edge) toggle event.
            let hidden = tcl.matches("-type hidden").count();
            let events: HashSet<_> = cell.hidden_arcs.iter().map(HiddenIdentity::of).collect();
            assert_eq!(
                hidden,
                events.len(),
                "hidden block count equals distinct hidden events"
            );
        }
    }

    /// HELD-OUTPUT CONTEXTS COLLAPSE: a transparent-high D-latch holds Q at 0 or 1 across its two
    /// D-toggle contexts, but the toggle is ONE hidden event either way, so the general pass emits one
    /// `-pin D` block per edge. Selecting the class brings both contexts back, told apart by the held Q
    /// literal in their `-when` lines.
    #[test]
    fn hidden_general_arc_collapses_held_output_contexts() {
        const DLAT: &str = r#"
[[cell]]
name = "DLAT"
inputs = ["E", "D"]
[cell.outputs]
Q = "E*D + !E*Q"
"#;
        let cell = analyse(DLAT);
        // PREMISE: a D toggle is measured from several held-Q contexts, each of which renders a
        // condition.
        let mut contexts: HashMap<HiddenIdentity, usize> = HashMap::new();
        for h in cell.hidden_arcs.iter().filter(|h| h.pin.pin == "D") {
            assert!(
                hidden_when(&cell, h).is_some(),
                "premise: every D hidden arc renders a condition"
            );
            *contexts.entry(HiddenIdentity::of(h)).or_default() += 1;
        }
        assert!(
            contexts.values().any(|n| *n >= 2),
            "premise: a D toggle fires from several held-Q contexts"
        );

        let d_hidden = |tcl: &str| -> Vec<String> {
            blocks(tcl)
                .into_iter()
                .filter(|b| b.contains("-type hidden") && b.contains("-pin D \\"))
                .collect()
        };
        let default = emit(&cell, NO_LEAKAGE);
        eprintln!("{default}");
        assert_eq!(
            d_hidden(&default).len(),
            contexts.len(),
            "one general -pin D block per edge"
        );
        assert!(
            d_hidden(&default).iter().all(|b| !has_when(b)),
            "a general hidden block carries no -when"
        );

        // Under `when = "hidden"` every held-Q context returns as its own conditioned block. Pinlist
        // order is {E D Q}, so D's own vector field is the toggle's edge.
        let selected = emit(&analyse(&when_variant(DLAT, "\"hidden\"")), NO_LEAKAGE);
        let d_field = |b: &str| -> String {
            b.lines()
                .find(|l| l.contains("-vector"))
                .and_then(|l| l.split('{').nth(1))
                .and_then(|v| v.split_whitespace().nth(1))
                .expect("a hidden block renders a -vector")
                .to_string()
        };
        let when_line = |b: &str| -> String {
            b.lines()
                .find(|l| l.trim_start().starts_with("-when"))
                .expect("a conditioned block renders a -when")
                .trim()
                .to_string()
        };
        for (event, n) in &contexts {
            let rf = VectorValue::from(event.pin.edge).to_string();
            let conditioned: Vec<String> = d_hidden(&selected)
                .into_iter()
                .filter(|b| has_when(b) && d_field(b) == rf)
                .collect();
            assert_eq!(
                conditioned.len(),
                *n,
                "every held-Q context of a D {rf} toggle returns as its own conditioned block"
            );
            let whens: BTreeSet<String> = conditioned.iter().map(|b| when_line(b)).collect();
            assert_eq!(
                whens.len(),
                conditioned.len(),
                "each held-Q context carries a distinct -when line"
            );
        }
    }

    // ---- Generalisation invariants: one per transition, a measured representative, shortest prevector ----

    /// The fixtures the generalisation invariants are asserted over: an OR-AND with several side-input
    /// contexts per transition, a stateless majority gate, a two-output cell whose contexts differ in
    /// INTERNAL state, and a latch whose contexts differ in the held output.
    const GENERALISED_FIXTURES: [&str; 4] = [OA22, MAJ3, TWO, DLAT];

    /// A block's text with the `define_arc` keyword stripped — the form [`blocks`] yields, so a rendering
    /// produced by [`Block`]'s `Display` can be compared against an emitted block.
    fn body(rendered: &str) -> String {
        rendered.trim_start_matches("define_arc").trim().to_string()
    }

    /// Each transition block of `tcl` mapped back to the arc in `cell.arcs` whose OWN rendering it is. A
    /// block matching no discovered arc panics: the general pass may only promote a measured firing, and
    /// a synthesised stimulus would be one nothing characterises.
    fn general_transition_arcs<'a>(cell: &'a AnalysedCell, tcl: &str) -> Vec<&'a Arc> {
        blocks(tcl)
            .iter()
            .filter(|b| !b.contains("-type hidden"))
            .map(|b| {
                cell.arcs
                    .iter()
                    .find(|a| body(&transition_text(cell, a, None)) == *b)
                    .unwrap_or_else(|| {
                        panic!("a general block is no discovered arc's own rendering:\n{b}")
                    })
            })
            .collect()
    }

    /// [`general_transition_arcs`] for the hidden class.
    fn general_hidden_arcs<'a>(cell: &'a AnalysedCell, tcl: &str) -> Vec<&'a HiddenArc> {
        blocks(tcl)
            .iter()
            .filter(|b| b.contains("-type hidden"))
            .map(|b| {
                cell.hidden_arcs
                    .iter()
                    .find(|h| body(&hidden_text(cell, h)) == *b)
                    .unwrap_or_else(|| {
                        panic!("a general hidden block is no discovered arc's own rendering:\n{b}")
                    })
            })
            .collect()
    }

    /// ONE PER TRANSITION: on the DEFAULT output each of the cell's transitions emits exactly one general
    /// block, and every general block belongs to one of them — nothing lost, nothing duplicated. The
    /// hidden class carries the same invariant over its `(pin, edge)` toggle events.
    #[test]
    fn general_arcs_are_one_per_transition() {
        for src in GENERALISED_FIXTURES {
            let cell = analyse(src);
            let transitions: HashSet<_> = cell
                .arcs
                .iter()
                .map(|a| TransitionIdentity::of(&cell, a))
                .collect();
            let events: HashSet<_> = cell.hidden_arcs.iter().map(HiddenIdentity::of).collect();
            // PREMISE: the fixture fires some transition or toggle from several contexts, so there is
            // something to generalise over.
            assert!(
                transitions.len() + events.len() < cell.arcs.len() + cell.hidden_arcs.len(),
                "premise: {} fires from several contexts",
                cell.name.join(" ")
            );

            let tcl = emit(&cell, NO_LEAKAGE);
            let mut emitted: HashMap<_, usize> = HashMap::new();
            for a in general_transition_arcs(&cell, &tcl) {
                *emitted.entry(TransitionIdentity::of(&cell, a)).or_default() += 1;
            }
            assert!(
                emitted.values().all(|n| *n == 1),
                "no transition emits two general blocks"
            );
            assert_eq!(
                emitted.into_keys().collect::<HashSet<_>>(),
                transitions,
                "one general block per transition"
            );

            let mut emitted_h: HashMap<_, usize> = HashMap::new();
            for h in general_hidden_arcs(&cell, &tcl) {
                *emitted_h.entry(HiddenIdentity::of(h)).or_default() += 1;
            }
            assert!(
                emitted_h.values().all(|n| *n == 1),
                "no hidden event emits two general blocks"
            );
            assert_eq!(
                emitted_h.into_keys().collect::<HashSet<_>>(),
                events,
                "one general block per hidden toggle event"
            );
        }
    }

    /// REPRESENTATIVE IS A REAL FIRING: every block of the default output is the rendering of an
    /// arc the pipeline discovered, so the start state and stimulus it states were measured
    /// together — the general pass promotes a firing, it never synthesises one.
    #[test]
    fn general_arcs_are_measured_firings() {
        for src in GENERALISED_FIXTURES {
            let cell = analyse(src);
            assert!(
                !cell.arcs.is_empty() && !cell.hidden_arcs.is_empty(),
                "premise: {} discovers arcs of both classes",
                cell.name.join(" ")
            );
            let tcl = emit(&cell, NO_LEAKAGE);
            // Both lookups panic on a block that is no discovered arc's own rendering.
            let transition = general_transition_arcs(&cell, &tcl).len();
            let hidden = general_hidden_arcs(&cell, &tcl).len();
            assert_eq!(
                transition + hidden,
                blocks(&tcl).len(),
                "every default block is a general arc of one of the two classes"
            );
        }
    }

    /// SHORTEST PREVECTOR AT THE TRANSITION GRAIN: each emitted general block is rendered from a
    /// model arc whose prevector has the minimum length of its whole transition group — the minimum
    /// read FROM `cell.arcs`, over the larger groups the transition grain forms.
    #[test]
    fn general_arcs_keep_the_shortest_prevector_per_transition() {
        for src in GENERALISED_FIXTURES {
            let cell = analyse(src);
            let mut shortest: HashMap<_, usize> = HashMap::new();
            for a in &cell.arcs {
                let best = shortest
                    .entry(TransitionIdentity::of(&cell, a))
                    .or_insert(usize::MAX);
                *best = (*best).min(a.prevector.len());
            }
            let mut shortest_h: HashMap<_, usize> = HashMap::new();
            for h in &cell.hidden_arcs {
                let best = shortest_h
                    .entry(HiddenIdentity::of(h))
                    .or_insert(usize::MAX);
                *best = (*best).min(h.prevector.len());
            }
            // PREMISE: some group holds several firings, so its minimum is a real choice between them.
            assert!(
                shortest.len() + shortest_h.len() < cell.arcs.len() + cell.hidden_arcs.len(),
                "premise: {} fires from several contexts",
                cell.name.join(" ")
            );

            let tcl = emit(&cell, NO_LEAKAGE);
            for a in general_transition_arcs(&cell, &tcl) {
                assert_eq!(
                    a.prevector.len(),
                    shortest[&TransitionIdentity::of(&cell, a)],
                    "the representative carries its transition group's shortest prevector"
                );
            }
            for h in general_hidden_arcs(&cell, &tcl) {
                assert_eq!(
                    h.prevector.len(),
                    shortest_h[&HiddenIdentity::of(h)],
                    "the representative carries its toggle event's shortest prevector"
                );
            }
        }
    }

    /// OA22: `A` rising drives `Y` rising from three side-input contexts. That is ONE transition, so the
    /// default output carries ONE unconditioned `A`→`Y` rise block; selecting every class brings all
    /// three firings back, each with its own condition.
    #[test]
    fn oa22_collapses_side_input_contexts_to_one_general_arc() {
        let cell = analyse(OA22);
        let a_rise_y_rise = |c: &AnalysedCell| -> Vec<usize> {
            c.arcs
                .iter()
                .enumerate()
                .filter(|(_, a)| {
                    a.output.pin == "Y"
                        && a.related == "A"
                        && a.output.edge == Edge::Rise
                        && related_edge(a) == Edge::Rise
                })
                .map(|(i, _)| i)
                .collect()
        };
        // PREMISE: at least three arcs share the (Y rise, A rise) transition — `B` low with `(C,D)` at
        // `01`, `10` and `11`.
        let firings = a_rise_y_rise(&cell);
        assert!(
            firings.len() >= 3,
            "premise: A-rise→Y-rise fires from at least three side-input contexts, got {}",
            firings.len()
        );

        // Pinlist order is {A B C D Y}: A's vector field is index 0, Y's is index 4.
        let field = |b: &str, i: usize| -> String {
            b.lines()
                .find(|l| l.contains("-vector"))
                .and_then(|l| l.split('{').nth(1))
                .and_then(|v| v.split('}').next())
                .and_then(|v| v.split_whitespace().nth(i))
                .expect("a transition block renders a -vector")
                .to_string()
        };
        let default = emit(&cell, NO_LEAKAGE);
        eprintln!("{default}");
        let general: Vec<String> = blocks(&default)
            .into_iter()
            .filter(|b| {
                b.contains("-related_pin A \\")
                    && b.contains("-pin Y \\")
                    && field(b, 0) == "R"
                    && field(b, 4) == "R"
            })
            .collect();
        assert_eq!(general.len(), 1, "one general A-rise→Y-rise block");
        assert!(
            !has_when(&general[0]),
            "the general block carries no -when:\n{}",
            general[0]
        );

        // Under `when = true` every firing returns, each with its own distinct condition.
        let selected = analyse(&when_variant(OA22, "true"));
        let on = emit(&selected, NO_LEAKAGE);
        let mut whens: HashSet<Condition> = HashSet::new();
        for i in a_rise_y_rise(&selected) {
            let arc = &selected.arcs[i];
            let block = transition_text(&selected, arc, when(&arc.end, &arc.related));
            assert!(
                on.contains(&block),
                "a discovered A-rise→Y-rise firing is missing under `when`:\n{block}"
            );
            whens.insert(when(&arc.end, &arc.related).expect("each firing fixes the other inputs"));
        }
        assert_eq!(
            whens.len(),
            firings.len(),
            "each firing carries its own distinct -when"
        );
    }

    /// The group two firings collapse into for [`general_arc_collapses_internal_state_contexts`]: the
    /// transition and the rendered vector they must share to be redundant with one another.
    #[derive(Debug, Clone, PartialEq, Eq, Hash)]
    struct ContextKey {
        transition: TransitionIdentity,
        vector: Vec<VectorValue>,
    }

    /// GENERALISES OVER INTERNAL STATE: two `A`→`Y` firings of `TWO` agree on every input — the
    /// C-element `Z` renders as `X` in `Y`'s vector — and differ only in `Z`'s held state. They are one
    /// transition and collapse to one general block.
    #[test]
    fn general_arc_collapses_internal_state_contexts() {
        let cell = analyse(TWO);
        // PREMISE: two A→Y firings share a transition AND a rendered vector — every input agrees and `Z`
        // is `X` — and differ only in the internal state they were measured from.
        let mut contexts: HashMap<ContextKey, Vec<&Arc>> = HashMap::new();
        for a in cell
            .arcs
            .iter()
            .filter(|a| a.output.pin == "Y" && a.related == "A")
        {
            contexts
                .entry(ContextKey {
                    transition: TransitionIdentity::of(&cell, a),
                    vector: transition_vector(&cell, a),
                })
                .or_default()
                .push(a);
        }
        let (
            ContextKey {
                transition: key, ..
            },
            pair,
        ) = contexts
            .iter()
            .find(|(_, g)| g.len() >= 2)
            .expect("premise: two A→Y firings share a transition and a rendered vector");
        assert!(
            pair.windows(2).any(|w| w[0].start != w[1].start),
            "premise: the firings differ in the internal state they start from"
        );

        // The transition those two belong to emits ONE general block.
        let default = emit(&cell, NO_LEAKAGE);
        eprintln!("{default}");
        let emitted = ay_groups(&cell)[key]
            .iter()
            .filter(|a| default.contains(&transition_text(&cell, a, None)))
            .count();
        assert_eq!(
            emitted, 1,
            "the internal-state contexts collapse to one general block"
        );
    }

    /// ADDITIVE: selecting every class ADDS one conditioned block per conditioned arc on top of the
    /// general arcs — it removes nothing and rewrites nothing. The general layer is one block per
    /// transition and per hidden event, each added block carries a `-when`, and at least one emitted
    /// vector appears twice, the two blocks differing solely by that line.
    #[test]
    fn when_all_adds_conditioned_blocks_on_top_of_the_general_arcs() {
        let cell = analyse(&when_variant(TWO, "true"));
        let counts = conditioned_counts(&cell);
        assert!(
            counts.transition >= 1 && counts.hidden >= 1,
            "premise: TWO conditions arcs of both classes"
        );
        let transitions: HashSet<_> = cell
            .arcs
            .iter()
            .map(|a| TransitionIdentity::of(&cell, a))
            .collect();
        let events: HashSet<_> = cell.hidden_arcs.iter().map(HiddenIdentity::of).collect();
        let enabled = emit(&cell, NO_LEAKAGE);
        eprintln!("{enabled}");

        assert_eq!(
            blocks(&enabled).iter().filter(|b| has_when(b)).count(),
            counts.transition + counts.hidden,
            "one conditioned block per non-redundant arc"
        );
        assert_eq!(
            blocks(&enabled).iter().filter(|b| !has_when(b)).count(),
            transitions.len() + events.len(),
            "the general layer is one block per transition and per hidden event"
        );

        // Every arc that renders a condition is emitted with it, whether or not the general pass already
        // emitted the same arc unconditioned — UNLESS it is the sole conditioned firing of its
        // transition, which the general block alone already characterises, so its conditioned copy is
        // suppressed. A conditioned block is present exactly when it is not suppressed.
        let general = generalised(
            &cell.arcs,
            |a| TransitionIdentity::of(&cell, a),
            |a| a.prevector.len(),
        );
        for (i, a) in cell.arcs.iter().enumerate() {
            let conditioned = transition_text(&cell, a, when(&a.end, &a.related));
            if !has_when(&conditioned) {
                continue;
            }
            // A representative that stands for a single case has its conditioned copy suppressed.
            let suppressed = general.get(&i).is_some_and(|&cases| cases == 1);
            assert_eq!(
                enabled.contains(&conditioned),
                !suppressed,
                "a conditioned arc is emitted iff its transition has more than one case:\n{conditioned}"
            );
        }

        // At least one arc is emitted twice — once as its transition's general representative, once carrying its
        // condition — the two blocks differing only by the `-when` line.
        let stripped = strip_when(&enabled);
        let doubled = stripped
            .iter()
            .any(|s| stripped.iter().filter(|o| *o == s).count() >= 2);
        assert!(
            doubled,
            "an arc appears both as a general arc and with its -when"
        );
    }

    /// SELECTIVITY: `--when=transition` adds the transition class's conditioned blocks and leaves the
    /// hidden class at its general arcs, and its mirror `--when=hidden` leaves the transition class at
    /// its general arcs.
    #[test]
    fn when_one_class_adds_only_that_class() {
        let mut cell = analyse(TWO);
        let counts = conditioned_counts(&cell);
        assert!(
            counts.transition >= 1 && counts.hidden >= 1,
            "premise: TWO conditions arcs of both classes"
        );
        let transitions: HashSet<_> = cell
            .arcs
            .iter()
            .map(|a| TransitionIdentity::of(&cell, a))
            .collect();
        let events: HashSet<_> = cell.hidden_arcs.iter().map(HiddenIdentity::of).collect();

        let non_hidden = |tcl: &str| {
            blocks(tcl)
                .iter()
                .filter(|b| !b.contains("-type hidden"))
                .count()
        };
        let hidden = |tcl: &str| {
            blocks(tcl)
                .iter()
                .filter(|b| b.contains("-type hidden"))
                .count()
        };
        let non_hidden_when = |tcl: &str| {
            blocks(tcl)
                .iter()
                .filter(|b| !b.contains("-type hidden") && has_when(b))
                .count()
        };
        let hidden_when = |tcl: &str| {
            blocks(tcl)
                .iter()
                .filter(|b| b.contains("-type hidden") && has_when(b))
                .count()
        };

        let default = emit(&cell, NO_LEAKAGE);
        assert_eq!(non_hidden_when(&default), 0);
        assert_eq!(hidden_when(&default), 0);

        // --when=transition: the transition class gains its conditioned blocks; the hidden class is untouched.
        cell.when = [ArcClass::Transition].into_iter().collect();
        let t_on = emit(&cell, NO_LEAKAGE);
        assert_eq!(
            non_hidden(&t_on),
            transitions.len() + counts.transition,
            "one added transition block per conditioned transition arc"
        );
        assert_eq!(non_hidden_when(&t_on), counts.transition);
        assert_eq!(
            hidden(&t_on),
            events.len(),
            "the hidden class stays at its general blocks — one per hidden event"
        );
        assert_eq!(hidden_when(&t_on), 0, "no hidden -when is added");

        // Mirror --when=hidden: the transition class is untouched.
        cell.when = [ArcClass::Hidden].into_iter().collect();
        let h_on = emit(&cell, NO_LEAKAGE);
        assert_eq!(
            hidden(&h_on),
            events.len() + counts.hidden,
            "one added hidden block per conditioned hidden arc"
        );
        assert_eq!(hidden_when(&h_on), counts.hidden);
        assert_eq!(
            non_hidden(&h_on),
            transitions.len(),
            "the transition class stays at its general blocks — one per transition"
        );
        assert_eq!(non_hidden_when(&h_on), 0, "no transition -when is added");
    }

    /// A transition that fires from a single context is fully characterised by its general block, so
    /// selecting the transition class adds no conditioned copy for it — the general block already stands
    /// for that one context, and the `-when` would tell Liberate nothing more.
    #[test]
    fn single_context_transition_suppresses_its_conditioned_copy() {
        let cell = analyse(&when_variant(AND2, "\"transition\""));
        // premise: every AND2 transition fires from exactly one context.
        let mut firings: HashMap<TransitionIdentity, usize> = HashMap::new();
        for a in &cell.arcs {
            *firings.entry(TransitionIdentity::of(&cell, a)).or_default() += 1;
        }
        assert!(
            !firings.is_empty() && firings.values().all(|&n| n == 1),
            "premise: AND2's transitions each fire from a single context"
        );

        let enabled = emit(&cell, NO_LEAKAGE);
        eprintln!("{enabled}");
        let transition_when = blocks(&enabled)
            .iter()
            .filter(|b| !b.contains("-type hidden") && has_when(b))
            .count();
        assert_eq!(
            transition_when, 0,
            "no conditioned transition block is emitted for a single-context transition"
        );
        assert_eq!(
            blocks(&enabled)
                .iter()
                .filter(|b| !b.contains("-type hidden"))
                .count(),
            firings.len(),
            "the transition class stays at exactly its general blocks — one per transition"
        );
    }

    /// `--no-internal` outranks the class selection: with the hidden class selected but internal-power
    /// arcs suppressed, neither the general nor the conditioned hidden pass emits anything.
    #[test]
    fn no_internal_suppresses_hidden_blocks_under_when() {
        let cell = analyse(&when_variant(TWO, "true"));
        let tcl = emit(
            &cell,
            ArcsTclOptions {
                emit_internal: false,
                emit_leakage: false,
            },
        );
        assert_eq!(tcl.matches("-type hidden").count(), 0);
        assert!(
            !blocks(&tcl).is_empty(),
            "the transition blocks are still emitted"
        );
    }

    /// SINGLE INPUT: an arc whose related pin is the cell's only input renders NO condition
    /// (`when` is `None`), so where it is also the general pass's representative the conditioned
    /// pass skips it — the block it would add is the one already emitted. Every INV arc is its own
    /// transition's representative, so selecting every class conditions nothing.
    #[test]
    fn when_skips_a_conditionless_general_representative() {
        const INV: &str = r#"
[[cell]]
name = "INV"
inputs = ["A"]
[cell.outputs]
Y = "!A"
"#;
        let cell = analyse(&when_variant(INV, "true"));
        let counts = conditioned_counts(&cell);
        assert_eq!(
            counts,
            ConditionedCounts {
                transition: 0,
                hidden: 0
            },
            "premise: no INV arc renders a condition"
        );
        // PREMISE: nothing collides, so every arc IS its transition's representative — the case the skip
        // is for. A colliding fixture would exercise the other branch instead.
        let keys: HashSet<_> = cell
            .arcs
            .iter()
            .map(|a| TransitionIdentity::of(&cell, a))
            .collect();
        assert_eq!(
            keys.len(),
            cell.arcs.len(),
            "premise: no INV arc shares a transition with another"
        );
        let enabled = emit(&cell, NO_LEAKAGE);
        eprintln!("{enabled}");
        let emitted = blocks(&enabled);
        assert!(!emitted.is_empty(), "INV emits arcs");
        let unique: BTreeSet<&String> = emitted.iter().collect();
        assert_eq!(unique.len(), emitted.len(), "no block is emitted twice");
        assert!(
            emitted.iter().all(|b| !has_when(b)),
            "no INV arc renders a condition, so nothing is conditioned"
        );
        let events: HashSet<_> = cell.hidden_arcs.iter().map(HiddenIdentity::of).collect();
        assert_eq!(
            emitted.len(),
            keys.len() + events.len(),
            "the general pass alone states the deck"
        );
    }

    #[test]
    fn dff_constraint_arcs_gated_and_setup_hold_under_declared_clock() {
        // Constraint generation is gated on the per-cell opt-in, so gating is exercised by two cells
        // rather than an emit-time toggle. Off: no `constraint_arcs`, so none are generated or emitted.
        let off_cell = analyse(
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
        let off = emit(&off_cell, ArcsTclOptions::default());
        assert!(!off.contains("-type setup"));
        assert!(!off.contains("-type hold"));

        // On: the same DFF with `constraint_arcs = true` generates separate setup and hold blocks of D
        // w.r.t. CLK. With CLK declared a clock the CLK/D constraint is a setup/hold, so no non_seq is
        // produced for the pair.
        let on_cell = analyse(
            r#"
[[cell]]
name = "DFF"
inputs = ["CLK", "D"]
clock = ["CLK"]
constraint_arcs = true
[cell.internal]
M = "!CLK*D + CLK*M"
[cell.outputs]
Q = "CLK*M + !CLK*Q"
"#,
        );
        let on = emit(&on_cell, ArcsTclOptions::default());
        eprintln!("{on}");
        assert!(on.contains("-type setup \\"));
        assert!(on.contains("-type hold \\"));
        assert!(on.contains("-related_pin CLK"));
        assert!(on.contains("-pin D"));
        assert!(!on.contains("non_seq"));
    }

    /// A rising-edge DFF opting into constraint arcs: one state-holding cell emitting all three block
    /// kinds — transition, hidden and constraint — so one pass over its blocks covers every `-ic`
    /// emission site.
    const IC_DFF: &str = r#"
[[cell]]
name = "DFF"
inputs = ["CLK", "D"]
clock = ["CLK"]
constraint_arcs = true
[cell.internal]
M = "!CLK*D + CLK*M"
[cell.outputs]
Q = "CLK*M + !CLK*Q"
"#;

    /// The columns on a block's `-ic` line, or `None` when the block renders no `-ic`. The word between
    /// the line's double quotes is split the way Liberate reads it — by the Tcl list rules, so
    /// whitespace inside a brace group belongs to its element rather than separating two — and each
    /// column comes back as the text emitted for it, braces and all. The double quoting is asserted
    /// here: bracing the word instead would stop Tcl substituting a `$VDD`-style expression.
    fn ic_values(block: &str) -> Option<Vec<&str>> {
        let line = block.lines().find(|l| l.trim_start().starts_with("-ic "))?;
        let open = line.find('"').expect("-ic values are double-quoted");
        let close = line.rfind('"').expect("-ic renders a closing quote");
        assert!(open < close, "-ic renders a pair of quotes: {line}");
        let word = &line[open + 1..close];
        let mut columns = Vec::new();
        let mut depth = 0usize;
        let mut start = None;
        for (i, c) in word.char_indices() {
            match c {
                '{' => depth += 1,
                '}' => depth = depth.saturating_sub(1),
                _ if c.is_whitespace() && depth == 0 => {
                    if let Some(s) = start.take() {
                        columns.push(&word[s..i]);
                    }
                    continue;
                }
                _ => {}
            }
            start.get_or_insert(i);
        }
        if let Some(s) = start {
            columns.push(&word[s..]);
        }
        Some(columns)
    }

    /// The pins on a block's `-pinlist` line, in column order.
    fn pinlist_of(block: &str) -> Vec<&str> {
        braced(block, "-pinlist")
            .expect("every block renders a -pinlist")
            .split_whitespace()
            .collect()
    }

    /// The text between the braces on the block's `-<tag>` line.
    fn braced<'a>(block: &'a str, tag: &str) -> Option<&'a str> {
        let line = block
            .lines()
            .find(|l| l.trim_start().starts_with(&format!("{tag} ")))?;
        let open = line.find('{')?;
        let close = line.rfind('}')?;
        Some(&line[open + 1..close])
    }

    /// A master latch on one clock and a slave on another, the master exposed, with every arc class
    /// conditioned. The master holds while its clock is high, so each kind of block has firings starting
    /// there, which set the master through a column of its own.
    const MCDFF_EXPOSED: &str = r#"
[[cell]]
name = "MCDFFM"
inputs = ["CLKA", "CLKB", "D"]
clock = ["CLKA", "CLKB"]
constraint_arcs = true
expose = ["M"]
when = true
[cell.internal]
M = "!CLKA*D + CLKA*M"
[cell.outputs]
Q = "CLKB*M + !CLKB*Q"
"#;

    #[test]
    fn an_ic_is_aligned_with_the_pinlist() {
        // A block stating its start condition gives one voltage per `-pinlist` entry, in the same column
        // order. The input columns are read back against the `-vector` — a held column's level outright, a
        // switching one's the level its edge starts from — which is what pins the alignment rather than
        // merely the count.
        let cell = analyse(MCDFF_EXPOSED);
        let tcl = emit(&cell, ArcsTclOptions::default());
        eprintln!("{tcl}");
        let voltage = |level: bool| cell.voltages.of(level);
        let (mut transitions, mut hidden, mut constraints) = (0, 0, 0);
        for block in blocks(&tcl) {
            let pins = pinlist_of(&block);
            let Some(ic) = ic_values(&block) else {
                continue;
            };
            assert_eq!(ic.len(), pins.len(), "one -ic entry per pin:\n{block}");
            // Each input's `-ic` is the level it STARTS the vector at, which the vector itself states:
            // a held input shows that level outright, and a switching one shows the edge it makes, so
            // it starts at the level the edge leaves.
            let vector = vector_values(&block);
            for (i, _) in cell.inputs.iter().enumerate() {
                let starts_high = match vector[i] {
                    "1" => true,
                    "0" => false,
                    "R" => false,
                    "F" => true,
                    other => panic!("an input column is a level or an edge, got {other}:\n{block}"),
                };
                assert_eq!(
                    ic[i],
                    voltage(starts_high),
                    "{} starts where its vector column begins:\n{block}",
                    pins[i]
                );
            }
            for entry in &ic[cell.inputs.len()..] {
                assert!(
                    [voltage(false), voltage(true)].contains(entry),
                    "an output starts at a logic voltage:\n{block}"
                );
            }
            if block.contains("-type hidden") {
                hidden += 1;
            } else if block.contains("-type setup") || block.contains("-type hold") {
                constraints += 1;
            } else {
                transitions += 1;
            }
        }
        assert!(
            transitions > 0 && hidden > 0 && constraints > 0,
            "the fixture covers all three block kinds, got {transitions}/{hidden}/{constraints}"
        );
    }

    #[test]
    fn combinational_cell_emits_no_ic() {
        // A cell with no state loses nothing to the prepark deck, so no block states a start condition.
        for src in [
            AND2,
            r#"
[[cell]]
name = "INV"
inputs = ["A"]
[cell.outputs]
Y = "!A"
"#,
        ] {
            let cell = analyse(src);
            let tcl = emit(&cell, ArcsTclOptions::default());
            assert!(
                !tcl.contains("-ic"),
                "combinational cell emitted -ic:\n{tcl}"
            );
        }
    }

    #[test]
    fn every_arc_of_a_flop_states_a_start_condition() {
        // A flop holds a value at either level of its clock: Q while the clock is low, and the master, which
        // Q follows, while it is high. No input settles either, so every arc sets the state it starts from.
        // The master is not exposed, so a rest state's condition names all there is to set.
        let cell = analyse(&IC_DFF.replace("constraint_arcs", "when = true\nconstraint_arcs"));
        let rendered = cell_arcs(&cell, ArcsTclOptions::default());
        let (mut arcs, mut leakage) = (0, 0);
        for block in &rendered.blocks {
            if let Some(m) = measured(block) {
                assert!(m.columns.iter().all(|c| c.ic.is_some()), "{block}");
                arcs += 1;
            } else {
                assert!(matches!(block, Block::LeakageResting(_)), "{block}");
                leakage += 1;
            }
        }
        assert!(arcs > 0 && leakage > 0, "{arcs} {leakage}");
    }

    #[test]
    fn a_held_c_element_is_set_through_its_internal_node_where_one_is_exposed() {
        // Where the inputs differ a C-element holds, so an arc starting there carries an `-ic`. With QN
        // exposed the arc and the rest state both set QN, which drives Q. With nothing exposed Q is the
        // state: the arc's `-ic` sets it, and so does the condition of the rest state.
        let exposed = C2_EXPOSED.replace("constraint_arcs", "when = true\nconstraint_arcs");
        let plain = exposed.replace("expose = [\"QN\"]\n", "");
        assert_ne!(exposed, plain);
        for (src, held) in [
            (exposed, vec!["A", "B", "QN", "Q"]),
            (plain, vec!["A", "B", "Q"]),
        ] {
            let cell = analyse(&src);
            let view = cell.arc_view();
            let holds = |state: &Minterm<Symbol>| state.value_of("A") != state.value_of("B");
            let transitions = view.arcs.iter();
            let transitions = transitions.map(|arc| (&arc.start, transition_text(view, arc, None)));
            let hidden = view.hidden_arcs.iter();
            let hidden = hidden.map(|h| (&h.start, hidden_text(view, h)));
            let mut arcs = HashSet::new();
            for (start, block) in transitions.chain(hidden) {
                let holds = holds(start);
                assert_eq!(ic_values(&block).is_some(), holds, "{block}");
                let pins = if holds { &held[..] } else { &["A", "B", "Q"] };
                assert_eq!(pinlist_of(&block), pins, "{block}");
                arcs.insert(holds);
            }
            assert_eq!(
                arcs.len(),
                2,
                "arcs start where the cell holds and where it does not"
            );
            for l in &view.leakage {
                let [block] = leakage_blocks(view, l).try_into().expect("one alias group");
                match &block {
                    Block::LeakageHeld(h) => {
                        assert!(holds(&l.state), "{block}");
                        let names: Vec<&str> = h.columns.iter().map(|c| c.name.as_str()).collect();
                        assert_eq!(names, held, "{block}");
                        assert!(names.contains(&"QN"), "{block}");
                    }
                    _ => assert!(!holds(&l.state) || !held.contains(&"QN"), "{block}"),
                }
            }
        }
    }

    #[test]
    fn a_master_is_listed_where_it_holds_and_nowhere_else() {
        // The master follows D while CLKA is low and holds while it is high. Q follows it or holds beside
        // it, and settles it in neither case. A constraint probing the master lists it wherever it starts,
        // so the constraints are left aside here.
        let cell = analyse(MCDFF_EXPOSED);
        let view = cell.arc_view();
        let mut listed = HashSet::new();
        let mut check = |state: &Minterm<Symbol>, block: String| {
            let level = |pin: &str| state.value_of(pin).expect("a start state fixes every pin");
            let open = level("CLKA");
            assert_eq!(block.contains("{CLKA CLKB D M Q}"), open, "{block}");
            listed.insert(open);
        };
        for arc in &view.arcs {
            check(&arc.start, transition_text(view, arc, None));
        }
        for h in &view.hidden_arcs {
            check(&h.start, hidden_text(view, h));
        }
        for l in &view.leakage {
            let [block] = leakage_blocks(view, l).try_into().expect("one alias group");
            check(&l.state, Block::to_string(&block));
        }
        assert_eq!(listed.len(), 2, "the fixture covers both verdicts");
    }

    #[test]
    fn no_block_conflates_states_a_pin_or_an_exposed_node_tells_apart() {
        // What a block leaves out follows from what it states, so two firings rendering one block start
        // from states that agree on every pin and every exposed node.
        let hidden_latches = MCDFF_EXPOSED.replace("expose = [\"M\"]\n", "");
        let mut conflated = 0;
        for src in [
            MCDFF_EXPOSED,
            &hidden_latches,
            C2_EXPOSED,
            DFF_EXPOSED_MASTER,
        ] {
            let cell = analyse(src);
            let view = cell.arc_view();
            for c in cell_arcs(&cell, ArcsTclOptions::default()).conflations {
                let outputs = view.outputs.iter().map(|o| &o.name);
                let reached: Vec<&Symbol> = view
                    .inputs
                    .iter()
                    .chain(outputs)
                    .chain(&view.exposed)
                    .collect();
                let levels: HashSet<Minterm<Symbol>> = c
                    .states
                    .iter()
                    .map(|s| s.project_to(reached.iter().copied()))
                    .collect();
                assert_eq!(levels.len(), 1, "{c:?}");
                conflated += 1;
            }
        }
        assert!(conflated > 0, "the unexposed master conflates its states");
    }

    #[test]
    fn logic_voltage_overrides_reach_the_ic_text() {
        // The level expressions are written into `-ic` verbatim — they are Tcl value fragments, so a
        // variable reference reaches Liberate as one.
        let cell = analyse(&IC_DFF.replace(
            "constraint_arcs = true",
            "constraint_arcs = true\nlogic_low = \"GND\"\nlogic_high = \"$VDDH\"",
        ));
        let tcl = emit(&cell, ArcsTclOptions::default());
        eprintln!("{tcl}");
        let mut entries: BTreeSet<String> = BTreeSet::new();
        for block in blocks(&tcl) {
            let ic = ic_values(&block).unwrap_or_default();
            entries.extend(ic.into_iter().map(str::to_owned));
        }
        assert_eq!(
            entries,
            BTreeSet::from(["GND".to_owned(), "$VDDH".to_owned()])
        );
    }

    #[test]
    fn a_double_quote_in_a_logic_voltage_is_escaped() {
        // A quote would close the `-ic` word wherever it sat, so it goes out escaped — inside the wrap
        // where the expression's own text goes, and inside a group the spec braced itself.
        assert_eq!(IcColumn("a\"b".into()).to_string(), "{a\\\"b}");
        assert_eq!(IcColumn("{a\"b}".into()).to_string(), "{a\\\"b}");
        let cell = analyse(&IC_DFF.replace(
            "constraint_arcs = true",
            "constraint_arcs = true\nlogic_high = \"a\\\"b\"",
        ));
        let tcl = emit(&cell, ArcsTclOptions::default());
        eprintln!("{tcl}");
        let lines: Vec<&str> = tcl
            .lines()
            .map(str::trim)
            .filter(|l| l.starts_with("-ic "))
            .collect();
        assert!(!lines.is_empty(), "the flop's constraints carry an -ic");
        for line in lines {
            assert_eq!(
                line.matches('"').count() - line.matches("\\\"").count(),
                2,
                "the escaped quotes leave the word its own pair:\n{line}"
            );
        }
    }

    /// Run `script` through `tclsh`, or `None` where the interpreter is not installed.
    fn tclsh(script: &str) -> Option<std::process::Output> {
        let mut child = match std::process::Command::new("tclsh")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
        {
            Ok(child) => child,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
            Err(e) => panic!("spawn tclsh: {e}"),
        };
        use std::io::Write;
        child
            .stdin
            .as_mut()
            .expect("piped stdin")
            .write_all(script.as_bytes())
            .expect("feed tclsh its script");
        Some(child.wait_with_output().expect("tclsh runs to completion"))
    }

    #[test]
    fn tclsh_reads_an_awkward_logic_voltage_as_one_column_per_pin() {
        // The emitter's own output, read the way Liberate reads it: Tcl parses the `define_arc` command
        // — substituting the word, which is where an unescaped quote or backslash ends the line early —
        // and the stub then splits the `-ic` argument by the list rules that decide the columns. Both
        // logic levels carry the awkward expression, so every column is one of the cases under test.
        // The run is skipped where `tclsh` is not installed, `an_awkward_logic_voltage_is_escaped_into_
        // one_element` pinning the emitted text there.
        //
        // The verdict is read off the interpreter's own output rather than its exit status: a script fed
        // through stdin leaves tclsh exiting zero whether or not a command in it failed. Anything on
        // stderr is a Tcl complaint, and the closing `end` marker is what says the whole script ran.
        for AwkwardVoltage { value, .. } in AWKWARD_VOLTAGES {
            let cell = analyse(&IC_DFF.replace(
                "constraint_arcs = true",
                &format!("constraint_arcs = true\nlogic_low = {value:?}\nlogic_high = {value:?}"),
            ));
            let script = format!(
                "set VDD 1.08\n\
                 set V 0.5\n\
                 proc define_arc args {{\n\
                 \x20   if {{[lsearch -exact $args -ic] < 0}} return\n\
                 \x20   set ic [lindex $args [expr {{[lsearch -exact $args -ic] + 1}}]]\n\
                 \x20   set pins [lindex $args [expr {{[lsearch -exact $args -pinlist] + 1}}]]\n\
                 \x20   puts \"[llength $ic] [llength $pins]\"\n\
                 }}\n\
                 proc unknown args {{ return }}\n\
                 {}\n\
                 puts end\n",
                emit(&cell, ArcsTclOptions::default())
            );
            let Some(out) = tclsh(&script) else {
                eprintln!("tclsh is not installed: skipping the Tcl read-back");
                return;
            };
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                stderr.is_empty(),
                "Tcl reads the {value:?} line: {stderr}\n{script}"
            );
            let stdout = String::from_utf8_lossy(&out.stdout);
            let counts = stdout
                .strip_suffix("end\n")
                .unwrap_or_else(|| panic!("the {value:?} script runs to its end:\n{stdout}"));
            let mut arcs = 0;
            for line in counts.lines() {
                let (ic, pins) = line.split_once(' ').expect("one count pair per arc");
                assert_eq!(
                    ic, pins,
                    "{value:?} leaves one -ic column per pin:\n{script}"
                );
                arcs += 1;
            }
            assert!(arcs > 0, "the fixture emits arcs to read back:\n{script}");
        }
    }

    #[test]
    fn a_wrapped_logic_voltage_still_leaves_one_column_per_pin() {
        // The point of the wrap, on the cell that has the most columns to shift: an exposed node sits
        // between the inputs and the outputs, so a voltage that split would move it off its pin.
        let cell = analyse(&C2_EXPOSED.replace(
            "constraint_arcs = true",
            "constraint_arcs = true\nlogic_high = \"$VDD * 0.9\"",
        ));
        let tcl = emit(&cell, NO_LEAKAGE);
        eprintln!("{tcl}");
        let mut wrapped = 0;
        for block in blocks(&tcl) {
            let Some(ic) = ic_values(&block) else {
                continue;
            };
            assert_eq!(
                ic.len(),
                pinlist_of(&block).len(),
                "one -ic column per pin:\n{block}"
            );
            wrapped += ic.iter().filter(|c| **c == "{$VDD * 0.9}").count();
        }
        assert!(wrapped > 0, "the high level reaches the -ic lines:\n{tcl}");
    }

    // ---- Exposed internal nodes: their own pinlist column, and what each block kind puts in it ----

    /// The worked C-element written around its internal node — `QN = !(A*B + Q*(A+B))`, `Q = !QN` — with
    /// `QN` exposed and constraint arcs opted into, so one fixture emits all three block kinds. The
    /// output inverts the exposed node, so every measured arc moves it.
    const C2_EXPOSED: &str = r#"
[[cell]]
name = "C2EXP"
inputs = ["A", "B"]
expose = ["QN"]
constraint_arcs = true
[cell.internal]
QN = "!(A*B + Q*(A+B))"
[cell.outputs]
Q = "!QN"
"#;

    /// A master-slave DFF exposing its master latch `M`, with constraint arcs opted into. `M` is the
    /// case an output column cannot stand in for: with the clock low the master is transparent, so a `D`
    /// toggle moves it while `Q` holds.
    const DFF_EXPOSED_MASTER: &str = r#"
[[cell]]
name = "DFFM"
inputs = ["CLK", "D"]
clock = ["CLK"]
constraint_arcs = true
expose = ["M"]
[cell.internal]
M = "!CLK*D + CLK*M"
[cell.outputs]
Q = "CLK*M + !CLK*Q"
"#;

    /// An AND term exposed on its way to an inverter — `W = A*B`, `Y = !W` — holding no state, so `W`
    /// is evaluated fresh on every arc rather than read off a state column.
    const AN2_EXPOSED: &str = r#"
[[cell]]
name = "AN2"
inputs = ["A", "B"]
expose = ["W"]
[cell.internal]
W = "A*B"
[cell.outputs]
Y = "!W"
"#;

    /// The column `pin` occupies in the block's `-pinlist` — the shared position `-vector` and `-ic` are
    /// read at, all three lines being one walk over the same order.
    fn column_of(block: &str, pin: &str) -> usize {
        pinlist_of(block)
            .iter()
            .position(|p| *p == pin)
            .unwrap_or_else(|| panic!("{pin} appears in the block's -pinlist:\n{block}"))
    }

    /// The block's `-vector` symbols, in column order.
    fn vector_values(block: &str) -> Vec<&str> {
        braced(block, "-vector")
            .expect("every block renders a -vector")
            .split_whitespace()
            .collect()
    }

    #[test]
    fn an_exposed_node_renders_its_own_pinlist_vector_and_ic_columns() {
        // `CLKB` rising opens the slave onto a master held high behind `CLKA`, and drives `Q` up. The
        // master holds the state, so it takes a column, which `-ic` starts high; its `-vector` column
        // is `X`, since a column there forces the node and the cell is what drives it.
        let cell = analyse(MCDFF_EXPOSED);
        let tcl = emit(&cell, NO_LEAKAGE);
        eprintln!("{tcl}");
        let mut seen = 0;
        for block in blocks(&tcl) {
            if !(block.contains("-related_pin CLKB") && block.contains("-pin Q")) {
                continue;
            }
            let vector = vector_values(&block);
            if vector[0] != "1" || vector.last() != Some(&"R") {
                continue;
            }
            assert_eq!(pinlist_of(&block), ["CLKA", "CLKB", "D", "M", "Q"]);
            assert_eq!([vector[1], vector[3]], ["R", "X"], "{block}");
            let ic = ic_values(&block).expect("the master holds");
            assert_eq!([ic[0], ic[1], ic[3], ic[4]], ["$VDD", "0", "$VDD", "0"]);
            assert!(
                !block.contains("-prevector"),
                "an arc states its start condition through -ic alone:\n{block}"
            );
            seen += 1;
        }
        assert!(seen > 0, "CLKB drives Q up off the held master:\n{tcl}");
    }

    #[test]
    fn a_combinational_exposed_node_takes_no_column() {
        // The exposed AND term follows from the inputs, so they settle its level and no block
        // has a use for a column of it.
        let cell = analyse(AN2_EXPOSED);
        let rendered = cell_arcs(&cell, ArcsTclOptions::default());
        assert!(!rendered.blocks.is_empty(), "AN2 states blocks");
        for block in &rendered.blocks {
            if let Some(m) = measured(block) {
                let names: Vec<&str> = m.columns.iter().map(|c| c.name.as_str()).collect();
                assert_eq!(names, ["A", "B", "Y"], "{block}");
                assert!(m.columns.iter().all(|c| c.ic.is_none()), "{block}");
            } else {
                assert!(matches!(block, Block::LeakageResting(_)), "{block}");
            }
        }
    }

    #[test]
    fn a_hidden_arc_leaves_the_exposed_master_unstated_and_still_initialises_it() {
        // A hidden arc is one no output follows. The transparent master DOES move across it, tracking
        // `D` while the clock is low — but a `-vector` column forces the node it names, and forcing an
        // internal one would override the behaviour the arc exists to measure. So where the block lists
        // the master its column reads `X` and `-ic` carries the level it starts from.
        let cell = analyse(MCDFF_EXPOSED);
        let tcl = emit(&cell, NO_LEAKAGE);
        eprintln!("{tcl}");
        let hidden: Vec<String> = blocks(&tcl)
            .into_iter()
            .filter(|b| b.contains("-type hidden") && pinlist_of(b).contains(&"M"))
            .collect();
        assert!(
            !hidden.is_empty(),
            "a held master is listed by hidden arcs:\n{tcl}"
        );
        for block in &hidden {
            assert_eq!(
                vector_values(block)[column_of(block, "M")],
                "X",
                "the exposed master is never forced by the vector:\n{block}"
            );
            assert!(
                ["0", "1"].contains(&vector_values(block)[column_of(block, "Q")]),
                "every output stays pinned at its held level across a hidden arc:\n{block}"
            );
            let start = ic_values(block).expect("a block listing the master states its start")
                [column_of(block, "M")];
            assert!(
                [cell.voltages.of(false), cell.voltages.of(true)].contains(&start),
                "the unstated column still starts at a stated level:\n{block}"
            );
        }
    }

    #[test]
    fn a_leakage_block_forces_the_exposed_master_where_the_pins_leave_it_open() {
        // Two rest states holding the same pins and opposite masters: no `-when` can name an internal
        // node, so each block forces the master through its own `-pinlist` and `-vector` at the level the
        // state holds.
        let cell = analyse(MCDFF_EXPOSED);
        let arc = cell.arc_view();
        let mut forced = 0;
        for l in &arc.leakage {
            let stated = leakage_blocks(arc, l);
            let [Block::LeakageHeld(held)] = stated.as_slice() else {
                continue;
            };
            let columns: Vec<(&str, bool)> = held
                .columns
                .iter()
                .map(|c| (c.name.as_str(), c.level))
                .collect();
            let level = |node: &str| {
                l.state
                    .value_of(node)
                    .expect("a rest state fixes every node")
            };
            let expected = ["CLKA", "CLKB", "D", "M", "Q"].map(|node| (node, level(node)));
            assert_eq!(columns, expected);
            forced += 1;
        }
        assert!(
            forced > 0,
            "the fixture rests with its master held behind the slave"
        );
    }

    #[test]
    fn a_constraint_block_leaves_the_exposed_column_unstated_and_still_initialises_it() {
        // A constraint block measures nothing the cell does in response to the edges it states, so it
        // renders the exposed column the same `X` it renders every output — while `-ic` carries the
        // level the node actually starts at, which is what Liberate needs to prepare the cell either
        // way. Read off the blocks the emitter actually wrote: several observations of one race share an
        // identity, and only the representative of each states a general block.
        let cell = analyse(C2_EXPOSED);
        assert!(
            !cell.arc_view().constraints.is_empty(),
            "premise: the C-element's racing inputs are constrained"
        );
        let tcl = emit(&cell, NO_LEAKAGE);
        eprintln!("{tcl}");
        let constraints: Vec<String> = blocks(&tcl)
            .into_iter()
            .filter(|b| b.contains("-probe {"))
            .collect();
        assert!(
            !constraints.is_empty(),
            "the fixture emits constraint blocks:\n{tcl}"
        );
        for block in &constraints {
            let i = column_of(block, "QN");
            assert_eq!(
                vector_values(block)[i],
                "X",
                "the exposed column is unstated:\n{block}"
            );
            let start = ic_values(block).expect("the constraints start where the cell holds")[i];
            assert!(
                [cell.voltages.of(false), cell.voltages.of(true)].contains(&start),
                "the unstated column still starts at a stated level:\n{block}"
            );
        }
    }

    #[test]
    fn every_block_kind_aligns_its_vector_and_ic_with_the_exposed_pinlist() {
        // `-pinlist`, `-vector` and `-ic` are one walk over one order, so each block of each kind renders
        // as many symbols as it lists columns, and as many voltages where it states any.
        for src in [C2_EXPOSED, DFF_EXPOSED_MASTER, MCDFF_EXPOSED] {
            let cell = analyse(src);
            let tcl = emit(&cell, ArcsTclOptions::default());
            eprintln!("{tcl}");
            let (mut transitions, mut hidden, mut constraints) = (0, 0, 0);
            for block in blocks(&tcl) {
                let pins = pinlist_of(&block);
                assert_eq!(
                    vector_values(&block).len(),
                    pins.len(),
                    "one -vector symbol per column:\n{block}"
                );
                if let Some(ic) = ic_values(&block) {
                    assert_eq!(
                        ic.len(),
                        pins.len(),
                        "one -ic voltage per column:
{block}"
                    );
                }
                if block.contains("-type hidden") {
                    hidden += 1;
                } else if ["setup", "hold"]
                    .iter()
                    .any(|k| block.contains(&format!("-type {k} ")))
                    || block.contains("non_seq")
                {
                    constraints += 1;
                } else {
                    transitions += 1;
                }
            }
            assert!(
                transitions > 0 && hidden > 0 && constraints > 0,
                "the fixture covers all three block kinds, got {transitions}/{hidden}/{constraints}"
            );
        }
    }

    #[test]
    fn a_cell_exposing_nothing_keeps_a_pin_only_pinlist() {
        // Nothing exposed, nothing added: a MEASURED block's pinlist is exactly the cell's pins. A
        // constraint block is the one kind that adds a column of its own — for a victim node that
        // has no pin — so it is checked against what it probes rather than against the pins alone.
        for src in [AND2, MAJ3, TWO, OA22, IC_DFF] {
            let cell = analyse(src);
            assert!(cell.exposed.is_empty());
            // The walk every block's columns come through, read for the names alone.
            let listed: Vec<Symbol> = columns(
                &cell,
                &[],
                Clone::clone,
                |node| node.listed.clone(),
                Clone::clone,
            );
            assert_eq!(listed, pinlist(&cell));
            let tcl = emit(&cell, ArcsTclOptions::default());
            for block in blocks(&tcl) {
                let pins = cell.inputs.len() + cell.outputs.len();
                let Some(probe) = braced(&block, "-probe") else {
                    assert_eq!(
                        pinlist_of(&block).len(),
                        pins,
                        "an exposure-free measured block lists the cell's pins and nothing else:\n{block}"
                    );
                    continue;
                };
                // Every victim node is named in the one `-probe`, and exactly those without a pin of
                // their own are the columns the block added.
                let probed: Vec<&str> = probe.split_whitespace().collect();
                assert!(
                    !probed.is_empty(),
                    "a constraint block probes something:\n{block}"
                );
                let pinless = probed
                    .iter()
                    .filter(|n| !cell.outputs.iter().any(|o| o.name.as_str() == **n))
                    .count();
                assert_eq!(
                    pinlist_of(&block).len(),
                    pins + pinless,
                    "a constraint block adds a column for each victim node with no pin:\n{block}"
                );
                for node in &probed {
                    assert!(
                        pinlist_of(&block).contains(node),
                        "a probed node has a column to be initialised through:\n{block}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_constraint_block_agrees_with_itself_on_the_column_order_it_states() {
        // The parts of a constraint block are read against ONE column order: Liberate takes `-vector`
        // and `-ic` positionally against the `-pinlist`, and resolves each `-probe` name against the
        // columns that same list declares. So whatever order a run produces, the four parts state that
        // one order — a symbol and a voltage per column, and every probed victim holding a column of
        // its own that carries what a victim is given: no stimulus in the `-vector`, a constraint block
        // measuring nothing the cell does in response, and in the `-ic` the level the node starts from.
        // Which order the run picked is asserted nowhere: nothing outside the block reads it.
        //
        // Both cases a victim column comes from are covered — `IC_DFF` mints one for a master latch
        // that is neither pin nor exposure, while `C2_EXPOSED` and `DFF_EXPOSED_MASTER` probe a node
        // the cell already exposes.
        for src in [IC_DFF, C2_EXPOSED, DFF_EXPOSED_MASTER] {
            let cell = analyse(src);
            let starts = [cell.voltages.of(false), cell.voltages.of(true)];
            let tcl = emit(&cell, ArcsTclOptions::default());
            eprintln!("{tcl}");
            let mut probed = 0;
            for block in blocks(&tcl) {
                let Some(probe) = braced(&block, "-probe") else {
                    continue;
                };
                let pins = pinlist_of(&block);
                assert_eq!(
                    vector_values(&block).len(),
                    pins.len(),
                    "one -vector symbol per column:\n{block}"
                );
                let ic = ic_values(&block).expect("the constraints start where the cell holds");
                assert_eq!(ic.len(), pins.len(), "one -ic voltage per column:\n{block}");
                for node in probe.split_whitespace() {
                    assert_eq!(
                        pins.iter().filter(|p| **p == node).count(),
                        1,
                        "the probed {node} holds one column of the pinlist:\n{block}"
                    );
                    let column = column_of(&block, node);
                    assert_eq!(
                        vector_values(&block)[column],
                        "X",
                        "the probed {node}'s own column states no stimulus:\n{block}"
                    );
                    assert!(
                        starts.contains(&ic[column]),
                        "the probed {node}'s own column starts at a stated level:\n{block}"
                    );
                    probed += 1;
                }
            }
            assert!(probed > 0, "the fixture probes victim nodes:\n{tcl}");
        }
    }

    /// The `-type` line a minimum-pulse-width block leads with, as [`Block::MinPulseWidth`] writes
    /// it.
    fn pulse_type() -> &'static str {
        "-type min_pulse_width"
    }

    /// The PAIR constraint blocks of `tcl` — the setup/hold and non_seq members — each truncated at its
    /// own trailing blank line. Every block probing its victim nodes carries a `-probe`, the
    /// single-pin [`Block::MinPulseWidth`] blocks included, so the type is what tells the two apart.
    fn pair_blocks(tcl: &str) -> Vec<String> {
        blocks(tcl)
            .into_iter()
            .filter(|b| b.contains("-probe") && !b.contains(pulse_type()))
            .collect()
    }

    /// The cell's minimum-pulse-width constraints, picked out of its one `constraints` list by their
    /// kind: the separations sharing that list are rendered as pairs instead.
    fn width_constraints(cell: &AnalysedCell) -> Vec<&Constraint> {
        cell.constraints
            .iter()
            .filter(|c| matches!(c.kind, ConstraintKind::MinPulseWidth))
            .collect()
    }

    /// The minimum-pulse-width blocks of `tcl` — the single-pin constraint's own kind.
    fn pulse_blocks(tcl: &str) -> Vec<String> {
        blocks(tcl)
            .into_iter()
            .filter(|b| b.contains(pulse_type()))
            .collect()
    }

    /// The one word on the block's `-<tag>` line, which is how `-pin` and `-related_pin` name theirs.
    /// `-pinlist` is a different line: the space in the pattern is what tells the two apart.
    fn named<'a>(block: &'a str, tag: &str) -> &'a str {
        block
            .lines()
            .find_map(|l| l.trim().strip_prefix(&format!("{tag} ")))
            .map(|v| v.trim_end_matches('\\').trim())
            .unwrap_or_else(|| panic!("the block names a {tag}:\n{block}"))
    }

    /// The pins whose `-vector` column carries an edge rather than a level.
    fn switching_pins(block: &str) -> Vec<&str> {
        pinlist_of(block)
            .into_iter()
            .zip(vector_values(block))
            .filter(|(_, symbol)| ["R", "F"].contains(symbol))
            .map(|(pin, _)| pin)
            .collect()
    }

    #[test]
    fn a_min_pulse_width_block_switches_the_constrained_pin_alone() {
        // The flop's two width-dependent hazards — the CLK↑ pulse deciding the slave, the CLK↓ pulse
        // deciding the master and the slave after it — are a block per level the decided nodes hold. The
        // flop is self-dual (complementing D, M and Q maps its equations onto themselves), so each pulse
        // is observed with its victims holding one level and again holding the other, and those are two
        // conditions the width protects. A block states ONE edge, on the constrained pin, and Liberate
        // narrows the pulse from there: everything else is either held at the level it starts from (the
        // other inputs) or left to the cell (the outputs, which the block measures nothing of).
        let cell = analyse(IC_DFF);
        let tcl = emit(&cell, ArcsTclOptions::default());
        eprintln!("{tcl}");
        let pblocks = pulse_blocks(&tcl);
        assert_eq!(
            pblocks.len(),
            4,
            "the flop's clock carries a width hazard in each direction, at each victim level:\n{tcl}"
        );
        for block in &pblocks {
            let pin = named(block, "-pin");
            assert_eq!(
                named(block, "-related_pin"),
                pin,
                "a pulse constrains one pin against itself:\n{block}"
            );
            assert_eq!(
                switching_pins(block),
                [pin],
                "the constrained pin is the only column carrying an edge:\n{block}"
            );
            for (column, symbol) in pinlist_of(block).into_iter().zip(vector_values(block)) {
                if column == pin {
                    continue;
                }
                if cell.inputs.iter().any(|input| input == column) {
                    assert!(
                        ["0", "1"].contains(&symbol),
                        "{column} is held at a level:\n{block}"
                    );
                } else {
                    assert_eq!(symbol, "X", "{column} is left to the cell:\n{block}");
                }
            }
            assert!(
                !braced(block, "-probe")
                    .expect("a min_pulse_width block probes")
                    .trim()
                    .is_empty(),
                "the block names what the pulse's width decides:\n{block}"
            );
            let ic = ic_values(block).expect("a flop always holds");
            assert_eq!(
                ic.len(),
                pinlist_of(block).len(),
                "one -ic column per pinlist entry:\n{block}"
            );
        }

        // Which nodes a pulse decides is the direction's: a CLK↑ pulse reaches the slave alone, and `Q`
        // is a pin already, so that block lists the cell's own columns. The CLK↓ pulse walks `D` into the
        // master and the master into the slave, so its block also mints a column for `M` — a probed node
        // with neither a pin nor an exposure to carry it. The two blocks of a direction are the mirror
        // images self-duality gives: every probed node starts high in one and low in the other.
        let of_edge = |edge: &str| -> Vec<&String> {
            let found: Vec<&String> = pblocks
                .iter()
                .filter(|b| vector_values(b)[column_of(b, "CLK")] == edge)
                .collect();
            assert_eq!(found.len(), 2, "two CLK{edge} pulse blocks:\n{tcl}");
            found
        };
        let low = cell.voltages.of(false);
        let high = cell.voltages.of(true);
        for (edge, probe, pinlist) in [
            ("R", "Q", &["CLK", "D", "Q"][..]),
            ("F", "Q M", &["CLK", "D", "M", "Q"][..]),
        ] {
            let [one, other] = of_edge(edge)[..] else {
                unreachable!("of_edge returns two blocks")
            };
            for block in [one, other] {
                assert_eq!(braced(block, "-probe"), Some(probe), "{block}");
                assert_eq!(pinlist_of(block), pinlist, "{block}");
            }
            for node in probe.split_whitespace() {
                let levels: HashSet<&str> = [one, other]
                    .into_iter()
                    .map(|b| probed_level(b, node))
                    .collect();
                assert_eq!(
                    levels,
                    HashSet::from([low, high]),
                    "{node} starts at each level once across the CLK{edge} blocks:\n{one}\n\n{other}"
                );
            }
        }
    }

    /// The `-ic` entry of `node`'s column in `block`: the level a probed node starts the measurement at.
    fn probed_level<'a>(block: &'a str, node: &str) -> &'a str {
        let ic = ic_values(block).expect("the block states its start condition");
        ic[column_of(block, node)]
    }

    #[test]
    fn a_min_pulse_width_constraint_is_one_block_and_never_a_pair() {
        // A setup/hold pair characterises the two sides of a separation between two pins. A pulse has one
        // pin, so its constraint is one block: the cross-NOR SR's set and reset pulses are a constraint
        // each, and two blocks come out of them — while the same cell's two-pin constraint is still
        // rendered as its pair.
        let cell = analyse(
            r#"
[[cell]]
name = "SR"
inputs = ["S", "R"]
constraint_arcs = true
[cell.outputs]
Q  = "!(R+Qn)"
Qn = "!(S+Q)"
"#,
        );
        let tcl = emit(&cell, ArcsTclOptions::default());
        eprintln!("{tcl}");
        let pblocks = pulse_blocks(&tcl);
        let widths = width_constraints(&cell);
        assert_eq!(
            widths.len(),
            2,
            "asserting S and asserting R are a width hazard each: {widths:?}"
        );
        assert_eq!(
            pblocks.len(),
            widths.len(),
            "one block per generated constraint:\n{tcl}"
        );
        let mut constrained: Vec<&str> = pblocks.iter().map(|b| named(b, "-pin")).collect();
        constrained.sort();
        assert_eq!(constrained, ["R", "S"], "{tcl}");
        assert_eq!(
            pair_blocks(&tcl).len() % 2,
            0,
            "the cell's two-pin constraints are still rendered in pairs:\n{tcl}"
        );
    }

    /// The distinct probe sets of the minimum-pulse-width blocks of `tcl` constraining `pin` — what the
    /// maximal-assignment rule is read off. Several blocks share one probe set where its victims are
    /// observed at more than one assignment of levels, one general block each; which sets come out at
    /// all is what these tests assert, so the set is read without the count.
    fn probes_on(tcl: &str, pin: &str) -> HashSet<String> {
        pulse_blocks(tcl)
            .iter()
            .filter(|b| named(b, "-pin") == pin)
            .map(|b| {
                braced(b, "-probe")
                    .expect("a min_pulse_width block probes")
                    .to_string()
            })
            .collect()
    }

    /// The probe sets `nodes` name, as [`probes_on`] reads them.
    fn probe_sets<const N: usize>(nodes: [&str; N]) -> HashSet<String> {
        nodes.into_iter().map(String::from).collect()
    }

    #[test]
    fn a_probe_set_another_one_contains_renders_no_block_of_its_own() {
        // A gated two-stage cascade: M is transparent while CLK is low, Q follows M while CLK is low AND
        // EN is high. A CLK↓ pulse decides {M} alone from one CLK-high state, {Q} alone from another and
        // {Q, M} from a third, and detection reports all three. M and Q each take both levels across
        // those states, so every {M} or {Q} observation has a {Q, M} one fixing its node at the same level
        // and one more. The narrower probe sets ask nothing that wider one does not — Liberate narrows
        // the pulse until the probed behaviour fails, and the width a probe set reports is the maximum
        // over its nodes — so only {Q, M} blocks are rendered on CLK↓.
        let cell = analyse(
            r#"
[[cell]]
name = "GCASC"
inputs = ["CLK", "D", "EN"]
constraint_arcs = true
[cell.internal]
M = "!CLK*D + CLK*M"
[cell.outputs]
Q = "!CLK*(EN*M + !EN*Q) + CLK*Q"
"#,
        );
        let tcl = emit(&cell, ArcsTclOptions::default());
        eprintln!("{tcl}");
        assert_eq!(probes_on(&tcl, "CLK"), probe_sets(["Q M"]), "{tcl}");
    }

    #[test]
    fn incomparable_probe_sets_are_a_block_each() {
        // Two independent latches on one clock, each opened by a level of SEL: A follows D while CLK is
        // low and SEL high, B while CLK is low and SEL low. A CLK↓ pulse decides A alone where SEL is high
        // and B alone where it is low. Neither probe set contains the other, so neither block's
        // measurement answers for the other's node and both are rendered.
        let cell = analyse(
            r#"
[[cell]]
name = "SPLIT"
inputs = ["CLK", "D", "SEL"]
constraint_arcs = true
[cell.outputs]
A = "!CLK*(SEL*D + !SEL*A) + CLK*A"
B = "!CLK*(!SEL*D + SEL*B) + CLK*B"
"#,
        );
        let tcl = emit(&cell, ArcsTclOptions::default());
        eprintln!("{tcl}");
        assert_eq!(probes_on(&tcl, "CLK"), probe_sets(["A", "B"]), "{tcl}");
    }

    /// The cross-NOR SR with an internal node L latching the set output while S is asserted, opting into
    /// constraint arcs with whatever cell-level keys `extra` adds. From the reset state a set pulse rings
    /// over {Q, Qn} at one cut and lands somewhere its reference does not over {Q, Qn, L} at another —
    /// one cause with two outcomes, so one constraint probing {Q, Qn, L}. L holds while S is low, so the
    /// reset state is reached with L at either level and that constraint is observed at both. From
    /// another state the same pulse decides L alone, which is a cause of its own and sits inside the
    /// {Q, Qn, L} observation holding L at the same level.
    fn srl(extra: &str) -> String {
        format!(
            r#"
[[cell]]
name = "SRL"
inputs = ["S", "R"]
constraint_arcs = true
{extra}[cell.internal]
L = "S*Q + !S*L"
[cell.outputs]
Q  = "!(R+Qn)"
Qn = "!(S+Q)"
"#
        )
    }

    #[test]
    fn the_widest_probe_set_of_a_pulse_states_its_general_block() {
        // {Q, Qn} and {L} each sit inside a {Q, Qn, L} observation holding their nodes at the same levels,
        // so the widest set is the one that stands for the S pulse however it was reached: a block names
        // what it probes in Liberate's `-probe`, and the wider probe states everything the narrower ones
        // do and more.
        let tcl = emit(&analyse(&srl("")), ArcsTclOptions::default());
        eprintln!("{tcl}");
        assert_eq!(probes_on(&tcl, "S"), probe_sets(["Q Qn L"]), "{tcl}");
    }

    #[test]
    fn a_dominated_probe_set_returns_as_a_conditioned_block() {
        // Being contained demotes an observation; it does not drop it. Selecting the constraint class
        // brings the narrower set back as a conditioned block over its own nodes, characterised in the
        // input context it was observed in — so a conditioned block can probe less than any general one.
        let tcl = emit(
            &analyse(&srl("when = \"constraint\"\n")),
            ArcsTclOptions::default(),
        );
        eprintln!("{tcl}");
        let probed = probes_on(&tcl, "S");
        for nodes in ["Q Qn L", "L"] {
            assert!(
                probed.contains(nodes),
                "the {{{nodes}}} observation is characterised in its own right:\n{tcl}"
            );
        }
        for block in pulse_blocks(&tcl)
            .iter()
            .filter(|b| named(b, "-pin") == "S" && braced(b, "-probe") != Some("Q Qn L"))
        {
            assert!(has_when(block), "a dominated block is conditioned: {block}");
        }
    }

    #[test]
    fn a_victim_held_at_another_level_is_a_general_block_of_its_own() {
        // The flop's hold on a falling D puts the master and the slave at risk. Before D falls with CLK
        // low the master follows D, so M is high, while Q holds whatever the last capture left — high or
        // low. The two observations probe the same nodes, and the hold protects a different condition in
        // each, so each is a general block: no `-when`, the same `-probe`, M starting high in both and Q
        // starting low in one and high in the other.
        let cell = analyse(IC_DFF);
        let tcl = emit(&cell, ArcsTclOptions::default());
        eprintln!("{tcl}");
        let holds: Vec<String> = blocks(&tcl)
            .into_iter()
            .filter(|b| {
                type_word(b) == "hold"
                    && named(b, "-pin") == "D"
                    && vector_values(b)[column_of(b, "D")] == "F"
            })
            .collect();
        assert_eq!(holds.len(), 2, "a hold block per level Q holds:\n{tcl}");
        let high = cell.voltages.of(true);
        for block in &holds {
            assert!(!has_when(block), "an unconditioned block:\n{block}");
            assert_eq!(braced(block, "-probe"), Some("Q M"), "{block}");
            assert_eq!(probed_level(block, "M"), high, "M follows D high:\n{block}");
        }
        let q: HashSet<&str> = holds.iter().map(|b| probed_level(b, "Q")).collect();
        assert_eq!(
            q,
            HashSet::from([cell.voltages.of(false), high]),
            "Q starts at each level once:\n{tcl}"
        );
    }

    /// A minimum-pulse-width record of IC_DFF with its victims replaced by `levels`: every field but
    /// the victims is the one record's, so two of these differ in their victims and nothing else.
    fn with_victims(cell: &AnalysedCell, levels: &[(&str, bool)]) -> Constraint {
        let mut c = width_constraints(cell)
            .first()
            .map(|&c| c.clone())
            .expect("premise: IC_DFF constrains a pulse width");
        let row: Vec<(Symbol, Option<bool>)> = levels
            .iter()
            .map(|&(node, level)| (Symbol::from(node), Some(level)))
            .collect();
        c.nodes = Minterm::labeled(&row).expect("no victim repeats");
        c
    }

    #[test]
    fn nested_victims_at_the_same_levels_dominate() {
        // An observation fixing every victim another fixes, at the same level, and one more speaks for
        // it: a block probing the wider set initialises the shared nodes to the same levels and measures
        // one node more. The narrower one supplies no general block.
        let cell = analyse(IC_DFF);
        let outer = with_victims(&cell, &[("Q", false), ("M", false)]);
        let inner = with_victims(&cell, &[("M", false)]);
        assert!(dominates(&outer, &inner));
        assert!(!dominates(&inner, &outer));
        let general = constraint_selection(&[outer, inner]);
        assert_eq!(general, HashMap::from([(0, 1)]), "the wider set alone");
    }

    #[test]
    fn nested_victims_at_another_level_do_not_dominate() {
        // A shared victim held at different levels is a different condition, so the wider set does not
        // speak for the narrower one and each supplies a general block.
        let cell = analyse(IC_DFF);
        let outer = with_victims(&cell, &[("Q", false), ("M", false)]);
        let inner = with_victims(&cell, &[("M", true)]);
        assert!(!dominates(&outer, &inner));
        assert!(!dominates(&inner, &outer));
        let general = constraint_selection(&[outer, inner]);
        assert_eq!(
            general,
            HashMap::from([(0, 1), (1, 1)]),
            "a general block each"
        );
    }

    #[test]
    fn same_victims_at_another_level_are_two_identities() {
        // The same nodes at different levels: neither contains the other, and they are two identities,
        // each its own general block.
        let cell = analyse(IC_DFF);
        let low = with_victims(&cell, &[("Q", false), ("M", false)]);
        let high = with_victims(&cell, &[("Q", true), ("M", false)]);
        assert!(!dominates(&low, &high));
        assert!(!dominates(&high, &low));
        let general = constraint_selection(&[low, high]);
        assert_eq!(
            general,
            HashMap::from([(0, 1), (1, 1)]),
            "a general block each"
        );
    }

    #[test]
    fn same_victims_at_the_same_levels_are_one_identity_in_any_order() {
        // The victims are matched by name: the same nodes at the same levels, whatever order a row
        // lists them in, are one identity — one general block standing for both observations — and
        // neither strictly contains the other.
        let cell = analyse(IC_DFF);
        let one = with_victims(&cell, &[("Q", true), ("M", false)]);
        let other = with_victims(&cell, &[("M", false), ("Q", true)]);
        assert!(!dominates(&one, &other));
        assert!(!dominates(&other, &one));
        let general = constraint_selection(&[one, other]);
        assert_eq!(general.len(), 1, "one general block: {general:?}");
        assert_eq!(
            general.values().copied().collect::<Vec<_>>(),
            [2],
            "standing for both observations"
        );
    }

    /// A same-phase two-stage cascade opting into constraint arcs, beside a buffer `Y = E` the cascade
    /// never reads, with whatever cell-level keys `extra` adds. Its CLK↓ minimum pulse width puts the
    /// pair {Q, M} at risk from two kinds of CLK-high state — D high over a cleared pair, D low over a
    /// set pair — which are two identities, the victims holding 0 in one and 1 in the other. Each is
    /// observed with E low and again with E high: those states differ only in E and Y, which the pulse
    /// does not put at risk, so each identity carries two observations.
    fn tcasc(extra: &str) -> String {
        format!(
            r#"
[[cell]]
name = "TCASC"
inputs = ["CLK", "D", "E"]
clock = ["CLK"]
constraint_arcs = true
{extra}[cell.internal]
M = "!CLK*D + CLK*M"
[cell.outputs]
Q = "!CLK*M + CLK*Q"
Y = "E"
"#
        )
    }

    #[test]
    fn a_constraint_is_one_general_block_and_a_conditioned_one_per_observation() {
        // The general pass states the constraint however it was reached: one block per identity, carrying
        // no `-when`, whichever observation supplied it. TCASC's CLK↓ pulse is two identities — the pair
        // it puts at risk held cleared, and held set — so two general blocks, one per level.
        let plain = emit(&analyse(&tcasc("")), NO_LEAKAGE);
        eprintln!("{plain}");
        let general: Vec<String> = pulse_blocks(&plain);
        assert_eq!(
            general.len(),
            2,
            "a general CLK pulse block per level:\n{plain}"
        );
        for block in &general {
            assert!(!has_when(block), "{block}");
        }
        let starts: HashSet<&str> = general.iter().map(|b| probed_level(b, "Q")).collect();
        assert_eq!(
            starts.len(),
            2,
            "the two hold the pair at different levels:\n{plain}"
        );

        // Selecting the constraint class adds a conditioned block per observation on top, the
        // representative's own included — so each identity's general block is joined by both of its
        // observations, E low and E high: four conditioned blocks beside the two general ones.
        let conditioned = emit(&analyse(&tcasc("when = \"constraint\"\n")), NO_LEAKAGE);
        eprintln!("{conditioned}");
        let blocks = pulse_blocks(&conditioned);
        assert_eq!(blocks.len(), 6, "{conditioned}");
        assert_eq!(
            blocks.iter().filter(|b| has_when(b)).count(),
            4,
            "one conditioned block per observation:\n{conditioned}"
        );
        // Each representative appears in both passes: its conditioned block restates the context its
        // general block already pins, and the two differ by the `-when` line alone.
        let without_when = |b: &String| -> String {
            b.lines()
                .filter(|l| !l.trim_start().starts_with("-when"))
                .collect::<Vec<_>>()
                .join("\n")
        };
        for general in blocks.iter().filter(|b| !has_when(b)) {
            assert_eq!(
                blocks
                    .iter()
                    .filter(|b| has_when(b) && without_when(b) == *general)
                    .count(),
                1,
                "the representative is stated by both passes:\n{general}\n\n{conditioned}"
            );
        }
    }

    #[test]
    fn a_conditioned_constraint_names_the_held_outputs() {
        // A constraint `-vector` marks every output `X`, so nothing it states tells two stored-value
        // contexts of one input assignment apart. The `-when` is what names the context: the inputs the
        // block does not switch, at the level they hold, and the outputs that identify the state beside them.
        let cell = analyse(&tcasc("when = \"constraint\"\n"));
        let tcl = emit(&cell, NO_LEAKAGE);
        eprintln!("{tcl}");
        let conditions: HashSet<String> = pulse_blocks(&tcl)
            .iter()
            .filter_map(|b| {
                b.lines()
                    .find_map(|l| l.trim().strip_prefix("-when "))
                    .map(|w| {
                        w.trim_end_matches('\\')
                            .trim()
                            .trim_matches('"')
                            .to_string()
                    })
            })
            .collect();
        // The observations are a cleared pair under D high and a set pair under D low, each with E low and
        // with E high, and each condition names the held D and E beside the held Q. CLK is switched, so
        // it is absent, and Y is a buffer of E, which the condition already names.
        assert_eq!(
            conditions,
            HashSet::from([
                "D * E * Q'".to_string(),
                "D * E' * Q'".to_string(),
                "D' * E * Q".to_string(),
                "D' * E' * Q".to_string(),
            ]),
            "{tcl}"
        );
    }

    #[test]
    fn selecting_another_class_leaves_the_constraint_blocks_unconditioned() {
        // The class gates its own pass and no other's: with only the transition class selected the
        // constraint blocks are the general ones alone.
        let cell = analyse(&tcasc("when = \"transition\"\n"));
        let others = emit(&cell, NO_LEAKAGE);
        eprintln!("{others}");
        // One general block per minimum-pulse-width identity the general pass keeps, however many
        // observations that identity carries.
        let pulses = constraint_selection(&cell.constraints)
            .keys()
            .filter(|&&i| matches!(cell.constraints[i].kind, ConstraintKind::MinPulseWidth))
            .count();
        assert!(pulses >= 1, "premise: TCASC constrains a pulse width");
        assert_eq!(pulse_blocks(&others).len(), pulses, "{others}");
        assert!(
            !pair_blocks(&others).is_empty(),
            "the setup/hold pairs are stated:\n{others}"
        );
        for block in pulse_blocks(&others).iter().chain(&pair_blocks(&others)) {
            assert!(!has_when(block), "{block}");
        }
    }

    #[test]
    fn a_combinational_cell_renders_no_min_pulse_width_block() {
        // The cell opts in, so generation runs: with no memory, returning the pulsed input to where it
        // started returns the whole cell there, and there is no width for a block to constrain.
        let cell = analyse(
            r#"
[[cell]]
name = "ND2"
inputs = ["A", "B"]
constraint_arcs = true
[cell.outputs]
Y = "!(A*B)"
"#,
        );
        let tcl = emit(&cell, ArcsTclOptions::default());
        assert!(width_constraints(&cell).is_empty());
        assert!(pulse_blocks(&tcl).is_empty(), "{tcl}");
    }

    #[test]
    fn a_constraint_probes_its_victim_node() {
        // A flop's setup/hold pair has the master latch for its victim: the node the hazard attacks is not a
        // pin of the cell, so the block gives it a column of its own and names it in `-probe`. The
        // column is what `-ic` initialises it through, and its `-vector` reads `X` — a node the cell
        // drives is never forced.
        let cell = analyse(IC_DFF);
        let tcl = emit(&cell, ArcsTclOptions::default());
        eprintln!("{tcl}");
        let cblocks = pair_blocks(&tcl);
        assert!(
            !cblocks.is_empty(),
            "the flop generates constraints:\n{tcl}"
        );
        for block in &cblocks {
            let probed = braced(block, "-probe").expect("a constraint block probes");
            assert!(
                probed.split_whitespace().any(|n| n == "M"),
                "the master is the constraint's victim: {block}"
            );
            // The master has no pin, so the block adds its column between the inputs and the outputs.
            assert_eq!(pinlist_of(block), ["CLK", "D", "M", "Q"], "{block}");
            let ic = ic_values(block).expect("a flop always holds");
            assert_eq!(ic.len(), 4, "one -ic column per pinlist column: {block}");
            let vector = braced(block, "-vector").expect("a constraint block renders a -vector");
            assert_eq!(
                vector.split_whitespace().nth(2),
                Some("X"),
                "the probed master is never forced: {block}"
            );
        }
    }

    #[test]
    fn one_block_probes_every_node_the_hazard_puts_at_risk() {
        // A mutex's two grants diverge together, so they are one constraint over both — one block
        // naming both in a single `-probe`, not a block each. Both are output pins, so neither earns a
        // column and the pinlist is the cell's own.
        let cell = analyse(
            r#"
[[cell]]
name = "MUT"
inputs = ["A", "B"]
constraint_arcs = true
[cell.outputs]
Qa = "!Qb*A"
Qb = "!Qa*B"
"#,
        );
        let tcl = emit(&cell, ArcsTclOptions::default());
        eprintln!("{tcl}");
        let cblocks = pair_blocks(&tcl);
        assert_eq!(
            cblocks.len(),
            2,
            "one constraint, rendered as its setup/hold pair:\n{tcl}"
        );
        for block in &cblocks {
            let probed = braced(block, "-probe").expect("a constraint block probes");
            assert_eq!(probed.split_whitespace().count(), 2, "{block}");
            for grant in ["Qa", "Qb"] {
                assert!(probed.split_whitespace().any(|n| n == grant), "{block}");
            }
            assert_eq!(pinlist_of(block), ["A", "B", "Qa", "Qb"], "{block}");
        }
    }

    #[test]
    fn a_probed_node_is_named_by_its_netlist_node() {
        // What Liberate is handed is the netlist's spelling, for the probe as for the column — and a
        // drive strength that spells it differently cannot share the block, so the constraints fan out
        // with the rest.
        let cell = analyse(
            r#"
[[cell]]
name = ["DFFX1", "DFFX4"]
inputs = ["CLK", "D"]
clock = ["CLK"]
constraint_arcs = true
[cell.internal]
M = "!CLK*D + CLK*M"
[cell.outputs]
Q = "CLK*M + !CLK*Q"
[cell.nodes]
M = "XI7/m"
[cell.nodes.DFFX4]
M = "XI4/m"
"#,
        );
        let tcl = emit(&cell, ArcsTclOptions::default());
        eprintln!("{tcl}");
        for block in pair_blocks(&tcl) {
            let probed = braced(&block, "-probe").expect("a constraint block probes");
            assert!(!probed.contains('M') || probed.contains("/m"), "{block}");
            let node = if Trailer::of(&block).aliases == ["DFFX1"] {
                "XI7/m"
            } else {
                "XI4/m"
            };
            if probed.split_whitespace().any(|n| n == node) {
                assert!(
                    pinlist_of(&block).contains(&node),
                    "the probed node is listed under the same name: {block}"
                );
            }
            assert!(
                !probed.split_whitespace().any(|n| n == "M"),
                "the spec's own name is not what Liberate is handed: {block}"
            );
        }
    }

    #[test]
    fn only_the_blocks_carrying_a_disputed_column_fan_out() {
        // Two drive strengths whose netlists spell the master differently. A block addresses its
        // columns by name, so the ones CARRYING that column cannot name both — but a block that never
        // lists it does not care how it is spelled, and still names both. The grouping is per block,
        // not per cell.
        let cell = analyse(
            r#"
[[cell]]
name = ["DFFX1", "DFFX4"]
inputs = ["CLK", "D"]
clock = ["CLK"]
constraint_arcs = true
[cell.internal]
M = "!CLK*D + CLK*M"
[cell.outputs]
Q = "CLK*M + !CLK*Q"
[cell.nodes]
M = "XI7/m"
[cell.nodes.DFFX4]
M = "XI4/m"
"#,
        );
        let tcl = emit(&cell, ArcsTclOptions::default());
        eprintln!("{tcl}");
        let mut split = 0;
        for block in blocks(&tcl) {
            let carries = block.contains("/m");
            let both = Trailer::of(&block).aliases == ["DFFX1", "DFFX4"];
            assert_eq!(
                carries, !both,
                "a block names both drive strengths exactly when it carries no disputed column:\n{block}"
            );
            split += usize::from(carries);
        }
        assert!(split > 0, "the constraint blocks do carry it:\n{tcl}");
        // Leakage carries the cell's pins alone, so nothing divides it whatever the map says.
        for block in tcl.split("define_leakage").skip(1) {
            let block = block.split("\n\n").next().unwrap_or(block);
            assert_eq!(Trailer::of(block).aliases, ["DFFX1", "DFFX4"], "{block}");
        }
    }

    #[test]
    fn an_exposed_node_is_never_an_arc_source_or_target() {
        // `-related_pin` and `-pin` are drawn from the primary inputs and the output pins alone, so an
        // exposed internal cannot appear in either however many columns it earns.
        for src in [C2_EXPOSED, DFF_EXPOSED_MASTER] {
            let cell = analyse(src);
            let tcl = emit(&cell, ArcsTclOptions::default());
            for line in tcl.lines().map(str::trim) {
                let Some(rest) = line
                    .strip_prefix("-related_pin ")
                    .or_else(|| line.strip_prefix("-pin "))
                else {
                    continue;
                };
                let name = rest
                    .split_whitespace()
                    .next()
                    .expect("the field names a pin");
                assert!(
                    !cell.exposed.iter().any(|e| e == name),
                    "an exposed node reached {line:?}"
                );
            }
        }
    }

    /// The same two-latch DFF, with edge collapse explicitly suppressed
    /// (`no_edge_collapse = true`): every delay arc on Q is `-type combinational`, none is
    /// re-labelled `-type edge`.
    #[test]
    fn dff_no_edge_collapse_keeps_combinational_type_on_q_arcs() {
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
        assert!(cell.edge.captures.is_empty());
        let tcl = emit(&cell, ArcsTclOptions::default());
        eprintln!("{tcl}");
        assert_eq!(tcl.matches("-type edge").count(), 0);
        assert!(tcl.contains("-pin Q"));
    }

    /// The same two-latch DFF under default (on) edge collapse: the CLK-related delay arc(s) on Q are
    /// re-labelled `-type edge`; the D-related hidden arc and the setup/hold constraint blocks are
    /// unaffected by the re-label.
    #[test]
    fn dff_default_collapse_marks_clk_to_q_arcs_edge_type() {
        let cell = analyse(
            r#"
[[cell]]
name = "DFF"
inputs = ["CLK", "D"]
clock = ["CLK"]
constraint_arcs = true
[cell.internal]
M = "!CLK*D + CLK*M"
[cell.outputs]
Q = "CLK*M + !CLK*Q"
"#,
        );
        assert!(!cell.edge.captures.is_empty());
        // The recognised register captures on the rising active edge (transparent-high slave).
        assert!(cell
            .edge
            .captures
            .iter()
            .all(|r| r.captures.iter().all(|c| c.clock.edge == Edge::Rise)));
        let tcl = emit(&cell, ArcsTclOptions::default());
        eprintln!("{tcl}");
        assert!(tcl.matches("-type edge").count() >= 1);
        // A CLK-related, Q-pinned delay arc is `-type edge` only on the register's *capturing* clock
        // edge (CLK rising here). An arc on the opposite (falling) clock edge is level behaviour and
        // must stay `-type combinational`. The vector renders CLK first (pinlist {CLK D Q}): `R` is the
        // capturing edge, `F` the non-capturing one.
        for frag in arc_texts(&tcl) {
            if !(frag.contains("-pin Q") && frag.contains("-related_pin CLK")) {
                continue;
            }
            let clk_field = frag
                .lines()
                .find(|l| l.contains("-vector"))
                .and_then(|l| l.split('{').nth(1))
                .and_then(|v| v.split_whitespace().next())
                .expect("delay arc renders a CLK vector field");
            if clk_field == "R" {
                assert!(
                    frag.contains("-type edge"),
                    "capturing-edge CLK->Q arc: {frag}"
                );
                assert!(!frag.contains("-type combinational"));
            } else {
                assert!(
                    frag.contains("-type combinational"),
                    "opposite-edge CLK->Q arc must stay combinational: {frag}"
                );
                assert!(!frag.contains("-type edge"));
            }
        }
        // The D-related hidden arc(s) are untouched: still `-type hidden`, never `-type edge`.
        for frag in arc_texts(&tcl) {
            if frag.contains("-type hidden") {
                assert!(!frag.contains("-type edge"));
            }
        }
        // Setup/hold constraint blocks are unaffected by the re-label.
        assert!(tcl.contains("-type setup \\"));
        assert!(tcl.contains("-type hold \\"));
    }

    /// The ICM interlock's capturing nodes are all internal (never a Liberty output), so it has no
    /// output arcs to re-label — its Tcl carries zero `-type edge` blocks even though captures are
    /// recognised on those internal nodes.
    #[test]
    fn icm_internal_registers_emit_zero_edge_type_arcs() {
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
        assert!(!cell.edge.captures.is_empty());
        let tcl = emit(&cell, ArcsTclOptions::default());
        eprintln!("{tcl}");
        // `GCLK` acts by the level of both CLKA and CLKB, not a held transition, so neither produces an
        // edge arc.
        for frag in arc_texts(&tcl) {
            if frag.contains("-pin GCLK") && frag.contains("-related_pin CLK") {
                assert!(frag.contains("-type combinational \\"), "GCLK arc: {frag}");
            }
        }
        assert_eq!(tcl.matches("-type edge").count(), 0);
    }

    /// A dual-edge mux-DET: two complementary-phase master latches muxed straight into the output, with
    /// no slave stage. `Q` captures `D` on both the rising and falling edge of `CLK`, so both CLK-related
    /// `Q` delay arcs (rise and fall) are re-labelled `-type edge`, while the `D`-related arcs stay
    /// `-type combinational`.
    #[test]
    fn det_dual_edge_marks_both_clk_to_q_arcs_edge_type() {
        let cell = analyse(
            r#"
[[cell]]
name = "DET"
inputs = ["CLK", "D"]
clock = ["CLK"]
[cell.internal]
L1 = "!CLK*D + CLK*L1"
L2 = "CLK*D + !CLK*L2"
[cell.outputs]
Q = "CLK*L1 + !CLK*L2"
"#,
        );
        assert_eq!(cell.edge.captures.len(), 1);
        assert_eq!(
            cell.edge.captures[0].captures.len(),
            2,
            "dual-edge register"
        );
        let tcl = emit(&cell, ArcsTclOptions::default());
        eprintln!("{tcl}");
        // Every CLK-related, Q-pinned delay arc is `-type edge` -- both the rising and the falling
        // capture -- with no combinational survivor among them (held-context duplicates under `-when`
        // notwithstanding).
        let mut saw_rise = false;
        let mut saw_fall = false;
        for frag in arc_texts(&tcl) {
            if !(frag.contains("-pin Q") && frag.contains("-related_pin CLK")) {
                continue;
            }
            assert!(frag.contains("-type edge \\"), "CLK->Q arc: {frag}");
            assert!(!frag.contains("-type combinational"));
            let clk_field = frag
                .lines()
                .find(|l| l.contains("-vector"))
                .and_then(|l| l.split('{').nth(1))
                .and_then(|v| v.split_whitespace().next())
                .expect("delay arc renders a CLK vector field");
            match clk_field {
                "R" => saw_rise = true,
                "F" => saw_fall = true,
                other => panic!("unexpected CLK vector field: {other}"),
            }
        }
        assert!(
            saw_rise && saw_fall,
            "both rise and fall CLK->Q arcs present"
        );
        // Data (D-related) arcs stay combinational -- toggling D alone never changes Q here (Q is a
        // function of CLK and the internal latches only), so D's arcs are all `-type hidden`, never
        // re-labelled edge.
        for frag in arc_texts(&tcl) {
            if frag.contains("-type hidden") {
                assert!(!frag.contains("-type edge"));
            }
        }
    }

    /// DCMUX: two independently-clocked masters merged into one output. Q collapses to a LEVEL model (its
    /// falls are combinational and the active-edge filter empties its set), so Q is NOT an edge
    /// register, yet each clock's RISING Q delay arc still renders `-type edge` (generation at Q). Both
    /// clocks therefore carry an edge-labelled Q arc; the falls stay combinational.
    #[test]
    fn dcmux_marks_both_clocks_q_arcs_edge_type() {
        let cell = analyse(
            r#"
[[cell]]
name = "DCMUX"
inputs = ["CLKA", "CLKB", "DA", "DB"]
clock = ["CLKA", "CLKB"]
[cell.internal]
MA = "!CLKA*DA + CLKA*MA"
MB = "!CLKB*DB + CLKB*MB"
[cell.outputs]
Q = "CLKA*MA + CLKB*MB + !CLKA*!CLKB*Q"
"#,
        );
        // Q is a level model, not an edge register -- the label lives on the delay arc, not a capture.
        assert!(!cell.edge.captures.iter().any(|r| r.node == "Q"));
        let tcl = emit(&cell, ArcsTclOptions::default());
        eprintln!("{tcl}");
        // Each clock's RISING Q delay arc is re-labelled edge.
        for clock in ["CLKA", "CLKB"] {
            let related = format!("-related_pin {clock}");
            let saw_edge = arc_texts(&tcl).any(|frag| {
                frag.contains("-pin Q") && frag.contains(&related) && frag.contains("-type edge \\")
            });
            assert!(saw_edge, "a {clock}-related Q rise arc must be -type edge");
        }
    }

    /// Hierarchical master-slave across two clocks (HPIPE): `Q` CAPTURES from CLKA on its rising edge and
    /// is RELEASED by CLKB on its falling edge (CLKB's fall opens the output latch, transmitting the M2
    /// value that changed while it was closed). The two categories are distinct internally but share the
    /// Liberate `-type edge` token, so BOTH clocks' Q arcs render `-type edge` on the SAME output node;
    /// no arc is dropped.
    #[test]
    fn hierarchical_second_clock_fall_alongside_rise_edge_type() {
        let cell = analyse(
            r#"
[[cell]]
name = "HPIPE"
inputs = ["CLKA", "CLKB", "D"]
clock = ["CLKA", "CLKB"]
[cell.internal]
M1 = "!CLKA*D + CLKA*M1"
M2 = "CLKA*M1 + !CLKA*M2"
[cell.outputs]
Q = "!CLKB*M2 + CLKB*Q"
"#,
        );
        let q = cell.edge.captures.iter().find(|r| r.node == "Q").unwrap();
        assert!(q
            .captures
            .iter()
            .any(|c| c.clock.pin == "CLKA" && c.clock.edge == Edge::Rise));
        // Q captures on its own CLKB FALLING edge (the master-slave reveal) alongside the CLKA capture.
        assert!(
            q.captures
                .iter()
                .any(|c| c.clock.pin == "CLKB" && c.clock.edge == Edge::Fall),
            "Q captures on CLKB's falling (opening) edge"
        );
        assert!(
            cell.edge
                .labels
                .iter()
                .any(|l| l.output == "Q" && l.clock.pin == "CLKB" && l.clock.edge == Edge::Fall),
            "Q's own latch opens on CLKB's falling edge (an edge arc): {:?}",
            cell.edge.labels
        );
        let tcl = emit(&cell, ArcsTclOptions::default());
        eprintln!("{tcl}");
        // The CLKA-rise Q delay arc is -type edge, CONDITIONED on CLKB's level (CLKB appears as a
        // level field in the vector, never as an R/F edge). Pinlist orders CLKA, CLKB, then D, Q.
        let field_of = |frag: &str, clock: &str| -> Option<String> {
            let idx = ["CLKA", "CLKB", "D", "Q"]
                .iter()
                .position(|p| *p == clock)?;
            frag.lines()
                .find(|l| l.contains("-vector"))
                .and_then(|l| l.split('{').nth(1))
                .and_then(|v| v.split_whitespace().nth(idx))
                .map(str::to_string)
        };
        let mut saw_a_rise_edge = false;
        let mut saw_b_fall_edge = false;
        for frag in arc_texts(&tcl) {
            if !frag.contains("-pin Q") {
                continue;
            }
            if frag.contains("-related_pin CLKA") && field_of(frag, "CLKA").as_deref() == Some("R")
            {
                saw_a_rise_edge |= frag.contains("-type edge \\");
            }
            // The CLKB->Q release arcs are `-type edge` too, on CLKB's FALLING (opening) edge.
            if frag.contains("-related_pin CLKB") {
                assert_eq!(
                    field_of(frag, "CLKB").as_deref(),
                    Some("F"),
                    "only CLKB's opening (falling) edge reaches Q: {frag}"
                );
                assert!(
                    frag.contains("-type edge \\"),
                    "CLKB release Q arc must be -type edge: {frag}"
                );
                saw_b_fall_edge = true;
            }
        }
        assert!(saw_a_rise_edge, "CLKA rising Q capture arc is -type edge");
        assert!(saw_b_fall_edge, "CLKB falling Q release arc is -type edge");
    }

    /// COEX: a single output pin carrying edge, combinational AND async arcs at once. CLK's rising edge
    /// captures (`-type edge`); a non-async set B forces Q high (`-type combinational`); an async clear R
    /// forces Q low (`-type async`). All three coexist on pin Q -- no per-output suppression.
    #[test]
    fn coex_edge_combinational_async_coexist_on_one_pin() {
        let cell = analyse(
            r#"
[[cell]]
name = "COEX"
inputs = ["CLK", "D", "B", "R"]
clock = ["CLK"]
async = ["R"]
[cell.internal]
M = "!R*(B + !CLK*D + CLK*M)"
[cell.outputs]
Q = "!R*(B + CLK*M + !CLK*Q)"
"#,
        );
        let tcl = emit(&cell, ArcsTclOptions::default());
        eprintln!("{tcl}");
        let q_arc = |related: &str, ty: &str| {
            let rp = format!("-related_pin {related}");
            let ty = format!("-type {ty} \\");
            arc_texts(&tcl)
                .any(|frag| frag.contains("-pin Q") && frag.contains(&rp) && frag.contains(&ty))
        };
        assert!(q_arc("CLK", "edge"), "CLK->Q is -type edge");
        assert!(q_arc("B", "combinational"), "B->Q is -type combinational");
        assert!(q_arc("R", "async"), "R->Q is -type async");
    }

    /// A rising-edge DFF with a declared asynchronous clear: the clear reaches
    /// [`Block::Async`], which a spec naming no `async` pin has no way to build.
    const BOTH_RESET: &str = r#"
[[cell]]
name = "BR"
inputs = ["CLK", "D", "R"]
clock = ["CLK"]
async = ["R"]
[cell.internal]
M = "!R*(!CLK*D + CLK*M)"
[cell.outputs]
Q = "!R*(CLK*M + !CLK*Q)"
"#;

    /// Edge and async arcs coexist on one output pin: CLK's rising edge captures (`-type edge`), and
    /// the declared async clear R forces Q low (`-type async`).
    #[test]
    fn both_reset_edge_and_async_coexist_on_one_pin() {
        let cell = analyse(BOTH_RESET);
        let tcl = emit(&cell, ArcsTclOptions::default());
        eprintln!("{tcl}");
        let has_clk_edge = arc_texts(&tcl).any(|frag| {
            frag.contains("-pin Q")
                && frag.contains("-related_pin CLK")
                && frag.contains("-type edge \\")
        });
        let has_r_async = arc_texts(&tcl).any(|frag| {
            frag.contains("-pin Q")
                && frag.contains("-related_pin R")
                && frag.contains("-type async \\")
        });
        assert!(has_clk_edge, "CLK->Q is -type edge");
        assert!(has_r_async, "R->Q is -type async, coexisting on pin Q");
    }

    /// A lone level-sensitive latch whose ENABLE is a declared clock. A latch has no CAPTURE — nothing
    /// holds independently of the enable's level — but it does have a RELEASE: the enable's rising edge
    /// takes it from opaque to transparent and transmits the `D` value that changed while it was closed.
    /// That release is a timing arc, so the enable->Q arcs render `-type edge` even though `captures` is
    /// empty.
    #[test]
    fn latch_enable_to_q_arcs_are_release_edge_type() {
        let cell = analyse(
            r#"
[[cell]]
name = "DLAT"
inputs = ["EN", "D"]
clock = ["EN"]
[cell.outputs]
Q = "EN*D + !EN*Q"
"#,
        );
        assert!(cell.edge.captures.is_empty(), "a latch has no capture");
        assert!(
            cell.edge
                .labels
                .iter()
                .any(|l| l.output == "Q" && l.clock.pin == "EN" && l.clock.edge == Edge::Rise),
            "the enable's rising edge opens the latch (an edge arc): {:?}",
            cell.edge.labels
        );
        let tcl = emit(&cell, ArcsTclOptions::default());
        eprintln!("{tcl}");
        let mut saw_release = false;
        for frag in arc_texts(&tcl) {
            if !(frag.contains("-pin Q") && frag.contains("-related_pin EN")) {
                continue;
            }
            assert!(frag.contains("-type edge \\"), "EN->Q release arc: {frag}");
            assert!(!frag.contains("-type combinational"));
            saw_release = true;
        }
        assert!(saw_release, "the EN->Q release arcs are emitted");
    }

    #[test]
    fn mutex_emits_non_seq_constraint_arcs_when_enabled() {
        let cell = analyse(
            r#"
[[cell]]
name = "MUT"
inputs = ["A", "B"]
constraint_arcs = true
[cell.outputs]
Qa = "!Qb * A"
Qb = "!Qa * B"
"#,
        );
        let on = emit(&cell, ArcsTclOptions::default());
        eprintln!("{on}");
        assert!(on.contains("-type non_seq_setup \\"));
        assert!(on.contains("-type non_seq_hold \\"));
        // Both request pins appear as related/pin of the constraint.
        assert!(on.contains("-related_pin A"));
        assert!(on.contains("-pin B"));
    }

    #[test]
    fn mutex_constraint_relates_inputs_only() {
        let tcl = emit(&analyse(MUT_CONSTRAINED), ArcsTclOptions::default());
        eprintln!("{tcl}");
        // Related pins are primary inputs only — never an output (a Qb→Qa arc is a deadlock).
        assert!(!tcl.contains("-related_pin Qa"));
        assert!(!tcl.contains("-related_pin Qb"));
        assert!(tcl.contains("-related_pin A"));
        assert!(tcl.contains("-related_pin B"));
        assert!(tcl.contains("-pinlist {A B Qa Qb}"));
    }

    /// A two-input mutual exclusion element opting into constraint arcs: the co-assertion ring gives it
    /// the symmetric `non_seq_setup`/`non_seq_hold` pair.
    const MUT_CONSTRAINED: &str = r#"
[[cell]]
name = "MUT"
inputs = ["A", "B"]
constraint_arcs = true
[cell.outputs]
Qa = "!Qb * A"
Qb = "!Qa * B"
"#;

    /// The `-type` words a constraint block leads with — the five [`Block`] variants a constraint
    /// fans out to.
    const CONSTRAINT_TYPES: [&str; 5] = [
        "setup",
        "hold",
        "non_seq_setup",
        "non_seq_hold",
        "min_pulse_width",
    ];

    /// The `-type` words a block rendered from a measurement leads with — the four [`Block`]
    /// variants that carry a transition or a hidden toggle. With [`CONSTRAINT_TYPES`] these are the
    /// whole of Liberate's taxonomy here, one word per variant.
    const MEASURED_TYPES: [&str; 4] = ["async", "edge", "combinational", "hidden"];

    /// The word on a block's `-type` line: the Liberate taxonomy the block belongs to, which is the
    /// [`Block`] variant that wrote it.
    fn type_word(block: &str) -> &str {
        block
            .lines()
            .map(str::trim)
            .find_map(|l| l.strip_prefix("-type "))
            .and_then(|w| w.split_whitespace().next())
            .unwrap_or_else(|| panic!("every define_arc block leads with its -type:\n{block}"))
    }

    /// A block with its `-type` line dropped — everything the block states apart from which taxonomy it
    /// is in, which is what two members of one fan-out have in common.
    fn without_type(block: &str) -> String {
        block
            .lines()
            .filter(|l| !l.trim_start().starts_with("-type "))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Whether the block carries a `-<tag>` line of its own.
    fn has_line(block: &str, tag: &str) -> bool {
        block
            .lines()
            .any(|l| l.trim_start().starts_with(&format!("{tag} ")))
    }

    /// Every block of `tcl` whose `-type` is `word`, each stripped of that line, sorted — the fan-out
    /// member's contribution as a multiset, so emission order does not enter the comparison.
    fn remainders(tcl: &str, word: &str) -> Vec<String> {
        let mut r: Vec<String> = blocks(tcl)
            .iter()
            .filter(|b| type_word(b) == word)
            .map(|b| without_type(b))
            .collect();
        r.sort();
        r
    }

    #[test]
    fn setup_and_hold_blocks_differ_only_in_the_type_word() {
        // A separation is characterised from both sides, and the two sides measure the same thing: the
        // members of a pair are rendered from ONE arc, so they state the same columns, the same
        // `-related_pin`/`-pin` and the same probe, and differ in the word after `-type` alone. Each
        // member writes its own block, so this is what catches one arm drifting from its sibling.
        for (src, pair) in [
            (IC_DFF, ["setup", "hold"]),
            (MUT_CONSTRAINED, ["non_seq_setup", "non_seq_hold"]),
        ] {
            let cell = analyse(src);
            let tcl = emit(&cell, ArcsTclOptions::default());
            eprintln!("{tcl}");
            let (first, second) = (remainders(&tcl, pair[0]), remainders(&tcl, pair[1]));
            assert!(
                !first.is_empty(),
                "the fixture emits -type {} blocks:\n{tcl}",
                pair[0]
            );
            assert_eq!(
                first, second,
                "the {} and {} blocks say the same of the arc they share:\n{tcl}",
                pair[0], pair[1]
            );
        }
    }

    #[test]
    fn only_a_constraint_block_carries_probe_and_only_hidden_omits_related_pin() {
        // Two lines each belong to one part of the taxonomy and nowhere else: `-probe` names the nodes
        // a constraint watches, and every measured block relates a pin except a hidden one, whose
        // toggle is the whole of it. Read as `iff` over every block a fixture emits, so an arm that
        // borrowed a sibling's body is caught from either side.
        let mut words: HashSet<String> = HashSet::new();
        for src in [IC_DFF, MUT_CONSTRAINED] {
            let cell = analyse(src);
            let tcl = emit(&cell, ArcsTclOptions::default());
            eprintln!("{tcl}");
            for block in blocks(&tcl) {
                let word = type_word(&block);
                assert_eq!(
                    has_line(&block, "-probe"),
                    CONSTRAINT_TYPES.contains(&word),
                    "only a constraint block probes:\n{block}"
                );
                assert_eq!(
                    !has_line(&block, "-related_pin"),
                    word == "hidden",
                    "only a hidden block relates no pin:\n{block}"
                );
                words.insert(word.to_string());
            }
        }
        assert!(
            words.contains("hidden"),
            "the fixtures cover the hidden arm, got {words:?}"
        );
        assert!(
            CONSTRAINT_TYPES.iter().any(|t| words.contains(*t)),
            "the fixtures cover the constraint arms, got {words:?}"
        );
    }

    #[test]
    fn a_block_and_its_description_agree_on_the_type_word() {
        // Each variant states its taxonomy twice, in one arm of its own apiece: the `-type` word it
        // writes as a literal into the block header, and the word its [`Description`] leads with, which
        // is how the report on stderr names it. Reading both off ONE value is what holds them together,
        // and a description naming a taxonomy its block is not in is what the two drifting apart looks
        // like. That holds only for a word some fixture reaches, so the words seen are collected and
        // asserted to be the whole taxonomy — a fixture list that stopped reaching a variant would drop
        // its kind out of the comparison silently.
        let mut words: HashSet<String> = HashSet::new();
        for src in [IC_DFF, MUT_CONSTRAINED, BOTH_RESET] {
            let cell = analyse(src);
            let cell = cell.arc_view();
            let mut agree = |block: &Block| {
                let tcl = block.to_string();
                let described = Description(block).to_string();
                let word = type_word(&tcl);
                assert_eq!(
                    Some(word),
                    described.split(' ').next(),
                    "the block and its description name one taxonomy:\n{tcl}{described}"
                );
                words.insert(word.to_string());
            };
            let mut stated = Blocks::new();
            for arc in &cell.arcs {
                state_transition(&mut stated, cell, arc, None);
            }
            for h in &cell.hidden_arcs {
                state_hidden(&mut stated, cell, h, None);
            }
            for c in &cell.constraints {
                state_constraint(&mut stated, cell, c, None);
            }
            let stated = stated.finish().blocks;
            assert!(!stated.is_empty(), "the fixture emits blocks to check");
            stated.iter().for_each(&mut agree);
        }
        let taxonomy: HashSet<String> = MEASURED_TYPES
            .iter()
            .chain(&CONSTRAINT_TYPES)
            .map(|w| w.to_string())
            .collect();
        assert_eq!(
            words, taxonomy,
            "the fixtures reach every -type word, so every firing's kind is compared"
        );
    }

    /// The bare `define_leakage` the deck states under `when`: the one-line form, whose condition rides
    /// on the command itself where the held form opens a block of its own lines.
    fn bare_leakage<'a>(tcl: &'a str, when: &str) -> &'a str {
        let head = format!("define_leakage -when \"{when}\" ");
        tcl.lines()
            .find(|l| l.starts_with(&head))
            .unwrap_or_else(|| panic!("no bare define_leakage under {when:?} in:\n{tcl}"))
    }

    #[test]
    fn c_element_emits_leakage_states() {
        let cell = analyse(
            r#"
[[cell]]
name = "C2"
inputs = ["A", "B"]
[cell.outputs]
Q = "A*B + Q*(A+B)"
"#,
        );
        let tcl = emit(&cell, ArcsTclOptions::default());
        eprintln!("{tcl}");
        // One block per rest state: the two forcing inputs, and the two hold inputs at BOTH Q levels.
        assert_eq!(tcl.matches("define_leakage").count(), 6);

        // The inputs and Q are the whole of a C-element's state, so the condition alone states every one of
        // its rest states: the forced ones by their inputs, the held pair by Q beside them.
        for needle in [
            "A * B",
            "A' * B'",
            "A * B' * Q",
            "A * B' * Q'",
            "A' * B * Q",
            "A' * B * Q'",
        ] {
            assert_eq!(
                Trailer::of(bare_leakage(&tcl, needle)).aliases,
                ["C2"],
                "the rest state is its condition alone:\n{tcl}"
            );
        }

        assert!(
            !tcl.contains("prevector"),
            "a leakage block states its rest state through its own columns, and Liberate faults on a \
             `-prevector` inside one:\n{tcl}"
        );
        for block in tcl.split("define_leakage").skip(1) {
            let block = block.split("\n\n").next().unwrap_or(block);
            assert!(
                !block.contains("-ic"),
                "a leakage block states its rest state through its own columns, not -ic: {block}"
            );
        }
    }

    /// A C-element beside an AND of the same two inputs: every input assignment settles Y, and Q only
    /// where the two inputs agree.
    const HELD_BESIDE_SETTLED: &str = r#"
[[cell]]
name = "C2AN2"
inputs = ["A", "B"]
[cell.outputs]
Q = "A*B + Q*(A+B)"
Y = "A*B"
"#;

    /// The `-when` value of every block of `tcl` whose command is `command` and whose text `keep`
    /// admits, one entry per block that carries one.
    fn conditions(tcl: &str, command: &str, keep: impl Fn(&str) -> bool) -> Vec<String> {
        tcl.split("\n\n")
            .filter(|b| b.trim_start().starts_with(command) && keep(b))
            .filter_map(|b| b.split("-when \"").nth(1)?.split('"').next())
            .map(str::to_string)
            .collect()
    }

    /// [`conditions`] of the leakage blocks, sorted so that a repeated condition shows.
    fn leakage_conditions(src: &str) -> Vec<String> {
        let tcl = emit(&analyse(src), ArcsTclOptions::default());
        eprintln!("{tcl}");
        let mut found = conditions(&tcl, "define_leakage", |_| true);
        found.sort();
        found
    }

    #[test]
    fn a_leakage_condition_names_an_output_only_where_the_cell_rests_at_both_its_levels() {
        // Per output: Y is a function of the inputs and is never named, while Q is named at A≠B, where
        // the C-element holds, and not where the inputs force it.
        assert_eq!(
            leakage_conditions(HELD_BESIDE_SETTLED),
            [
                "A * B",
                "A * B' * Q",
                "A * B' * Q'",
                "A' * B * Q",
                "A' * B * Q'",
                "A' * B'"
            ],
        );
    }

    #[test]
    fn a_leakage_condition_follows_the_inputs_through_the_cells_own_state() {
        // R clears the master, and with CLK high the master is what Q shows: the inputs settle Q there
        // although Q's own function reads the master rather than R. With CLK low Q holds whatever R says.
        assert_eq!(
            leakage_conditions(
                r#"
[[cell]]
name = "DFFMR"
inputs = ["CLK", "R"]
[cell.internal]
M = "!R*(!CLK + M)"
[cell.outputs]
Q = "CLK*M + !CLK*Q"
"#
            ),
            [
                "CLK * Q * R'",
                "CLK * Q' * R'",
                "CLK * R",
                "CLK' * Q * R",
                "CLK' * Q * R'",
                "CLK' * Q' * R",
                "CLK' * Q' * R'",
            ],
        );
    }

    #[test]
    fn a_level_every_rest_state_of_the_inputs_shares_is_not_named() {
        // Q sets under A and never clears, so Q=1 is the one level the cell rests at under A=0 and the
        // input already identifies the state.
        assert_eq!(
            leakage_conditions(
                "[[cell]]\nname = \"SET\"\ninputs = [\"A\"]\n[cell.outputs]\nQ = \"A + Q\"\n"
            ),
            ["A", "A'"],
        );
    }

    #[test]
    fn a_condition_names_one_of_two_outputs_that_follow_each_other() {
        // Q and QN hold opposite levels in every rest state, so either tells the two held states apart and
        // a condition naming either is right, as long as it leaves the other out.
        let found = leakage_conditions(
            r#"
[[cell]]
name = "C2QN"
inputs = ["A", "B"]
[cell.outputs]
Q = "A*B + Q*(A+B)"
QN = "!Q"
"#,
        );
        let naming = |output: &str| {
            [
                "A * B".to_string(),
                format!("A * B' * {output}"),
                format!("A * B' * {output}'"),
                format!("A' * B * {output}"),
                format!("A' * B * {output}'"),
                "A' * B'".to_string(),
            ]
        };
        assert!(
            found == naming("Q") || found == naming("QN"),
            "one of Q and QN identifies each held state: {found:?}"
        );
    }

    #[test]
    fn a_condition_names_every_output_that_holds_a_level_of_its_own() {
        // Two latches on one enable, each with its own data: E high settles both, and E low leaves four
        // rest states per data row, which take both outputs to tell apart.
        let mut expected = Vec::new();
        for d in ["D", "D'"] {
            for g in ["G", "G'"] {
                expected.push(format!("{d} * E * {g}"));
                for p in ["P", "P'"] {
                    for q in ["Q", "Q'"] {
                        expected.push(format!("{d} * E' * {g} * {p} * {q}"));
                    }
                }
            }
        }
        expected.sort();
        assert_eq!(
            leakage_conditions(
                r#"
[[cell]]
name = "LAT2"
inputs = ["E", "D", "G"]
[cell.outputs]
P = "E*D + !E*P"
Q = "E*G + !E*Q"
"#
            ),
            expected,
        );
    }

    #[test]
    fn a_hidden_condition_is_read_without_the_pin_it_toggles() {
        // The condition stands on the inputs it names, and the toggled pin is not one of them. Whatever B
        // and C are, the C-element rests at both levels of Q as A varies, so Q is named on both edges of
        // A, the fall out of A=B=1 included; Y follows C, and is not named.
        let tcl = emit(
            &analyse(
                r#"
[[cell]]
name = "C2BUF"
inputs = ["A", "B", "C"]
when = "hidden"
[cell.outputs]
Q = "A*B + Q*(A+B)"
Y = "C"
"#,
            ),
            NO_LEAKAGE,
        );
        eprintln!("{tcl}");
        for edge in ["R", "F"] {
            let on_a: HashSet<String> = conditions(&tcl, "define_arc", |b| {
                b.contains("-type hidden") && b.contains(&format!("-vector {{{edge} "))
            })
            .into_iter()
            .collect();
            assert_eq!(
                on_a,
                HashSet::from(
                    ["B * C * Q", "B * C' * Q", "B' * C * Q'", "B' * C' * Q'"].map(str::to_string)
                ),
                "A {edge}:\n{tcl}"
            );
        }
    }

    #[test]
    fn a_hidden_condition_is_read_over_both_levels_of_the_pin_it_toggles() {
        // Two C-elements, one of A and C and one of !A and C, ORed into Q. Under C, A high sets the first
        // and A low sets the second, so Q rests at 1 whichever level A is at and C identifies the state.
        // With C low, Q rests at 1 only while A holds the level that set it, and the condition names it.
        let tcl = emit(
            &analyse(
                r#"
[[cell]]
name = "EITHER"
inputs = ["A", "C"]
when = "hidden"
[cell.internal]
M1 = "A*C + M1*(A+C)"
M2 = "!A*C + M2*(!A+C)"
[cell.outputs]
Q = "M1 + M2"
"#,
            ),
            NO_LEAKAGE,
        );
        eprintln!("{tcl}");
        for edge in ["R", "F"] {
            let on_a: HashSet<String> = conditions(&tcl, "define_arc", |b| {
                b.contains("-type hidden") && b.contains(&format!("-vector {{{edge} "))
            })
            .into_iter()
            .collect();
            assert_eq!(
                on_a,
                HashSet::from(["C", "C' * Q'"].map(str::to_string)),
                "A {edge}:\n{tcl}"
            );
        }
    }

    #[test]
    fn and2_emits_leakage_states() {
        let cell = analyse(
            r#"
[[cell]]
name = "AND2"
inputs = ["A", "B"]
[cell.outputs]
Y = "A*B"
"#,
        );
        let tcl = emit(&cell, ArcsTclOptions::default());
        eprintln!("{tcl}");
        // A combinational cell holds nothing, so its rest states are just the input square and the
        // inputs drive it into each of them: nothing to prime, nothing to run, and the condition alone
        // states the block.
        assert_eq!(tcl.matches("define_leakage").count(), 4);
        for needle in ["A * B", "A * B'", "A' * B", "A' * B'"] {
            assert_eq!(Trailer::of(bare_leakage(&tcl, needle)).aliases, ["AND2"]);
        }
        for block in tcl.split("define_leakage").skip(1) {
            // The whole block, to the blank line that ends it — truncating at the first newline would
            // cut a walked block's `define_leakage \` header off and assert against nothing.
            let block = block.split("\n\n").next().unwrap_or(block);
            assert!(
                !block.contains("-pinlist"),
                "every rest state is input-forced, so no block is walked: {block}"
            );
        }
    }

    #[test]
    fn unexposed_latches_conflate_into_one_masked_leakage_block() {
        // Dual-clock synchroniser: several pairs of rest states share their inputs and every output's
        // level and differ only in the internal latches no leakage column carries, so each pair conflates
        // into one block and the shared masked-block channel reports it. Exposing those latches gives
        // every state its own column and the conflation disappears.
        const SYNC: &str = r#"
[[cell]]
name = "SYNC"
inputs = ["CLKA", "CLKB", "D"]
clock = ["CLKA", "CLKB"]
[cell.internal]
a1 = "!CLKA*D + CLKA*a1"
a2 = "CLKA*a1 + !CLKA*a2"
b1 = "!CLKB*a2 + CLKB*b1"
[cell.outputs]
Q = "CLKB*b1 + !CLKB*Q"
"#;
        let cell = analyse(SYNC);
        let rendered = cell_arcs(&cell, ArcsTclOptions::default());
        eprintln!("{}", deck(&rendered));
        let leakage: Vec<&Conflation> = rendered
            .conflations
            .iter()
            .filter(|m| is_leakage(&m.block))
            .collect();
        assert!(
            !leakage.is_empty(),
            "unexposed latches conflate some rest states: {:?}",
            rendered.conflations
        );
        for m in &leakage {
            assert!(m.states.len() > 1, "{m:?}");
            let distinct: HashSet<&Minterm<Symbol>> = m.states.iter().collect();
            assert_eq!(
                distinct.len(),
                m.states.len(),
                "the conflated states are pairwise distinct: {m:?}"
            );
        }

        const SYNC_EXPOSED: &str = r#"
[[cell]]
name = "SYNC"
inputs = ["CLKA", "CLKB", "D"]
clock = ["CLKA", "CLKB"]
expose = ["a1", "a2", "b1"]
[cell.internal]
a1 = "!CLKA*D + CLKA*a1"
a2 = "CLKA*a1 + !CLKA*a2"
b1 = "!CLKB*a2 + CLKB*b1"
[cell.outputs]
Q = "CLKB*b1 + !CLKB*Q"
"#;
        let exposed_cell = analyse(SYNC_EXPOSED);
        let rendered = cell_arcs(&exposed_cell, ArcsTclOptions::default());
        let tcl = deck(&rendered);
        eprintln!("{tcl}");
        assert!(
            rendered.conflations.iter().all(|m| !is_leakage(&m.block)),
            "exposure tells every rest state apart: {:?}",
            rendered.conflations
        );
        // Each block lists the latches it sets, between the inputs and the output.
        let mut listed = 0;
        for block in &rendered.blocks {
            let Block::LeakageHeld(held) = block else {
                continue;
            };
            let names: Vec<&str> = held.columns.iter().map(|c| c.name.as_str()).collect();
            let latches = names
                .strip_prefix(&["CLKA", "CLKB", "D"])
                .and_then(|names| names.strip_suffix(&["Q"]))
                .unwrap_or_else(|| panic!("the pins frame the latches:\n{block}"));
            assert!(!latches.is_empty(), "{block}");
            assert!(
                latches.iter().all(|l| ["a1", "a2", "b1"].contains(l)),
                "{block}"
            );
            listed += 1;
        }
        assert!(listed > 0, "the latches hold in some rest states:\n{tcl}");
    }

    #[test]
    fn no_leakage_option_suppresses_leakage() {
        let cell = analyse(
            r#"
[[cell]]
name = "C2"
inputs = ["A", "B"]
[cell.outputs]
Q = "A*B + Q*(A+B)"
"#,
        );
        let off = emit(
            &cell,
            ArcsTclOptions {
                emit_leakage: false,
                ..Default::default()
            },
        );
        assert_eq!(off.matches("define_leakage").count(), 0);
    }

    #[test]
    fn multi_name_cell_fans_names_into_one_trailer() {
        // A cell with several names emits one braced list carrying all of them per arc trailer and
        // per define_leakage — not one arc per name.
        let cell = analyse(
            r#"
[[cell]]
name = ["C2A", "C2B"]
inputs = ["A", "B"]
[cell.outputs]
Q = "A*B + Q*(A+B)"
"#,
        );
        let tcl = emit(&cell, ArcsTclOptions::default());
        eprintln!("{tcl}");
        for block in tcl.split("\n\n").filter(|b| !b.trim().is_empty()) {
            assert_eq!(Trailer::of(block).aliases, ["C2A", "C2B"], "{block}");
        }
        // A leakage block fans the names into the same single trailer an arc block does.
        assert_eq!(
            Trailer::of(bare_leakage(&tcl, "A * B")).aliases,
            ["C2A", "C2B"]
        );
        let transitions: HashSet<_> = cell
            .arcs
            .iter()
            .map(|a| TransitionIdentity::of(&cell, a))
            .collect();
        let events: HashSet<_> = cell.hidden_arcs.iter().map(HiddenIdentity::of).collect();
        assert_eq!(
            tcl.matches("define_arc").count(),
            transitions.len() + events.len(),
            "one arc block per transition and per hidden event, however many names the cell carries"
        );
    }

    #[test]
    fn async_reset_emits_async_type() {
        let cell = analyse(
            r#"
[[cell]]
name = "RC2"
inputs = ["A", "B", "R"]
async = ["R"]
[cell.outputs]
Q = "(A*B + Q*(A+B))*!R"
"#,
        );
        let tcl = emit(&cell, ArcsTclOptions::default());
        assert!(tcl.contains("-type async"));
        assert!(tcl.contains("-related_pin R"));
    }

    /// A single transparent latch, whose enable's rising edge is a RELEASE. It has no capture, but the
    /// release is a real timing arc, so its `CLK`->`Q` arcs render `-type edge`. Opting out
    /// (`no_edge_collapse`) suppresses the classification entirely and restores `-type combinational`.
    const DLAT: &str = r#"
[[cell]]
name = "DLAT"
inputs = ["CLK", "D"]
clock = ["CLK"]
[cell.outputs]
Q = "CLK*D + !CLK*Q"
"#;

    /// A master/slave pair split across two DIFFERENT declared clocks. `Q` never captures — CLKB's rising
    /// edge RELEASES the output latch, and CLKA's falling edge (the master closing) reaches `Q` as a
    /// CONDITIONED release, through the CLKB latch while it is open. Conditioning never reclassifies an
    /// arc: the condition rides in `-when`, the type stays `edge`.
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
    fn dlat_enable_release_is_edge_type_and_opts_out() {
        let AnalysedPair { default, forced } = analyse_both(DLAT);
        let tcl_default = emit(&default, ArcsTclOptions::default());
        eprintln!("{tcl_default}");
        assert!(default.edge.captures.is_empty(), "a latch has no capture");
        // The enable's rising (opening) edge is the only CLK->Q arc, and it is `-type edge`.
        for frag in arc_texts(&tcl_default) {
            if !(frag.contains("-pin Q") && frag.contains("-related_pin CLK")) {
                continue;
            }
            assert!(frag.contains("-type edge \\"), "CLK->Q release: {frag}");
        }
        assert!(tcl_default.matches("-type edge").count() >= 1);
        // Opted out, the same cell falls back to plain combinational arcs.
        let tcl_forced = emit(&forced, ArcsTclOptions::default());
        assert_eq!(tcl_forced.matches("-type edge").count(), 0);
    }

    #[test]
    fn mcdff_two_clock_releases_are_edge_type() {
        // `when = "transition"`. Each clock release fires from a single context (the other clock open),
        // so the conditioned copy is suppressed and only the general `-type edge` block is emitted; the
        // classification, not the `-when`, is what this test is about.
        let AnalysedPair { default, forced } = analyse_both(&when_variant(MCDFF, "\"transition\""));
        let tcl = emit(&default, ArcsTclOptions::default());
        eprintln!("{tcl}");
        assert!(default.edge.captures.is_empty(), "neither clock captures Q");
        // Pinlist order is {CLKA CLKB D Q}.
        let field_of = |frag: &str, idx: usize| -> Option<String> {
            frag.lines()
                .find(|l| l.contains("-vector"))
                .and_then(|l| l.split('{').nth(1))
                .and_then(|v| v.split_whitespace().nth(idx))
                .map(str::to_string)
        };
        let mut saw_b_release = false;
        let mut saw_a_release = false;
        for frag in arc_texts(&tcl) {
            if !frag.contains("-pin Q") {
                continue;
            }
            if frag.contains("-related_pin CLKB") {
                assert_eq!(field_of(frag, 1).as_deref(), Some("R"), "{frag}");
                assert!(frag.contains("-type edge \\"), "CLKB release: {frag}");
                saw_b_release = true;
            }
            if frag.contains("-related_pin CLKA") {
                assert_eq!(field_of(frag, 0).as_deref(), Some("F"), "{frag}");
                assert!(frag.contains("-type edge \\"), "CLKA release: {frag}");
                // A single-context release: the general edge block is the only one, with no -when.
                assert!(
                    !has_when(frag),
                    "single-context release emits no conditioned copy: {frag}"
                );
                saw_a_release = true;
            }
        }
        assert!(saw_b_release, "CLKB rising release Q arc is -type edge");
        assert!(saw_a_release, "CLKA falling release Q arc is -type edge");
        // Opted out, both fall back to plain combinational arcs.
        let tcl_forced = emit(&forced, ArcsTclOptions::default());
        assert_eq!(tcl_forced.matches("-type edge").count(), 0);
    }

    /// Two shapes that carry NO edge arc at all — neither a capture nor a release — even under default
    /// (on) classification: a gated (self-referencing) latch, whose enable's edge transmits nothing that
    /// changed while it was closed, and a two-latch DFF whose clock is never declared.
    const NON_COLLAPSIBLE: [&str; 2] = [
        r#"
[[cell]]
name = "GLAT"
inputs = ["CLK", "D"]
clock = ["CLK"]
[cell.outputs]
Q = "CLK*(D+Q) + !CLK*Q"
"#,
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

    #[test]
    fn non_collapsible_suite_emits_no_edge_type_with_or_without_the_flag() {
        // No block the cell states is an `edge` transition, whether the flag is left off (default
        // classification, a no-op on these shapes) or forced on.
        //
        // The switch suppresses the edge classification, "leaving every arc in its combinational form"
        // (`Cell::no_edge_collapse`), and the classification "never alters the exploration"
        // (`AnalysedCell::edge`). The one change it permits in a deck is an `edge` block coming out
        // `combinational`; with no `edge` block to begin with it permits none, so both runs state the same
        // events, each as often. They are compared by event because the firing a block is measured from
        // is the walk's own pick, which two analyses may make differently. The events themselves are
        // pinned by `non_collapsible_suite_states_its_transitions_and_hidden_toggles`.
        for src in NON_COLLAPSIBLE {
            let AnalysedPair { default, forced } = analyse_both(src);
            for cell in [&default, &forced] {
                if let Some(block) = stated(cell)
                    .into_iter()
                    .find(|block| matches!(block, Block::Edge(_)))
                {
                    panic!("{} states an edge block:\n{block}", cell.repr_name());
                }
            }
            assert_eq!(
                stated_events(&default),
                stated_events(&forced),
                "{} states the same events whether or not it opts out",
                default.repr_name()
            );
        }
    }

    /// What GLAT and UCDFF state at the defaults, read off their specs. Neither declares an async pin and
    /// UCDFF declares no clock, so every transition is `combinational`, and each event is stated by one
    /// general block.
    ///
    /// - GLAT, `Q = CLK*(D+Q) + !CLK*Q`: nothing drives `Q` low, so `Q` is known only once something has
    ///   driven it high, and from there no toggle moves it. The deck states no transition, and every
    ///   input edge as a hidden toggle.
    /// - UCDFF: `Q` follows `M` only while `CLK` is high and `M` follows `D` only while `CLK` is low, so
    ///   `Q` moves only on `CLK` rising into a master that differs from it, either way. Every input edge
    ///   also arrives with `Q` unmoved — `CLK` rising into a master equal to `Q`, `CLK` falling, `D` at
    ///   either level of `CLK` — so each is a hidden toggle too.
    #[test]
    fn non_collapsible_suite_states_its_transitions_and_hidden_toggles() {
        let toggle = |pin: &str, edge| {
            StatedEvent::Toggle(HiddenIdentity {
                pin: pin_edge(pin, edge),
            })
        };
        let q_on_clk_rise = |edge| {
            StatedEvent::Transition(TransitionIdentity::Combinational(TransitionEvent {
                output: pin_edge("Q", edge),
                related: pin_edge("CLK", Edge::Rise),
            }))
        };
        for src in NON_COLLAPSIBLE {
            let cell = analyse(src);
            let mut events: Vec<StatedEvent> = [Edge::Rise, Edge::Fall]
                .into_iter()
                .flat_map(|edge| [toggle("CLK", edge), toggle("D", edge)])
                .collect();
            match cell.repr_name().as_str() {
                "GLAT" => {}
                "UCDFF" => events.extend([Edge::Rise, Edge::Fall].map(q_on_clk_rise)),
                other => panic!("no expectation stated for {other}"),
            }
            let expected: HashMap<StatedEvent, usize> =
                events.into_iter().map(|e| (e, 1)).collect();
            assert_eq!(stated_events(&cell), expected, "{}", cell.repr_name());
        }
    }

    /// The exposed-master DFF: the behavioural pass recognises the slave `Q` as CAPTURING on CLK's rising
    /// edge, while the declared-output master `M` is a latch RELEASED by CLK's falling edge. The two
    /// categories are distinct internally but share the `-type edge` token, so both pins carry an edge
    /// arc -- `Q` on the rise, `M` on the fall.
    #[test]
    fn emdff_marks_only_the_slave_qs_clk_arc_edge_type() {
        let cell = analyse(
            r#"
[[cell]]
name = "EMDFF"
inputs = ["CLK", "D"]
clock = ["CLK"]
[cell.outputs]
Q = "CLK*M + !CLK*Q"
M = "!CLK*D + CLK*M"
"#,
        );
        assert!(!cell.edge.captures.is_empty());
        let tcl = emit(&cell, ArcsTclOptions::default());
        eprintln!("{tcl}");
        assert!(tcl.matches("-type edge").count() >= 1);
        assert!(
            cell.edge
                .labels
                .iter()
                .any(|l| l.output == "M" && l.clock.pin == "CLK" && l.clock.edge == Edge::Fall),
            "the exposed master opens on CLK's fall (an edge arc): {:?}",
            cell.edge.labels
        );
        // Vector order is {CLK D M Q} (inputs then outputs): CLK's own field is the
        // arc's edge on the related clock.
        let clk_field = |frag: &str| -> Option<String> {
            frag.lines()
                .find(|l| l.contains("-vector"))
                .and_then(|l| l.split('{').nth(1))
                .and_then(|v| v.split_whitespace().next())
                .map(str::to_string)
        };
        let (mut saw_q_capture, mut saw_m_release) = (false, false);
        for frag in arc_texts(&tcl) {
            if !frag.contains("-related_pin CLK") || frag.contains("-type hidden") {
                continue;
            }
            match (frag.contains("-pin Q \\"), clk_field(frag).as_deref()) {
                (true, Some("R")) => {
                    assert!(frag.contains("-type edge \\"), "Q capture: {frag}");
                    saw_q_capture = true;
                }
                (false, Some("F")) => {
                    assert!(frag.contains("-type edge \\"), "M release: {frag}");
                    saw_m_release = true;
                }
                _ => {}
            }
        }
        assert!(saw_q_capture, "Q's CLK-rise capture is -type edge");
        assert!(saw_m_release, "M's CLK-fall release is -type edge");
    }

    /// RDFF: a both-latch clear `R` that is ALSO declared a clock pin. R's assert arcs are a LEVEL
    /// action — `R=1` alone pins Q low, not a transition that holds independently of R's level — so R's
    /// arcs stay `-type combinational`, the same classification `SYNCR` (the same cell with R
    /// undeclared) gets. Declaring a level-acting pin a clock must never conjure an edge arc that isn't
    /// there.
    #[test]
    fn rdff_clock_declared_reset_arcs_stay_combinational() {
        let cell = analyse(
            r#"
[[cell]]
name = "RDFF"
inputs = ["CLK", "D", "R"]
clock = ["CLK", "R"]
[cell.internal]
M = "!R*(!CLK*D + CLK*M)"
[cell.outputs]
Q = "!R*(CLK*M + !CLK*Q)"
"#,
        );
        let tcl = emit(&cell, ArcsTclOptions::default());
        eprintln!("{tcl}");
        let (mut saw_r, mut saw_clk_edge) = (false, false);
        for frag in arc_texts(&tcl) {
            if !frag.contains("-pin Q") || frag.contains("-type hidden") {
                continue;
            }
            if frag.contains("-related_pin R") {
                assert!(
                    frag.contains("-type combinational \\"),
                    "R->Q is a level clear, not a release: {frag}"
                );
                saw_r = true;
            }
            if frag.contains("-related_pin CLK") {
                assert!(frag.contains("-type edge \\"), "CLK->Q capture: {frag}");
                saw_clk_edge = true;
            }
        }
        assert!(saw_r, "the R->Q clear arcs are emitted");
        assert!(saw_clk_edge, "the CLK->Q capture arcs are emitted");
    }

    /// An integrated clock gate: `GCLK` is a gated clock, not a latch output. `GCLK` acts by the level of
    /// CLK (`CLK*EL`) rather than holding a value independently of it, so its arcs stay `-type
    /// combinational` -- on both clock edges. The internal enable latch `EL` does have an edge arc of its
    /// own, but it drives no Liberty output, so no `-type edge` block is emitted.
    #[test]
    fn icg_gclk_arcs_stay_combinational() {
        let cell = analyse(
            r#"
[[cell]]
name = "ICG"
inputs = ["CLK", "EN"]
clock = ["CLK"]
[cell.internal]
EL = "!CLK*EN + CLK*EL"
[cell.outputs]
GCLK = "CLK*EL"
"#,
        );
        let tcl = emit(&cell, ArcsTclOptions::default());
        eprintln!("{tcl}");
        for frag in arc_texts(&tcl) {
            if frag.contains("-pin GCLK") && frag.contains("-related_pin CLK") {
                assert!(frag.contains("-type combinational \\"), "GCLK arc: {frag}");
            }
        }
        assert_eq!(tcl.matches("-type edge").count(), 0);
    }

    #[test]
    fn dff_opt_out_restores_combinational_type_via_either_switch() {
        // The two-latch DFF, opted out directly (`no_edge_collapse = true` in the TOML) and
        // opted out via the CLI-flag-equivalent blanket mutation over the whole spec: under either
        // switch the deck states no `-type edge` block and Q keeps its arcs.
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
        let direct = {
            let mut spec = crate::model::parse_spec(DFF).unwrap();
            spec.cells[0].no_edge_collapse = true;
            spec.cells.remove(0).analyse().unwrap()
        };
        let via_flag = {
            // Mirrors apply_overrides's blanket application of `--no-edge-collapse` over every cell.
            let mut spec = crate::model::parse_spec(DFF).unwrap();
            for c in &mut spec.cells {
                c.no_edge_collapse = true;
            }
            spec.cells.remove(0).analyse().unwrap()
        };

        let tcl_direct = emit(&direct, ArcsTclOptions::default());
        let tcl_via_flag = emit(&via_flag, ArcsTclOptions::default());
        for tcl in [&tcl_direct, &tcl_via_flag] {
            assert_eq!(tcl.matches("-type edge").count(), 0);
            assert!(tcl.contains("-pin Q"));
        }
    }

    #[test]
    fn a_masked_arc_is_reported_with_the_state_no_column_carries() {
        // Two clocks over one unexposed master latch: a D toggle settles at M=0 and at M=1 leaving every
        // output where it was, so both firings render the same hidden block — `-ic` and `-vector` reach
        // only the pins, and M is not among them. One block comes out; the other is reported, naming the
        // state that would have told them apart.
        let cell = analyse(
            r#"
[[cell]]
name = "MCDFF"
inputs = ["CLKA", "CLKB", "D"]
clock = ["CLKA", "CLKB"]
when = "hidden"
[cell.internal]
M = "!CLKA*D + CLKA*M"
[cell.outputs]
Q = "CLKB*M + !CLKB*Q"
"#,
        );
        let rendered = cell_arcs(&cell, ArcsTclOptions::default());
        let tcl = deck(&rendered);
        assert!(
            !rendered.conflations.is_empty(),
            "the fixture masks arcs:\n{tcl}"
        );
        // Two kinds are reportable on this fixture: the toggle whose state no column carries, and the
        // rest states of the same unexposed M. A masked transition or constraint here would be a defect,
        // so every entry is checked against that pair before the toggle-specific claims below.
        for m in &rendered.conflations {
            assert!(
                matches!(m.block, Block::Hidden(_)) || is_leakage(&m.block),
                "the fixture reports only toggles and rest states: {m:?}"
            );
        }
        // The toggle conflation is this test's subject; the leakage side is covered by
        // unexposed_latches_conflate_into_one_masked_leakage_block.
        /// One masked toggle the report names: the conflation entry and the toggled pin its hidden block states.
        struct MaskedToggle<'a> {
            report: &'a Conflation,
            pin: &'a PinEdge,
        }
        let toggles: Vec<MaskedToggle> = rendered
            .conflations
            .iter()
            .filter_map(|m| match &m.block {
                Block::Hidden(t) => Some(MaskedToggle {
                    report: m,
                    pin: &t.pin,
                }),
                _ => None,
            })
            .collect();
        assert!(!toggles.is_empty(), "the fixture masks a toggle:\n{tcl}");
        for t in &toggles {
            // The report names the toggle in full, beside the kind selected above: every state the block
            // conflates is one firing of exactly the toggle its pins name, and pins naming some other
            // toggle name no firing of this cell.
            for s in &t.report.states {
                let firings = cell
                    .arc_view()
                    .hidden_arcs
                    .iter()
                    .filter(|h| h.start == *s && h.pin == *t.pin)
                    .count();
                assert_eq!(
                    firings, 1,
                    "each conflated state is one firing of the toggle the report names: {:?}",
                    t.report
                );
            }
            assert!(
                t.report.states.len() > 1,
                "only a block covering several states is reported: {:?}",
                t.report
            );
            // The report is read by comparing the states: each fixes M, and they are distinct — that
            // difference IS the node to expose.
            let distinct: HashSet<&Minterm<Symbol>> = t.report.states.iter().collect();
            assert_eq!(
                distinct.len(),
                t.report.states.len(),
                "the states a block conflates are distinct: {:?}",
                t.report
            );
            for s in &t.report.states {
                assert!(
                    s.value_of("M").is_some(),
                    "each state fixes the node no column carries: {:?}",
                    t.report
                );
            }
        }

        // What did come out states each block once.
        let blocks: Vec<&str> = tcl
            .split("\n\n")
            .filter(|b| b.trim_start().starts_with("define_arc"))
            .collect();
        let distinct: HashSet<&&str> = blocks.iter().collect();
        assert_eq!(
            blocks.len(),
            distinct.len(),
            "a cell states each block once:\n{tcl}"
        );
    }

    // ---- Class selection at the value level: which blocks carry a condition, and which stay put ----

    /// What a `-when` assertion reads off one MEASURED block — a `define_arc` under any of its nine
    /// `-type`s: the condition the block was characterised under, and the columns it drives. A
    /// `define_leakage` measures nothing and its condition is the whole of what it states rather than an
    /// option on top, so it has no reading here.
    struct Measured<'a> {
        when: Option<&'a Condition>,
        columns: &'a [Column],
    }

    /// The measured reading of `block`, or `None` for a `define_leakage` in either of its two forms.
    fn measured(block: &Block) -> Option<Measured<'_>> {
        match block {
            Block::Async(t) | Block::Edge(t) | Block::Combinational(t) => Some(Measured {
                when: t.when.as_ref(),
                columns: &t.columns,
            }),
            Block::Hidden(t) => Some(Measured {
                when: t.when.as_ref(),
                columns: &t.columns,
            }),
            Block::Setup(s) | Block::Hold(s) | Block::NonSeqSetup(s) | Block::NonSeqHold(s) => {
                Some(Measured {
                    when: s.when.as_ref(),
                    columns: &s.columns,
                })
            }
            Block::MinPulseWidth(p) => Some(Measured {
                when: p.when.as_ref(),
                columns: &p.columns,
            }),
            Block::LeakageHeld(_) | Block::LeakageResting(_) => None,
        }
    }

    /// The transition `block` measures, or `None` where it measures none — a hidden toggle, a constraint
    /// or a rest state.
    fn transition_of(block: &Block) -> Option<&Transition> {
        match block {
            Block::Async(t) | Block::Edge(t) | Block::Combinational(t) => Some(t),
            _ => None,
        }
    }

    /// One transition a block states: the variant it came out under — Liberate's `-type`, which the
    /// variant IS — and the two pin edges the measurement runs between. Two blocks agreeing on all
    /// three are one transition stated twice.
    #[derive(PartialEq, Eq, Hash)]
    struct EmittedTransition {
        kind: std::mem::Discriminant<Block>,
        related: PinEdge,
        output: PinEdge,
    }

    impl EmittedTransition {
        /// The transition `block` states, or `None` where it states none.
        fn of(block: &Block) -> Option<Self> {
            let t = transition_of(block)?;
            Some(EmittedTransition {
                kind: std::mem::discriminant(block),
                related: t.related.clone(),
                output: t.output.clone(),
            })
        }
    }

    /// The event a `define_arc` block states, under the identity the emitter states one general block
    /// for: a transition by its [`TransitionIdentity`] — its kind and its two pin edges — and a hidden
    /// toggle by its [`HiddenIdentity`]. The block's held levels and `-ic` are left out: they name the
    /// firing the analysis measured, and which firing represents an event is the walk's free choice.
    #[derive(Debug, PartialEq, Eq, Hash)]
    enum StatedEvent {
        Transition(TransitionIdentity),
        Toggle(HiddenIdentity),
    }

    /// Every event `cell` states at the emitter's defaults, with how many blocks state it. A
    /// `define_leakage` states no event and is passed over. A constraint arc is stated only for a pin the
    /// spec selects, and the cells read here select none, so one fails the test rather than going
    /// uncounted.
    fn stated_events(cell: &AnalysedCell) -> HashMap<StatedEvent, usize> {
        let event = |t: &Transition| TransitionEvent {
            output: t.output.clone(),
            related: t.related.clone(),
        };
        let mut events = HashMap::new();
        for block in stated(cell) {
            let stated = match &block {
                Block::Async(t) => StatedEvent::Transition(TransitionIdentity::Async(event(t))),
                Block::Edge(t) => StatedEvent::Transition(TransitionIdentity::Edge(event(t))),
                Block::Combinational(t) => {
                    StatedEvent::Transition(TransitionIdentity::Combinational(event(t)))
                }
                Block::Hidden(t) => StatedEvent::Toggle(HiddenIdentity { pin: t.pin.clone() }),
                Block::LeakageHeld(_) | Block::LeakageResting(_) => continue,
                Block::Setup(_)
                | Block::Hold(_)
                | Block::NonSeqSetup(_)
                | Block::NonSeqHold(_)
                | Block::MinPulseWidth(_) => panic!(
                    "{} selects no constraint pin, yet states:\n{block}",
                    cell.repr_name()
                ),
            };
            *events.entry(stated).or_insert(0) += 1;
        }
        events
    }

    /// The blocks `cell` states at the emitter's defaults, under whatever class selection its own `when`
    /// set carries, in no particular order. Re-emitting ONE analysed cell under several selections is
    /// what the tests below compare: given one [`AnalysedCell`], `cell_arcs` states the same blocks
    /// whatever order it lists them in, so a full-block comparison across those emissions holds, where
    /// two separate analyses may legitimately pick different representatives.
    fn stated(cell: &AnalysedCell) -> Vec<Block> {
        cell_arcs(cell, ArcsTclOptions::default()).blocks
    }

    /// The pin edge `name` makes, for reading a block's `related`/`output` against.
    fn pin_edge(name: &str, edge: Edge) -> PinEdge {
        PinEdge {
            pin: Symbol::from(name),
            edge,
        }
    }

    /// The values `columns` drive, in `-pinlist` order — the `-vector` as the block holds it.
    fn column_values(columns: &[Column]) -> Vec<VectorValue> {
        columns.iter().map(|c| c.value).collect()
    }

    /// The column a measured block carries for `name`.
    fn column_named<'a>(block: &'a Block, name: &str) -> &'a Column {
        measured(block)
            .unwrap_or_else(|| panic!("a measured block carries columns:\n{block}"))
            .columns
            .iter()
            .find(|c| c.name.as_str() == name)
            .unwrap_or_else(|| panic!("the block carries a {name} column:\n{block}"))
    }

    /// The default run states ONE unconditioned block per transition — a related pin's edge driving an
    /// output pin's edge under one `-type` — however many side-input contexts the transition was measured
    /// from. `OA22` fires its `A`-rise → `Y`-rise transition from three of them; one block comes out.
    #[test]
    fn default_run_emits_one_general_block_per_transition() {
        let cell = analyse(OA22);
        let blocks = stated(&cell);
        for block in blocks.iter().filter(|b| !matches!(b, Block::Hidden(_))) {
            if let Some(m) = measured(block) {
                assert!(
                    m.when.is_none(),
                    "the default run conditions nothing:\n{block}"
                );
            }
        }

        let mut seen: HashSet<EmittedTransition> = HashSet::new();
        for block in &blocks {
            let Some(key) = EmittedTransition::of(block) else {
                continue;
            };
            assert!(seen.insert(key), "a transition is stated twice:\n{block}");
        }
        assert!(!seen.is_empty(), "OA22 states transition arcs");
        assert!(
            blocks.iter().any(|b| matches!(b, Block::Combinational(t)
                if t.related == pin_edge("A", Edge::Rise) && t.output == pin_edge("Y", Edge::Rise))),
            "the A-rise → Y-rise transition is stated"
        );
    }

    #[test]
    fn default_run_emits_no_arc_when_lines() {
        let cell = analyse(TWO);
        let default = stated(&cell);
        for block in &default {
            if let Some(m) = measured(block) {
                assert!(
                    m.when.is_none(),
                    "the default run conditions nothing:\n{block}"
                );
            }
        }
        // The loop asserts nothing of a deck with no measured block; `Y = A` makes the deck state one.
        assert!(
            default.iter().any(|b| matches!(b, Block::Combinational(t)
                if t.related == pin_edge("A", Edge::Rise) && t.output == pin_edge("Y", Edge::Rise))),
            "Y = A states the A-rise → Y-rise transition"
        );
    }

    #[test]
    fn bare_when_emits_arc_when_lines() {
        let mut cell = analyse(TWO);
        cell.when = ArcClasses::ALL;
        let selected = stated(&cell);
        assert!(
            selected
                .iter()
                .filter_map(measured)
                .any(|m| m.when.is_some()),
            "selecting every class conditions some block"
        );
        // The general arcs stay put: whatever the selection conditions, the unconditioned layer is
        // still one block per transition the cell derives and one per hidden event.
        let transitions: HashSet<_> = cell
            .arcs
            .iter()
            .map(|a| TransitionIdentity::of(&cell, a))
            .collect();
        let events: HashSet<_> = cell.hidden_arcs.iter().map(HiddenIdentity::of).collect();
        assert_eq!(
            selected
                .iter()
                .filter(|b| transition_of(b).is_some_and(|t| t.when.is_none()))
                .count(),
            transitions.len(),
            "one general block per transition"
        );
        assert_eq!(
            selected
                .iter()
                .filter(|b| matches!(b, Block::Hidden(t) if t.when.is_none()))
                .count(),
            events.len(),
            "one general block per hidden event"
        );
        // A conditioned block characterises an arc the general layer states: the selection adds a
        // conditioned copy of a block, never one the general pass has no counterpart for.
        let general_transitions: HashSet<EmittedTransition> = selected
            .iter()
            .filter(|b| transition_of(b).is_some_and(|t| t.when.is_none()))
            .filter_map(EmittedTransition::of)
            .collect();
        let general_events: HashSet<PinEdge> = selected
            .iter()
            .filter_map(|b| match b {
                Block::Hidden(t) if t.when.is_none() => Some(t.pin.clone()),
                _ => None,
            })
            .collect();
        for block in &selected {
            if transition_of(block).is_some_and(|t| t.when.is_some()) {
                let key = EmittedTransition::of(block).expect("a transition block states one");
                assert!(
                    general_transitions.contains(&key),
                    "a conditioned block states a transition the general layer does not:\n{block}"
                );
            }
            if let Block::Hidden(t) = block {
                assert!(
                    t.when.is_none() || general_events.contains(&t.pin),
                    "a conditioned block states a hidden event the general layer does not:\n{block}"
                );
            }
        }
    }

    #[test]
    fn when_hidden_emits_only_hidden_when_lines() {
        let mut cell = analyse(TWO);
        cell.when = [ArcClass::Hidden].into_iter().collect();
        let selected = stated(&cell);
        let events: HashSet<_> = cell.hidden_arcs.iter().map(HiddenIdentity::of).collect();
        let conditioned = |blocks: &[Block]| {
            blocks
                .iter()
                .filter(|b| matches!(b, Block::Hidden(t) if t.when.is_some()))
                .count()
        };
        let general = |blocks: &[Block]| {
            blocks
                .iter()
                .filter(|b| matches!(b, Block::Hidden(t) if t.when.is_none()))
                .count()
        };
        assert!(
            conditioned(&selected) >= 1,
            "the hidden class carries its conditions"
        );
        assert_eq!(
            general(&selected),
            events.len(),
            "one general hidden block per hidden event"
        );
        for block in selected.iter().filter(|b| !matches!(b, Block::Hidden(_))) {
            if let Some(m) = measured(block) {
                assert!(
                    m.when.is_none(),
                    "only the selected class is conditioned:\n{block}"
                );
            }
        }
    }

    #[test]
    fn when_transition_emits_only_transition_when_lines() {
        let mut cell = analyse(TWO);
        cell.when = [ArcClass::Transition].into_iter().collect();
        let selected = stated(&cell);
        let transitions: HashSet<_> = cell
            .arcs
            .iter()
            .map(|a| TransitionIdentity::of(&cell, a))
            .collect();
        let conditioned = |blocks: &[Block]| {
            blocks
                .iter()
                .filter_map(transition_of)
                .filter(|t| t.when.is_some())
                .count()
        };
        let general = |blocks: &[Block]| {
            blocks
                .iter()
                .filter_map(transition_of)
                .filter(|t| t.when.is_none())
                .count()
        };
        assert!(
            conditioned(&selected) >= 1,
            "the transition class carries its conditions"
        );
        assert_eq!(
            general(&selected),
            transitions.len(),
            "one general block per transition"
        );
        for block in selected.iter().filter(|b| transition_of(b).is_none()) {
            if let Some(m) = measured(block) {
                assert!(
                    m.when.is_none(),
                    "only the selected class is conditioned:\n{block}"
                );
            }
        }
    }

    /// The blanket selection selects the constraint class too, but a cell that opts into no constraint
    /// arcs has nothing there to condition: no constraint block of any kind is stated.
    #[test]
    fn all_selection_adds_no_constraint_blocks_without_the_opt_in() {
        let mut cell = analyse(TWO);
        cell.when = ArcClasses::ALL;
        let blocks = stated(&cell);
        assert!(!blocks.is_empty(), "TWO states blocks");
        for block in &blocks {
            assert!(
                !matches!(
                    block,
                    Block::Setup(_)
                        | Block::Hold(_)
                        | Block::NonSeqSetup(_)
                        | Block::NonSeqHold(_)
                        | Block::MinPulseWidth(_)
                ),
                "a cell opting into no constraint arcs states no constraint block:\n{block}"
            );
        }
    }

    /// With the transition class selected, the arc that is also its transition's general representative
    /// is stated twice — once bare, once carrying its own condition — so one `-vector` comes out under
    /// two blocks. `TWO`'s related pin is not its only input, so that representative renders a condition
    /// rather than being skipped for want of one.
    #[test]
    fn when_transition_duplicates_a_vector_with_and_without_when() {
        let mut cell = analyse(TWO);
        cell.when = [ArcClass::Transition].into_iter().collect();
        let blocks = stated(&cell);
        let (conditioned, general): (Vec<&Transition>, Vec<&Transition>) = blocks
            .iter()
            .filter_map(transition_of)
            .partition(|t| t.when.is_some());
        assert!(
            conditioned.iter().any(|c| general
                .iter()
                .any(|g| column_values(&g.columns) == column_values(&c.columns))),
            "one transition -vector is stated both with and without its condition"
        );
    }

    /// [`when_transition_duplicates_a_vector_with_and_without_when`] for the hidden class.
    #[test]
    fn when_hidden_duplicates_a_vector_with_and_without_when() {
        let mut cell = analyse(TWO);
        cell.when = [ArcClass::Hidden].into_iter().collect();
        let blocks = stated(&cell);
        let (conditioned, general): (Vec<&Toggle>, Vec<&Toggle>) = blocks
            .iter()
            .filter_map(|b| match b {
                Block::Hidden(t) => Some(t),
                _ => None,
            })
            .partition(|t| t.when.is_some());
        assert!(
            conditioned.iter().any(|c| general
                .iter()
                .any(|g| column_values(&g.columns) == column_values(&c.columns))),
            "one hidden -vector is stated both with and without its condition"
        );
    }

    /// A 3-cell spec whose every cell holds state — a C-element, a mutual-exclusion element and a
    /// master-slave DFF — each naming the voltages its `-ic` columns start at and opting into constraint
    /// arcs, so one spec reaches every `-ic` emission site under overridden levels. A level is a Tcl
    /// value fragment written verbatim, so `$VDDH` reaches Liberate as a variable reference.
    const MULTI_LEVELS: &str = r#"
[[cell]]
name = "C2"
inputs = ["A", "B"]
constraint_arcs = true
logic_low = "GND"
logic_high = "$VDDH"
[cell.outputs]
Q = "A*B + Q*(A+B)"

[[cell]]
name = "MUT"
inputs = ["A", "B"]
constraint_arcs = true
logic_low = "GND"
logic_high = "$VDDH"
[cell.outputs]
Qa = "!Qb * A"
Qb = "!Qa * B"

[[cell]]
name = "DFF"
inputs = ["CLK", "D"]
clock = ["CLK"]
constraint_arcs = true
logic_low = "GND"
logic_high = "$VDDH"
[cell.internal]
M = "!CLK*D + CLK*M"
[cell.outputs]
Q = "CLK*M + !CLK*Q"
"#;

    #[test]
    fn logic_level_overrides_reach_the_ic_lines() {
        // Every cell of the spec has blocks starting where it holds a value, so it states
        // start voltages, and the two overrides are the only ones it can hold.
        for spec in &parse_spec(MULTI_LEVELS).unwrap().cells {
            let cell = spec.analyse().unwrap();
            let blocks = stated(&cell);
            let mut columns = 0;
            for block in &blocks {
                let Some(m) = measured(block) else { continue };
                for column in m.columns {
                    let Some(IcColumn(level)) = &column.ic else {
                        continue;
                    };
                    assert!(
                        level == "GND" || level == "$VDDH",
                        "the overrides are the only start voltages, got {level:?} in:\n{block}"
                    );
                    columns += 1;
                }
            }
            assert!(columns > 0, "the cell states start voltages");
        }
    }

    /// [`MCDFF_EXPOSED`] with whatever cell-level keys `extra` adds. `M` is no pin of the cell, so the arcs
    /// are the only place its behaviour is stated: a `-pinlist` column of its own, the voltage `-ic`
    /// starts it at, and the value `-vector` leaves it at.
    fn exposed(extra: &str) -> String {
        MCDFF_EXPOSED.replace("when = true\n", &format!("when = true\n{extra}"))
    }

    /// The master's column in every block of [`exposed`] that opens the slave onto a master held high
    /// behind `CLKA`, driving `Q` up.
    fn released_masters(blocks: &[Block]) -> Vec<&Column> {
        blocks
            .iter()
            .filter(|b| {
                transition_of(b).is_some_and(|t| {
                    t.related == pin_edge("CLKB", Edge::Rise)
                        && t.output == pin_edge("Q", Edge::Rise)
                        && column_named(b, "CLKA").value == VectorValue::High
                })
            })
            .map(|b| column_named(b, "M"))
            .collect()
    }

    #[test]
    fn an_exposed_internal_node_reaches_the_pinlist_vector_and_ic() {
        // The vector never forces a node the cell drives, so the held master's column is left unstated and
        // `-ic` gives it its own start voltage. `logic_high` renames the high level, and the master's start
        // is written in the new name.
        for (extra, high) in [("", "$VDD"), ("logic_high = \"$VDDH\"\n", "$VDDH")] {
            let cell = analyse(&exposed(extra));
            let blocks = stated(&cell);
            let masters = released_masters(&blocks);
            assert!(!masters.is_empty(), "CLKB drives Q up off the held master");
            for m in masters {
                assert_eq!(m.value, VectorValue::Unstated);
                assert_eq!(m.ic, Some(IcColumn(high.to_owned())));
            }
            let voltages: HashSet<&str> = blocks
                .iter()
                .filter_map(measured)
                .flat_map(|m| m.columns)
                .filter_map(|c| c.ic.as_ref().map(|IcColumn(level)| level.as_str()))
                .collect();
            assert_eq!(voltages, HashSet::from(["0", high]), "one name per level");
        }
    }
}
