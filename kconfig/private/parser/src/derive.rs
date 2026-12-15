//! The symbols that follow labeled ones.
//!
//! A labeled symbol's value is a build setting's, known only to the build,
//! so a symbol calculated from it is one the build has to select: the tree
//! is calculated for the values the labeled symbols can have, each as
//! `conf` would for a tree where they default to those values, and a symbol
//! whose result differs gets a case per value.
//!
//! A `bool` or a `tristate` has two or three values. An `int` or a `hex`
//! has any number, and is followed through the comparisons the tree makes
//! of it with numbers (`GCC_VERSION >= 110000`): those cut its values into
//! ranges within which no comparison changes, and one value of each range
//! stands for it. Anything else made of a labeled `int`, `hex` or `string`
//! (its value as another symbol's default, a comparison with a symbol) has
//! no finite set of cases and is an error.
//!
//! Which labeled symbols a symbol can follow is read from the definitions
//! (`Symbol::refs`), so that each is calculated for the combinations of its
//! own inputs only, not of every labeled symbol of the tree.

use std::collections::{BTreeMap, BTreeSet};

use crate::parser::{self, Kconfig, Symbol};
use crate::settings::{location, rule_of, value_text};

/// How many combinations of its inputs' values one symbol is calculated
/// for.
const MAX_COMBINATIONS: usize = 1024;

/// How many random assignments of every input the result is checked with.
const SAMPLES: usize = 16;

/// The values a labeled symbol can have.
#[derive(Clone, Debug, PartialEq)]
pub enum Domain {
    /// A `bool` or a `tristate`: these, as a `.config` writes them.
    Values(Vec<&'static [u8]>),
    /// An `int` or a `hex`: any number.
    Number { hex: bool },
}

/// A labeled symbol whose value others are calculated from.
#[derive(Clone, Debug)]
pub struct Input {
    /// The symbol's name, without `CONFIG_`.
    pub name: Vec<u8>,
    pub domain: Domain,
}

/// An input as one symbol follows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Dim {
    /// An index of `Derivation::inputs`.
    pub input: usize,
    /// For a number, the values where the symbol changes, ascending: `n`
    /// cuts make `n + 1` ranges, the first below `cuts[0]` and range `r`
    /// from `cuts[r - 1]` up to `cuts[r]`. Empty for a `bool` or `tristate`.
    pub cuts: Vec<i64>,
}

/// A symbol whose value follows labeled ones.
#[derive(Clone, Debug, PartialEq)]
pub struct Derived {
    pub dims: Vec<Dim>,
    /// For every combination of the dims, an index of `Domain::Values` or
    /// of the ranges of `Dim::cuts` each, the symbol's result. Without
    /// dims, the one result the symbol has whatever the inputs are.
    pub cases: Vec<(Vec<usize>, Case)>,
}

/// What a combination of values makes of a symbol.
#[derive(Clone, Debug, PartialEq)]
pub struct Case {
    /// Whether the configuration gives the symbol a value, as
    /// `Setting::written`.
    pub written: bool,
    /// The value as a `.config` writes it; empty for a written `int`
    /// without one (`Setting::empty`).
    pub value: Vec<u8>,
}

/// The symbols that follow labeled ones, by name without `CONFIG_`.
#[derive(Clone, Debug, Default)]
pub struct Derivation {
    pub inputs: Vec<Input>,
    pub derived: BTreeMap<Vec<u8>, Derived>,
}

/// Something a symbol's value turns on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Fact {
    /// The value of a `bool` or `tristate` input.
    Full(usize),
    /// Whether a number input is at least this.
    Cut(usize, i64),
}

impl Fact {
    fn input(&self) -> usize {
        match *self {
            Fact::Full(i) | Fact::Cut(i, _) => i,
        }
    }
}

/// A labeled symbol of the tree.
#[derive(Clone, Copy)]
enum Label {
    Input(usize),
    /// A `string`, which nothing can follow.
    Text,
}

// The `kconfig_ref_op` of shim.h.
const REF_VALUE: i32 = 1;
const REF_EQUAL: i32 = 2;
const REF_UNEQUAL: i32 = 3;
const REF_LTH: i32 = 4;
const REF_LEQ: i32 = 5;
const REF_GTH: i32 = 6;
const REF_GEQ: i32 = 7;

/// A constant of an expression as the parser reads it against a number:
/// `strtoll` with base 0, the whole text.
fn constant(text: &[u8]) -> Option<i64> {
    let text = std::str::from_utf8(text).ok()?;
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let (radix, digits) = if let Some(hex) = digits
        .strip_prefix("0x")
        .or_else(|| digits.strip_prefix("0X"))
    {
        (16, hex)
    } else if digits.len() > 1 && digits.starts_with('0') {
        (8, &digits[1..])
    } else {
        (10, digits)
    };
    if digits.is_empty() || digits.starts_with(['+', '-']) {
        return None;
    }
    let value = i64::from_str_radix(digits, radix).ok()?;
    Some(if negative { -value } else { value })
}

/// The comparison with its sides swapped.
fn mirrored(op: i32) -> i32 {
    match op {
        REF_LTH => REF_GTH,
        REF_LEQ => REF_GEQ,
        REF_GTH => REF_LTH,
        REF_GEQ => REF_LEQ,
        other => other,
    }
}

/// The values where `input op number` changes: it is one thing below a cut
/// and another from it up.
fn cuts_of(op: i32, number: i64) -> Vec<i64> {
    let above = number.checked_add(1);
    match op {
        REF_GEQ | REF_LTH => vec![number],
        REF_GTH | REF_LEQ => above.into_iter().collect(),
        REF_EQUAL | REF_UNEQUAL => std::iter::once(number).chain(above).collect(),
        _ => Vec::new(),
    }
}

/// The value that stands for range `region` of `cuts`.
fn representative(cuts: &[i64], region: usize) -> i64 {
    match region {
        0 => cuts.first().map_or(0, |c| c.saturating_sub(1)),
        r => cuts[r - 1],
    }
}

/// The range of `cuts` that `value` is in.
fn region_of(cuts: &[i64], value: i64) -> usize {
    cuts.iter().filter(|&&c| value >= c).count()
}

fn number_text(value: i64, hex: bool) -> Vec<u8> {
    if hex {
        format!("0x{value:x}").into_bytes()
    } else {
        value.to_string().into_bytes()
    }
}

fn display(sym: &Symbol, srctree: &[u8]) -> String {
    let name = sym.name();
    let at = location(sym, srctree);
    match (name.is_empty(), at.is_empty()) {
        (true, _) => format!("a choice ({at})"),
        (false, true) => format!("CONFIG_{}", String::from_utf8_lossy(&name)),
        (false, false) => format!("CONFIG_{} ({at})", String::from_utf8_lossy(&name)),
    }
}

/// The definitions of the tree as what each symbol is calculated from.
struct Graph {
    nodes: Vec<Symbol>,
    /// The facts a symbol's own definition turns on, by node.
    direct: Vec<BTreeSet<Fact>>,
    /// The nodes whose definition names a node.
    dependents: Vec<Vec<usize>>,
    /// The node of a symbol, by `Symbol::id`.
    index: BTreeMap<usize, usize>,
}

impl Graph {
    fn node(&mut self, sym: &Symbol, pending: &mut Vec<Symbol>) -> usize {
        if let Some(&n) = self.index.get(&sym.id()) {
            return n;
        }
        let n = self.direct.len();
        self.index.insert(sym.id(), n);
        self.nodes.push(*sym);
        self.direct.push(BTreeSet::new());
        self.dependents.push(Vec::new());
        pending.push(*sym);
        n
    }
}

/// The state of the inputs as the tree was last calculated: an index of
/// `Domain::Values`, or a number.
type Assignment = Vec<i64>;

struct Inputs<'a> {
    inputs: &'a [Input],
    syms: &'a [Symbol],
    current: Vec<Option<i64>>,
}

impl Inputs<'_> {
    /// Give the inputs the values of `wanted`, where they differ.
    fn assign(&mut self, wanted: &Assignment) -> Result<(), String> {
        for (i, &value) in wanted.iter().enumerate() {
            if self.current[i] == Some(value) {
                continue;
            }
            let text = match &self.inputs[i].domain {
                Domain::Values(values) => values[value as usize].to_vec(),
                Domain::Number { hex } => number_text(value, *hex),
            };
            self.syms[i].set_default(&text)?;
            self.current[i] = Some(value);
        }
        Ok(())
    }
}

/// A fixed sequence that is random enough to pick samples with.
struct Sequence(u64);

impl Sequence {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

/// Find the symbols whose value depends on a labeled one, with their value
/// for each case of it. The configuration is as it was afterwards.
/// `srctree` is the parser's, for the names of files.
pub fn derive_settings(
    kconf: &mut Kconfig,
    labeled: &BTreeSet<Vec<u8>>,
    srctree: &[u8],
) -> Result<Derivation, String> {
    // Most repositories label nothing, and walk no symbol for it.
    if labeled.is_empty() {
        return Ok(Derivation::default());
    }
    let syms: Vec<(Symbol, &'static str)> = kconf
        .unique_defined_syms()
        .into_iter()
        .filter_map(|sym| rule_of(sym.orig_type()).map(|rule| (sym, rule)))
        .collect();

    let mut inputs = Vec::new();
    let mut input_syms = Vec::new();
    let mut labels: BTreeMap<usize, Label> = BTreeMap::new();
    for (sym, _) in &syms {
        let mut config_name = b"CONFIG_".to_vec();
        config_name.extend_from_slice(&sym.name());
        if !labeled.contains(&config_name) {
            continue;
        }
        let domain = match sym.orig_type() {
            parser::BOOL => Domain::Values(vec![b"y", b"n"]),
            parser::TRISTATE => Domain::Values(vec![b"y", b"m", b"n"]),
            parser::INT => Domain::Number { hex: false },
            parser::HEX => Domain::Number { hex: true },
            _ => {
                labels.insert(sym.id(), Label::Text);
                continue;
            }
        };
        labels.insert(sym.id(), Label::Input(inputs.len()));
        inputs.push(Input {
            name: sym.name(),
            domain,
        });
        input_syms.push(*sym);
    }
    if labels.is_empty() {
        return Ok(Derivation::default());
    }
    let input_name = |i: usize| format!("CONFIG_{}", String::from_utf8_lossy(&inputs[i].name));

    let case_of = |kconf: &Kconfig, s: usize| {
        let (sym, rule) = &syms[s];
        let written = kconf.written(sym);
        Case {
            written,
            value: value_text(sym, rule, written),
        }
    };
    // What the tree makes of every symbol as it is, which holds for the
    // ones that follow nothing.
    let original: Vec<Case> = (0..syms.len()).map(|s| case_of(kconf, s)).collect();

    // From here the inputs have the values tried on them, in place of
    // their defaults and under their own dependencies: the definitions are
    // read as the tree is calculated with them.
    for sym in &input_syms {
        sym.save_defaults();
    }
    let base: Assignment = vec![0; inputs.len()];
    let mut state = Inputs {
        inputs: &inputs,
        syms: &input_syms,
        current: vec![None; inputs.len()],
    };
    if let Err(e) = state.assign(&base).and_then(|()| kconf.calculate()) {
        kconf.restore_defaults();
        kconf.calculate()?;
        return Err(e);
    }

    // What every symbol is calculated from, by the definitions alone.
    let mut graph = Graph {
        direct: Vec::new(),
        dependents: Vec::new(),
        index: BTreeMap::new(),
        nodes: Vec::new(),
    };
    let mut pending = Vec::new();
    for (sym, _) in &syms {
        graph.node(sym, &mut pending);
    }
    while let Some(sym) = pending.pop() {
        let n = graph.index[&sym.id()];
        for r in sym.refs() {
            for used in std::iter::once(r.left).chain(r.right) {
                if !used.is_const() {
                    let from = graph.node(&used, &mut pending);
                    graph.dependents[from].push(n);
                }
            }
        }
    }

    // The symbols that vary with the labeled ones, as the tree is
    // configured: one whose definition turns on a varying symbol where no
    // other symbol decides the term (`n && X` is `n`). The rest are what
    // the tree calculated whatever the build settings are.
    let mut varying = vec![false; graph.nodes.len()];
    let mut recheck = Vec::new();
    for sym in graph.nodes.clone() {
        if labels.contains_key(&sym.id()) {
            let n = graph.index[&sym.id()];
            sym.set_varying();
            varying[n] = true;
            recheck.extend(graph.dependents[n].iter().copied());
        }
    }
    while let Some(n) = recheck.pop() {
        if varying[n] || graph.nodes[n].live_refs().is_empty() {
            continue;
        }
        graph.nodes[n].set_varying();
        varying[n] = true;
        recheck.extend(graph.dependents[n].iter().copied());
    }

    // What each varying symbol turns on: facts of the labeled symbols, and
    // other varying symbols.
    let mut live: Vec<Vec<usize>> = vec![Vec::new(); graph.nodes.len()];
    let mut problems = BTreeSet::new();
    for n in 0..graph.nodes.len() {
        let sym = graph.nodes[n];
        if !varying[n] {
            continue;
        }
        // A labeled symbol is its build setting's value where its own
        // dependencies hold, so what follows it follows those too.
        match labels.get(&sym.id()) {
            Some(&Label::Input(i)) if matches!(inputs[i].domain, Domain::Values(_)) => {
                graph.direct[n].insert(Fact::Full(i));
            }
            Some(Label::Text) => continue,
            _ => {}
        }
        for r in sym.live_refs() {
            let number = |s: &Symbol| match labels.get(&s.id()) {
                Some(&Label::Input(i)) if matches!(inputs[i].domain, Domain::Number { .. }) => {
                    Some(i)
                }
                _ => None,
            };
            let compared = match r.right {
                Some(right) if r.op >= REF_EQUAL => match (number(&r.left), number(&right)) {
                    (Some(i), None) => Some((i, r.op, right)),
                    (None, Some(i)) => Some((i, mirrored(r.op), r.left)),
                    (Some(i), Some(_)) => {
                        problems.insert(format!(
                            "  - {} compares {} with {}",
                            display(&sym, srctree),
                            input_name(i),
                            display(&right, srctree),
                        ));
                        continue;
                    }
                    (None, None) => None,
                },
                _ => None,
            };
            if let Some((i, op, other)) = compared {
                let hex = inputs[i].domain == Domain::Number { hex: true };
                match constant(&other.name()).filter(|_| other.is_const()) {
                    Some(c) => {
                        for cut in cuts_of(op, c) {
                            // A hex is never below zero.
                            if !hex || cut > 0 {
                                graph.direct[n].insert(Fact::Cut(i, cut));
                            }
                        }
                        live[graph.index[&input_syms[i].id()]].push(n);
                    }
                    None => {
                        problems.insert(format!(
                            "  - {} compares {} with {}, which is no number",
                            display(&sym, srctree),
                            input_name(i),
                            if other.is_const() {
                                format!("\"{}\"", String::from_utf8_lossy(&other.name()))
                            } else {
                                display(&other, srctree)
                            },
                        ));
                    }
                }
                continue;
            }
            for used in std::iter::once(r.left).chain(r.right) {
                match labels.get(&used.id()) {
                    Some(&Label::Input(i)) => match inputs[i].domain {
                        Domain::Values(_) => {
                            live[graph.index[&used.id()]].push(n);
                        }
                        Domain::Number { .. } => {
                            problems.insert(format!(
                                "  - {} {} {}",
                                display(&sym, srctree),
                                if r.op == REF_VALUE {
                                    "takes the value of"
                                } else {
                                    "has a condition on the value of"
                                },
                                input_name(i),
                            ));
                        }
                    },
                    Some(Label::Text) => {
                        problems.insert(format!(
                            "  - {} depends on {}, a string",
                            display(&sym, srctree),
                            display(&used, srctree),
                        ));
                    }
                    None => {
                        if let Some(&from) = graph.index.get(&used.id())
                            && varying[from]
                        {
                            live[from].push(n);
                        }
                    }
                }
            }
        }
    }
    kconf.clear_varying();
    if !problems.is_empty() {
        kconf.restore_defaults();
        kconf.calculate()?;
    }
    if !problems.is_empty() {
        return Err(format!(
            "These symbols follow a build setting (`settings_labels`) in a way that \
             has no `select()`:\n{}\n\n\
             An `int` or `hex` setting is followed through the comparisons the tree \
             makes of it with numbers (`X >= 40`), and a `string` setting is not \
             followed. Give each symbol here a build setting of its own in \
             `settings_labels`, or its value in `settings_values`.\n",
            problems.into_iter().collect::<Vec<_>>().join("\n")
        ));
    }

    // Every fact reaches the symbols calculated from one that turns on it.
    let facts: Vec<Fact> = graph
        .direct
        .iter()
        .flatten()
        .copied()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut reached: Vec<Vec<usize>> = vec![Vec::new(); graph.direct.len()];
    for (f, fact) in facts.iter().enumerate() {
        let mut stack: Vec<usize> = (0..graph.direct.len())
            .filter(|&n| graph.direct[n].contains(fact))
            .collect();
        let mut seen = vec![false; graph.direct.len()];
        for &n in &stack {
            seen[n] = true;
        }
        while let Some(n) = stack.pop() {
            reached[n].push(f);
            for &d in &live[n] {
                if !seen[d] {
                    seen[d] = true;
                    stack.push(d);
                }
            }
        }
    }

    // The symbols by the facts they turn on. A set of facts within
    // another's is calculated with it. A varying symbol may turn on none:
    // `HEX >= 0` holds for every number, and is still calculated, as the
    // tree's own value of the input may be no number at all.
    let mut by_facts: BTreeMap<Vec<usize>, Vec<usize>> = BTreeMap::new();
    for (s, (sym, _)) in syms.iter().enumerate() {
        if let Some(&n) = graph.index.get(&sym.id())
            && varying[n]
            && !labels.contains_key(&sym.id())
        {
            by_facts.entry(reached[n].clone()).or_default().push(s);
        }
    }
    let mut groups: Vec<(Vec<usize>, Vec<usize>)> = Vec::new();
    let mut ordered: Vec<(Vec<usize>, Vec<usize>)> = by_facts.into_iter().collect();
    ordered.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then(a.0.cmp(&b.0)));
    for (set, members) in ordered {
        let within = |outer: &[usize]| set.iter().all(|f| outer.binary_search(f).is_ok());
        match groups.iter_mut().find(|(outer, _)| within(outer)) {
            Some((_, all)) => all.extend(members),
            None => groups.push((set, members)),
        }
    }

    // The dims of a set of facts, by input.
    let dims_of = |set: &[usize]| -> Vec<Dim> {
        let mut dims: BTreeMap<usize, Vec<i64>> = BTreeMap::new();
        for &f in set {
            let cuts = dims.entry(facts[f].input()).or_default();
            if let Fact::Cut(_, c) = facts[f] {
                cuts.push(c);
            }
        }
        dims.into_iter()
            .map(|(input, cuts)| Dim { input, cuts })
            .collect()
    };
    let size = |dim: &Dim| match &inputs[dim.input].domain {
        Domain::Values(values) => values.len(),
        Domain::Number { .. } => dim.cuts.len() + 1,
    };
    let value_at = |dim: &Dim, digit: usize| match inputs[dim.input].domain {
        Domain::Values(_) => digit as i64,
        Domain::Number { .. } => representative(&dim.cuts, digit),
    };
    let mut too_many = Vec::new();
    for (set, members) in &groups {
        let dims = dims_of(set);
        let total = dims
            .iter()
            .fold(1usize, |total, dim| total.saturating_mul(size(dim)));
        if total > MAX_COMBINATIONS {
            too_many.push(format!(
                "  - {} follows {}, whose values combine {total} ways",
                display(&syms[members[0]].0, srctree),
                dims.iter()
                    .map(|dim| input_name(dim.input))
                    .collect::<Vec<_>>()
                    .join(", "),
            ));
        }
    }
    if !too_many.is_empty() {
        kconf.restore_defaults();
        kconf.calculate()?;
        return Err(format!(
            "A symbol that follows build settings (`settings_labels`) is calculated \
             for at most {MAX_COMBINATIONS} combinations of their values:\n{}\n\n\
             Give such a symbol a build setting of its own in `settings_labels`, or \
             its value in `settings_values`.\n",
            too_many.join("\n")
        ));
    }

    let mut derived = BTreeMap::new();
    let mut failure = None;
    for (set, members) in &groups {
        let dims = dims_of(set);
        let sizes: Vec<usize> = dims.iter().map(size).collect();
        let total: usize = sizes.iter().product();
        let digits = |mut c: usize| -> Vec<usize> {
            sizes
                .iter()
                .map(|&n| {
                    let digit = c % n;
                    c /= n;
                    digit
                })
                .collect()
        };
        let mut results: Vec<Vec<Case>> = Vec::with_capacity(total);
        for c in 0..total {
            let mut wanted = base.clone();
            for (dim, digit) in dims.iter().zip(digits(c)) {
                wanted[dim.input] = value_at(dim, digit);
            }
            if let Err(e) = state.assign(&wanted).and_then(|()| kconf.calculate()) {
                failure = Some(e);
            }
            results.push(members.iter().map(|&s| case_of(kconf, s)).collect());
        }

        let mut strides = Vec::with_capacity(dims.len());
        let mut stride = 1;
        for &n in &sizes {
            strides.push(stride);
            stride *= n;
        }
        for (m, &s) in members.iter().enumerate() {
            // Where the symbol changes between two neighbours of a dim,
            // everything else the same.
            let changes: Vec<Vec<usize>> = (0..dims.len())
                .map(|d| {
                    (0..sizes[d] - 1)
                        .filter(|&r| {
                            (0..total).any(|c| {
                                c / strides[d] % sizes[d] == r
                                    && results[c + strides[d]][m] != results[c][m]
                            })
                        })
                        .collect()
                })
                .collect();
            let mut kept = Vec::new();
            for (d, dim) in dims.iter().enumerate() {
                if changes[d].is_empty() {
                    continue;
                }
                let cuts = match inputs[dim.input].domain {
                    Domain::Values(_) => Vec::new(),
                    Domain::Number { .. } => changes[d].iter().map(|&r| dim.cuts[r]).collect(),
                };
                kept.push((
                    d,
                    Dim {
                        input: dim.input,
                        cuts,
                    },
                ));
            }
            if kept.is_empty() {
                // The same whatever the inputs are, and still not what
                // the tree makes of it on its own: a number input has no
                // value there that a build setting can have (it may be
                // empty), so the symbol has one case.
                if results[0][m] != original[s] {
                    derived.insert(
                        syms[s].0.name(),
                        Derived {
                            dims: Vec::new(),
                            cases: vec![(Vec::new(), results[0][m].clone())],
                        },
                    );
                }
                continue;
            }
            let mut cases = BTreeMap::new();
            for (c, result) in results.iter().enumerate() {
                let all = digits(c);
                let key: Vec<usize> = kept
                    .iter()
                    .map(|(d, dim)| match inputs[dim.input].domain {
                        Domain::Values(_) => all[*d],
                        // The range among the cuts kept.
                        Domain::Number { .. } => {
                            changes[*d].iter().filter(|&&r| r < all[*d]).count()
                        }
                    })
                    .collect();
                cases.entry(key).or_insert_with(|| result[m].clone());
            }
            derived.insert(
                syms[s].0.name(),
                Derived {
                    dims: kept.into_iter().map(|(_, dim)| dim).collect(),
                    cases: cases.into_iter().collect(),
                },
            );
        }
    }

    // The check: the tree calculated for inputs picked at random agrees
    // with the cases, for every symbol. The definitions were read right.
    // Without a fact every pick is the one the tree was calculated for.
    let mut all_cuts: Vec<Vec<i64>> = vec![Vec::new(); inputs.len()];
    for fact in &facts {
        if let Fact::Cut(i, c) = *fact {
            all_cuts[i].push(c);
        }
    }
    let mut sequence = Sequence(0x9E37_79B9_7F4A_7C15);
    let mut wrong = BTreeSet::new();
    let samples = if failure.is_none() && !facts.is_empty() {
        SAMPLES
    } else {
        0
    };
    for _ in 0..samples {
        let wanted: Assignment = inputs
            .iter()
            .enumerate()
            .map(|(i, input)| match &input.domain {
                Domain::Values(values) => sequence.below(values.len()) as i64,
                Domain::Number { .. } => {
                    representative(&all_cuts[i], sequence.below(all_cuts[i].len() + 1))
                }
            })
            .collect();
        if let Err(e) = state.assign(&wanted).and_then(|()| kconf.calculate()) {
            failure = Some(e);
            break;
        }
        for (s, (sym, _)) in syms.iter().enumerate() {
            if labels.contains_key(&sym.id()) {
                continue;
            }
            let expected = match derived.get(&sym.name()) {
                None => &original[s],
                Some(found) => {
                    let found: &Derived = found;
                    let key: Vec<usize> = found
                        .dims
                        .iter()
                        .map(|dim| match inputs[dim.input].domain {
                            Domain::Values(_) => wanted[dim.input] as usize,
                            Domain::Number { .. } => region_of(&dim.cuts, wanted[dim.input]),
                        })
                        .collect();
                    match found.cases.iter().find(|(k, _)| *k == key) {
                        Some((_, case)) => case,
                        None => &original[s],
                    }
                }
            };
            if case_of(kconf, s) != *expected {
                wrong.insert(display(sym, srctree));
            }
        }
    }

    kconf.restore_defaults();
    kconf.calculate()?;
    if let Some(e) = failure {
        return Err(e);
    }
    if !wrong.is_empty() {
        let names: Vec<String> = wrong.into_iter().take(20).collect();
        return Err(format!(
            "rules_kconfig calculated these symbols for the build settings of \
             `settings_labels` and the Kconfig tools disagree with the result:\n  - {}\n\n\
             This is a bug in rules_kconfig; please report it with the Kconfig tree. \
             Until it is fixed, give the symbols a build setting of their own in \
             `settings_labels`, or their value in `settings_values`.\n",
            names.join("\n  - ")
        ));
    }
    Ok(Derivation { inputs, derived })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constants_are_read_as_strtoll_does() {
        assert_eq!(constant(b"40"), Some(40));
        assert_eq!(constant(b"-7"), Some(-7));
        assert_eq!(constant(b"0x1F"), Some(31));
        assert_eq!(constant(b"010"), Some(8));
        assert_eq!(constant(b"0"), Some(0));
        assert_eq!(constant(b""), None);
        assert_eq!(constant(b"y"), None);
        assert_eq!(constant(b"4.2"), None);
    }

    #[test]
    fn a_comparison_cuts_where_it_changes() {
        assert_eq!(cuts_of(REF_GEQ, 40), [40]);
        assert_eq!(cuts_of(REF_LTH, 40), [40]);
        assert_eq!(cuts_of(REF_GTH, 40), [41]);
        assert_eq!(cuts_of(REF_LEQ, 40), [41]);
        assert_eq!(cuts_of(REF_EQUAL, 40), [40, 41]);
        assert_eq!(cuts_of(REF_UNEQUAL, i64::MAX), [i64::MAX]);
        assert_eq!(mirrored(REF_LTH), REF_GTH);
    }

    #[test]
    fn a_range_has_a_value_that_stands_for_it() {
        let cuts = [40, 50];
        assert_eq!(representative(&cuts, 0), 39);
        assert_eq!(representative(&cuts, 1), 40);
        assert_eq!(representative(&cuts, 2), 50);
        assert_eq!(representative(&[], 0), 0);
        for region in 0..3 {
            assert_eq!(region_of(&cuts, representative(&cuts, region)), region);
        }
        assert_eq!(number_text(31, true), b"0x1f");
    }
}
