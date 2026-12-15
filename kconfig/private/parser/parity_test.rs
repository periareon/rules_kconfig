//! Parity with `conf`, at one version: random Kconfig trees and defaults
//! files, each given to the kernel's own `conf` of the release (`KCONFIG_CONF`,
//! built from the sources the parser is) and to the tool (`KCONFIG_TOOL`),
//! whose repository has to say what `conf` writes.
//!
//! For every tree:
//!
//! - `rendered.config` is the `.config` of `conf --defconfig` (or
//!   `--alldefconfig` without a defaults file), byte for byte, and the flags'
//!   defaults, `unset` and `empty` say the same.
//! - With `settings_labels`, `rendered.config` is unchanged, and for every
//!   combination of the labeled symbols' values the settings (the flags, and
//!   the symbols that follow the labeled ones) are what `conf` writes for the
//!   tree whose labeled symbols default to the combination.
//! - With `settings_values`, `rendered.config` is `conf`'s for the tree whose
//!   symbols default to the values.
//! - With `write_invisible`, the lines are the same and every other symbol
//!   has one more.
//! - The overrides of a `.config` on the repository are `conf`'s for the
//!   repository's `rendered.config` followed by that `.config`.
//!
//! The trees are made from a seed, so a failure names the seed and prints
//! the tree. `KCONFIG_PARITY_SEEDS` (`--test_env`) is the range to run,
//! `0-500` by default.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use runfiles::{Runfiles, rlocation};
use serde_json::{Value, json};

fn version() -> String {
    std::env::var("KCONFIG_VERSION").expect("KCONFIG_VERSION names the release under test")
}

/// Whether the release is before the choices were reworked (6.9 to 6.11):
/// `optional` and tristate choices, a default on a choice's member, and
/// `option modules`.
fn legacy() -> bool {
    let version = version();
    let mut parts = version.split('.').map(|part| part.parse::<u32>().unwrap());
    (parts.next().unwrap(), parts.next().unwrap()) < (6, 9)
}

/// The programs under test, looked up once: every seed runs them many
/// times over.
fn runfile(variable: &'static str) -> &'static Path {
    static PATHS: Mutex<BTreeMap<&'static str, &'static Path>> = Mutex::new(BTreeMap::new());
    PATHS.lock().unwrap().entry(variable).or_insert_with(|| {
        let runfiles = Runfiles::create().expect("the runfiles");
        let rlocationpath = std::env::var(variable).unwrap_or_else(|_| panic!("{variable} is set"));
        let path = rlocation!(runfiles, &rlocationpath)
            .unwrap_or_else(|| panic!("{rlocationpath} is in the runfiles"));
        assert!(path.exists(), "{} exists", path.display());
        Box::leak(path.into_boxed_path())
    })
}

// -- Random numbers -----------------------------------------------------------

/// splitmix64: the trees of a seed are the same on every host.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        let mut state = seed;
        for byte in version().bytes() {
            state = state.wrapping_mul(1099511628211) ^ u64::from(byte);
        }
        Rng(state)
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    /// An integer from `low` to `high`, both included.
    fn between(&mut self, low: i64, high: i64) -> i64 {
        low + (self.next() % (high - low + 1) as u64) as i64
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

// -- The tree -------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum Type {
    Bool,
    Tristate,
    Int,
    Hex,
    Str,
}

impl Type {
    fn keyword(self) -> &'static str {
        match self {
            Type::Bool => "bool",
            Type::Tristate => "tristate",
            Type::Int => "int",
            Type::Hex => "hex",
            Type::Str => "string",
        }
    }

    fn logic(self) -> bool {
        matches!(self, Type::Bool | Type::Tristate)
    }
}

/// A value and the condition it applies under.
type Conditional = (String, Option<String>);

/// One definition of a symbol.
#[derive(Clone)]
struct Def {
    name: String,
    typ: Type,
    prompt: Option<Conditional>,
    defaults: Vec<Conditional>,
    depends: Vec<String>,
    selects: Vec<Conditional>,
    implies: Vec<Conditional>,
    range: Option<(String, String, Option<String>)>,
    modules: bool,
    menuconfig: bool,
    in_choice: bool,
}

impl Def {
    fn new(name: String, typ: Type) -> Self {
        Def {
            name,
            typ,
            prompt: None,
            defaults: Vec::new(),
            depends: Vec::new(),
            selects: Vec::new(),
            implies: Vec::new(),
            range: None,
            modules: false,
            menuconfig: false,
            in_choice: false,
        }
    }
}

struct Choice {
    typ: Option<Type>,
    prompt: Conditional,
    optional: bool,
    defaults: Vec<Conditional>,
    depends: Vec<String>,
    /// Indices of `Tree::defs`.
    members: Vec<usize>,
}

enum Item {
    /// An index of `Tree::defs`.
    Config(usize),
    Menu {
        title: String,
        depends: Option<String>,
        visible: Option<String>,
        items: Vec<Item>,
    },
    If(String, Vec<Item>),
    Comment(String, Option<String>),
    Choice(Choice),
}

struct Tree {
    rng: Rng,
    legacy: bool,
    defs: Vec<Def>,
    /// The first definition of every symbol, in the order of the tree, as
    /// indices of `defs`.
    syms: Vec<usize>,
    items: Vec<Item>,
    count: usize,
}

impl Tree {
    fn generate(seed: u64) -> Tree {
        let mut rng = Rng::new(seed);
        let size = *rng.pick(&[4, 8, 14, 24]);
        let mut tree = Tree {
            rng,
            legacy: legacy(),
            defs: Vec::new(),
            syms: Vec::new(),
            items: Vec::new(),
            count: 0,
        };
        let mut pool = Vec::new();
        let mut items = Vec::new();
        if tree.rng.chance(60) {
            let mut modules = Def::new("MODULES".to_string(), Type::Bool);
            modules.modules = true;
            if tree.rng.chance(50) {
                modules.prompt = Some(("modules".to_string(), None));
            }
            let value = *tree.rng.pick(&["y", "y", "n"]);
            modules.defaults.push((value.to_string(), None));
            let index = tree.define(modules);
            pool.push(index);
            items.push(Item::Config(index));
        }
        items.extend(tree.block(&mut pool, 0, size));
        tree.items = items;
        tree.add_selects();
        tree
    }

    fn define(&mut self, def: Def) -> usize {
        self.defs.push(def);
        self.syms.push(self.defs.len() - 1);
        self.defs.len() - 1
    }

    // Expressions, over the symbols defined so far.

    fn atom(&mut self, pool: &[usize]) -> String {
        if pool.is_empty() || self.rng.chance(6) {
            return self.rng.pick(&["y", "n", "m"]).to_string();
        }
        let index = *self.rng.pick(pool);
        let (name, typ) = (self.defs[index].name.clone(), self.defs[index].typ);
        match typ {
            Type::Bool | Type::Tristate => match self.rng.below(10) {
                0..=5 => name,
                6..=7 => format!("{name}={}", self.rng.pick(&["y", "m", "n"])),
                8 => format!("{name}!={}", self.rng.pick(&["y", "m", "n"])),
                _ => {
                    let logic: Vec<usize> = pool
                        .iter()
                        .copied()
                        .filter(|&i| self.defs[i].typ.logic())
                        .collect();
                    let other = self.defs[*self.rng.pick(&logic)].name.clone();
                    format!("{name}{}{other}", self.rng.pick(&["=", "!="]))
                }
            },
            Type::Int => format!(
                "{name}{}{}",
                self.rng.pick(&["=", "!=", "<", ">", "<=", ">="]),
                self.rng.between(-2, 12)
            ),
            Type::Hex => format!(
                "{name}{}0x{:x}",
                self.rng.pick(&["=", "!=", "<", ">"]),
                self.rng.between(0, 40)
            ),
            Type::Str => format!(
                "{name}{}\"{}\"",
                self.rng.pick(&["=", "!="]),
                self.rng.pick(&["", "a", "foo"])
            ),
        }
    }

    fn expr(&mut self, pool: &[usize], depth: usize) -> String {
        let kind = self.rng.below(100);
        if depth > 2 || kind < 50 {
            return self.atom(pool);
        }
        if kind < 65 {
            return format!("!{}", wrap(self.expr(pool, depth + 1)));
        }
        let operator = if kind < 85 { " && " } else { " || " };
        let left = wrap(self.expr(pool, depth + 1));
        let right = wrap(self.expr(pool, depth + 1));
        format!("{left}{operator}{right}")
    }

    fn condition(&mut self, pool: &[usize], percent: u64) -> Option<String> {
        self.rng.chance(percent).then(|| self.expr(pool, 0))
    }

    fn value(&mut self, typ: Type, pool: &[usize]) -> String {
        match typ {
            Type::Bool => match self.rng.below(4) {
                0 | 1 => "y".to_string(),
                2 => "n".to_string(),
                _ => self.expr(pool, 0),
            },
            Type::Tristate => match self.rng.below(4) {
                0 => "y".to_string(),
                1 => "m".to_string(),
                2 => "n".to_string(),
                _ => self.expr(pool, 0),
            },
            _ => {
                let same: Vec<usize> = pool
                    .iter()
                    .copied()
                    .filter(|&i| self.defs[i].typ == typ)
                    .collect();
                if !same.is_empty() && self.rng.chance(20) {
                    return self.defs[*self.rng.pick(&same)].name.clone();
                }
                match typ {
                    Type::Int => self.rng.between(-3, 20).to_string(),
                    Type::Hex => format!("0x{:x}", self.rng.between(0, 64)),
                    _ => format!(
                        "\"{}\"",
                        self.rng
                            .pick(&["", "a", "foo", "bar baz", "x#y", "q'", "t=1"])
                    ),
                }
            }
        }
    }

    fn new_def(&mut self, pool: &[usize], typ: Option<Type>, in_choice: bool) -> Def {
        let typ = typ.unwrap_or_else(|| {
            *self.rng.pick(&[
                Type::Bool,
                Type::Bool,
                Type::Bool,
                Type::Bool,
                Type::Bool,
                Type::Tristate,
                Type::Tristate,
                Type::Tristate,
                Type::Int,
                Type::Int,
                Type::Hex,
                Type::Str,
            ])
        });
        let mut def = Def::new(format!("S{}", self.count), typ);
        self.count += 1;
        def.in_choice = in_choice;
        if in_choice || self.rng.chance(70) {
            let condition = if in_choice && self.rng.chance(70) {
                None
            } else {
                self.condition(pool, 25)
            };
            def.prompt = Some((format!("p {}", def.name), condition));
        }
        // Only the releases before the rework take a default on a member.
        if !in_choice || (self.legacy && self.rng.chance(20)) {
            for _ in 0..*self.rng.pick(&[0, 1, 1, 1, 2, 3]) {
                let value = self.value(typ, pool);
                let condition = self.condition(pool, 40);
                def.defaults.push((value, condition));
            }
        }
        for _ in 0..*self.rng.pick(&[0, 0, 0, 1, 1, 2]) {
            let depends = self.expr(pool, 0);
            def.depends.push(depends);
        }
        if matches!(typ, Type::Int | Type::Hex) && self.rng.chance(40) {
            let mut low = self.rng.between(-2, 8);
            if typ == Type::Hex {
                low = low.abs();
            }
            let high = low + self.rng.between(0, 12);
            let text = |value: i64| match typ {
                Type::Hex => format!("0x{value:x}"),
                _ => value.to_string(),
            };
            def.range = Some((text(low), text(high), self.condition(pool, 30)));
        }
        if typ == Type::Bool && !in_choice && self.rng.chance(10) {
            def.menuconfig = true;
        }
        def
    }

    fn block(&mut self, pool: &mut Vec<usize>, depth: usize, budget: usize) -> Vec<Item> {
        let mut items = Vec::new();
        while self.count < budget {
            let kind = self.rng.below(100);
            if depth < 3 && kind < 8 {
                let sub = budget.min(self.count + self.rng.between(1, 4) as usize);
                let title = format!("m{}", self.count);
                let depends = self.condition(pool, 50);
                let visible = self.condition(pool, 30);
                let inner = self.block(pool, depth + 1, sub);
                items.push(Item::Menu {
                    title,
                    depends,
                    visible,
                    items: inner,
                });
            } else if depth < 3 && kind < 16 {
                let sub = budget.min(self.count + self.rng.between(1, 4) as usize);
                let condition = self.expr(pool, 0);
                let inner = self.block(pool, depth + 1, sub);
                items.push(Item::If(condition, inner));
            } else if kind < 30 {
                let choice = self.choice(pool);
                items.push(Item::Choice(choice));
            } else if kind < 34 {
                let condition = self.condition(pool, 50);
                items.push(Item::Comment(format!("c{}", self.count), condition));
            } else if kind < 40 && pool.iter().any(|&i| self.redefinable(i)) {
                // A second definition, over the symbols before the first.
                let candidates: Vec<usize> = pool
                    .iter()
                    .copied()
                    .filter(|&i| self.redefinable(i))
                    .collect();
                let original = *self.rng.pick(&candidates);
                let position = pool.iter().position(|&i| i == original).unwrap();
                let before: Vec<usize> = pool[..position].to_vec();
                let (name, typ) = (self.defs[original].name.clone(), self.defs[original].typ);
                let mut def = Def::new(name.clone(), typ);
                if self.rng.chance(50) {
                    let condition = self.condition(&before, 30);
                    def.prompt = Some((format!("again {name}"), condition));
                }
                for _ in 0..*self.rng.pick(&[0, 1, 1, 2]) {
                    let value = self.value(typ, &before);
                    let condition = self.condition(&before, 40);
                    def.defaults.push((value, condition));
                }
                for _ in 0..*self.rng.pick(&[0, 1, 1]) {
                    let depends = self.expr(&before, 0);
                    def.depends.push(depends);
                }
                self.defs.push(def);
                items.push(Item::Config(self.defs.len() - 1));
            } else {
                let def = self.new_def(pool, None, false);
                let index = self.define(def);
                items.push(Item::Config(index));
                pool.push(index);
            }
            if depth > 0 && self.rng.chance(25) {
                break;
            }
        }
        items
    }

    fn redefinable(&self, index: usize) -> bool {
        !self.defs[index].in_choice && !self.defs[index].modules
    }

    fn choice(&mut self, pool: &mut Vec<usize>) -> Choice {
        let typ = if self.legacy && self.rng.chance(30) {
            Type::Tristate
        } else {
            Type::Bool
        };
        let mut members = Vec::new();
        for _ in 0..self.rng.between(1, 4) {
            let member_type = if !self.legacy || self.rng.chance(85) {
                typ
            } else {
                *self.rng.pick(&[Type::Bool, Type::Tristate])
            };
            let def = self.new_def(pool, Some(member_type), true);
            members.push(self.define(def));
        }
        let prompt = (format!("ch{}", self.count), self.condition(pool, 20));
        let mut defaults = Vec::new();
        for _ in 0..*self.rng.pick(&[0, 1, 1, 2]) {
            let member = self.defs[*self.rng.pick(&members)].name.clone();
            defaults.push((member, self.condition(pool, 40)));
        }
        let mut depends = Vec::new();
        for _ in 0..*self.rng.pick(&[0, 0, 1]) {
            depends.push(self.expr(pool, 0));
        }
        let declared =
            (typ == Type::Tristate || (self.legacy && self.rng.chance(80))).then_some(typ);
        let optional = self.legacy && self.rng.chance(40);
        pool.extend(&members);
        Choice {
            typ: declared,
            prompt,
            optional,
            defaults,
            depends,
            members,
        }
    }

    /// `select` and `imply` point forward, so that nothing depends on itself.
    fn add_selects(&mut self) {
        for position in 0..self.syms.len() {
            let index = self.syms[position];
            if !self.defs[index].typ.logic() {
                continue;
            }
            let mut later = Vec::new();
            for &target in &self.syms[position + 1..] {
                let def = &self.defs[target];
                let allowed = def.typ.logic() && !def.modules;
                // Selecting a choice's member is an error after the rework.
                if allowed && (!def.in_choice || (self.legacy && self.rng.chance(5))) {
                    later.push(target);
                }
            }
            let earlier: Vec<usize> = self.syms[..position].to_vec();
            for _ in 0..*self.rng.pick(&[0, 0, 0, 1, 1, 2]) {
                if later.is_empty() {
                    break;
                }
                let target = self.defs[*self.rng.pick(&later)].name.clone();
                let condition = self.condition(&earlier, 30);
                if self.rng.chance(70) {
                    self.defs[index].selects.push((target, condition));
                } else {
                    self.defs[index].implies.push((target, condition));
                }
            }
        }
    }

    // Text.

    /// The Kconfig; a symbol of `replaced` has the one default, in each of
    /// its definitions.
    fn render(&self, replaced: &BTreeMap<String, String>) -> String {
        let mut out = String::from("mainmenu \"Fuzz\"\n\n");
        self.render_items(&self.items, replaced, &mut out);
        out
    }

    fn render_def(&self, def: &Def, replaced: &BTreeMap<String, String>, out: &mut String) {
        let keyword = if def.menuconfig {
            "menuconfig"
        } else {
            "config"
        };
        writeln!(out, "{keyword} {}", def.name).unwrap();
        match &def.prompt {
            Some((text, condition)) => {
                writeln!(out, "\t{} \"{text}\"{}", def.typ.keyword(), when(condition)).unwrap()
            }
            None => writeln!(out, "\t{}", def.typ.keyword()).unwrap(),
        }
        if def.modules {
            let property = if self.legacy {
                "option modules"
            } else {
                "modules"
            };
            writeln!(out, "\t{property}").unwrap();
        }
        match replaced.get(&def.name) {
            Some(value) => writeln!(out, "\tdefault {value}").unwrap(),
            None => {
                for (value, condition) in &def.defaults {
                    writeln!(out, "\tdefault {value}{}", when(condition)).unwrap();
                }
            }
        }
        for depends in &def.depends {
            writeln!(out, "\tdepends on {depends}").unwrap();
        }
        if let Some((low, high, condition)) = &def.range {
            writeln!(out, "\trange {low} {high}{}", when(condition)).unwrap();
        }
        for (target, condition) in &def.selects {
            writeln!(out, "\tselect {target}{}", when(condition)).unwrap();
        }
        for (target, condition) in &def.implies {
            writeln!(out, "\timply {target}{}", when(condition)).unwrap();
        }
        out.push('\n');
    }

    fn render_items(&self, items: &[Item], replaced: &BTreeMap<String, String>, out: &mut String) {
        for item in items {
            match item {
                Item::Config(index) => self.render_def(&self.defs[*index], replaced, out),
                Item::Menu {
                    title,
                    depends,
                    visible,
                    items,
                } => {
                    writeln!(out, "menu \"{title}\"").unwrap();
                    if let Some(depends) = depends {
                        writeln!(out, "\tdepends on {depends}").unwrap();
                    }
                    if let Some(visible) = visible {
                        writeln!(out, "\tvisible if {visible}").unwrap();
                    }
                    out.push('\n');
                    self.render_items(items, replaced, out);
                    out.push_str("endmenu\n\n");
                }
                Item::If(condition, items) => {
                    writeln!(out, "if {condition}\n").unwrap();
                    self.render_items(items, replaced, out);
                    out.push_str("endif\n\n");
                }
                Item::Comment(text, depends) => {
                    writeln!(out, "comment \"{text}\"").unwrap();
                    if let Some(depends) = depends {
                        writeln!(out, "\tdepends on {depends}").unwrap();
                    }
                    out.push('\n');
                }
                Item::Choice(choice) => {
                    out.push_str("choice\n");
                    let (text, condition) = &choice.prompt;
                    let keyword = choice.typ.map_or("prompt", Type::keyword);
                    writeln!(out, "\t{keyword} \"{text}\"{}", when(condition)).unwrap();
                    if choice.optional {
                        out.push_str("\toptional\n");
                    }
                    for (member, condition) in &choice.defaults {
                        writeln!(out, "\tdefault {member}{}", when(condition)).unwrap();
                    }
                    for depends in &choice.depends {
                        writeln!(out, "\tdepends on {depends}").unwrap();
                    }
                    out.push('\n');
                    for &member in &choice.members {
                        self.render_def(&self.defs[member], replaced, out);
                    }
                    out.push_str("endchoice\n\n");
                }
            }
        }
    }

    /// A `.config` that sets about `density` percent of the symbols, some to
    /// values their type cannot have.
    fn defconfig(&mut self, density: u64) -> String {
        let mut lines = Vec::new();
        for position in 0..self.syms.len() {
            if !self.rng.chance(density) {
                continue;
            }
            let def = &self.defs[self.syms[position]];
            let (name, typ) = (format!("CONFIG_{}", def.name), def.typ);
            lines.push(match typ {
                Type::Bool | Type::Tristate => {
                    let value = if typ == Type::Tristate || self.rng.chance(5) {
                        *self.rng.pick(&["y", "y", "y", "n", "n", "m"])
                    } else {
                        *self.rng.pick(&["y", "y", "n"])
                    };
                    if value == "n" {
                        format!("# {name} is not set")
                    } else {
                        format!("{name}={value}")
                    }
                }
                Type::Int => match self.rng.below(5) {
                    0 | 1 => format!("{name}={}", self.rng.between(-5, 25)),
                    2 => format!("{name}=0x10"),
                    3 => format!("{name}=abc"),
                    _ => format!("{name}="),
                },
                Type::Hex => match self.rng.below(4) {
                    0 => format!("{name}=0x{:x}", self.rng.between(0, 70)),
                    1 => format!("{name}=0x{:X}", self.rng.between(0, 70)),
                    2 => format!("{name}=12"),
                    _ => format!("{name}=zz"),
                },
                Type::Str => format!(
                    "{name}=\"{}\"",
                    self.rng.pick(&["", "v", "two words", "a#b"])
                ),
            });
        }
        if self.rng.chance(10) {
            lines.push("CONFIG_NOSUCH=y".to_string());
        }
        if self.rng.chance(30) {
            for i in (1..lines.len()).rev() {
                lines.swap(i, self.rng.below(i + 1));
            }
        }
        if !lines.is_empty() && self.rng.chance(10) {
            let again = self.rng.pick(&lines).clone();
            lines.push(again);
        }
        lines.join("\n") + "\n"
    }

    /// A value `settings_values` can give the symbol, and the same as a
    /// default of the Kconfig language.
    fn setting_value(&mut self, typ: Type) -> (String, String) {
        let value = match typ {
            Type::Bool => self.rng.pick(&["y", "n"]).to_string(),
            Type::Tristate => self.rng.pick(&["y", "m", "n"]).to_string(),
            Type::Int => self.rng.between(-4, 30).to_string(),
            Type::Hex => format!("0x{:x}", self.rng.between(0, 80)),
            Type::Str => {
                let text = *self.rng.pick(&["", "set", "two words", "a#b", "x=1"]);
                return (text.to_string(), format!("\"{text}\""));
            }
        };
        (value.clone(), value)
    }

    fn sym(&self, position: usize) -> &Def {
        &self.defs[self.syms[position]]
    }
}

fn wrap(expr: String) -> String {
    if expr.contains(' ') || expr.starts_with('!') {
        format!("({expr})")
    } else {
        expr
    }
}

fn when(condition: &Option<String>) -> String {
    condition
        .as_ref()
        .map(|condition| format!(" if {condition}"))
        .unwrap_or_default()
}

// -- conf and the tool ------------------------------------------------------------

/// What `conf` writes for the tree: the `.config` without its heading, or
/// what it printed when it failed, and whether a signal ended it.
enum Conf {
    Config(String),
    Failed { log: String, signal: bool },
}

fn run_conf(dir: &Path, kconfig: &str, defconfig: Option<&str>) -> Conf {
    let out = dir.join(format!("{kconfig}.config"));
    let _ = std::fs::remove_file(&out);
    let mut command = Command::new(runfile("KCONFIG_CONF"));
    match defconfig {
        Some(defconfig) => command.arg(format!("--defconfig={defconfig}")),
        None => command.arg("--alldefconfig"),
    };
    let output = command
        .arg(kconfig)
        .current_dir(dir)
        .env("srctree", ".")
        .env("KCONFIG_CONFIG", &out)
        .env_remove("CONFIG_")
        .output()
        .expect("conf starts");
    if !output.status.success() || !out.exists() {
        return Conf::Failed {
            log: String::from_utf8_lossy(&output.stderr).into_owned(),
            signal: output.status.code().is_none(),
        };
    }
    // The heading is four lines: the tree's title between two `#`.
    let text = String::from_utf8_lossy(&std::fs::read(&out).unwrap()).into_owned();
    Conf::Config(text.splitn(5, '\n').nth(4).unwrap_or_default().to_string())
}

fn stat(path: &Path) -> Value {
    if !path.exists() {
        return json!({"exists": false, "is_dir": false, "content": null});
    }
    if path.is_dir() {
        return json!({"exists": true, "is_dir": true, "content": null});
    }
    let content = String::from_utf8_lossy(&std::fs::read(path).unwrap()).into_owned();
    json!({"exists": true, "is_dir": false, "content": content})
}

/// The tool's answer to a request for the tree in `dir`, the rounds played
/// from the filesystem; None when the process failed.
fn run_tool(dir: &Path, command: &str, fields: Value) -> Option<Value> {
    let entries: Vec<Value> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            json!([entry.file_name().to_string_lossy(), entry.path().is_dir()])
        })
        .collect();
    let path = |name: &str| dir.join(name).to_string_lossy().into_owned();
    let mut request = json!({
        "command": command,
        "env": {"CONFIG_": null, "KCONFIG_CONFIG_HEADER": null},
        "srctree": dir.to_string_lossy(),
        "kconfig": path("Kconfig"),
        "files": {path("Kconfig"): stat(&dir.join("Kconfig"))},
        "dirs": {dir.to_string_lossy(): entries},
        "parser_version": version(),
        "kconfig_version": version(),
        "repo_name": "parity",
        "defaults": null,
        "config_ws_path": null,
        "settings_labels": {},
        "settings_options": {},
        "settings_values": {},
    });
    for (name, value) in fields.as_object().unwrap() {
        request[name] = value.clone();
    }
    for _ in 0..16 {
        let mut child = Command::new(runfile("KCONFIG_TOOL"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the tool starts");
        child
            .stdin
            .take()
            .unwrap()
            .write_all(&serde_json::to_vec(&request).unwrap())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        if !output.status.success() {
            return None;
        }
        let response: Value = serde_json::from_slice(&output.stdout).ok()?;
        if response["status"] != "need" {
            return Some(response);
        }
        for file in response["files"].as_array().into_iter().flatten() {
            let file = file.as_str().unwrap();
            request["files"][file] = stat(Path::new(file));
        }
        for name in response["env"].as_array().into_iter().flatten() {
            request["env"][name.as_str().unwrap()] = Value::Null;
        }
    }
    None
}

fn file<'a>(response: &'a Value, name: &str) -> &'a str {
    response["files"][name].as_str().unwrap_or_default()
}

// -- Reading what was written --------------------------------------------------------

/// A backslash escape taken back, of a `.config` and of Starlark alike.
fn unescape(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.extend(chars.next()),
            _ => out.push(c),
        }
    }
    out
}

/// The symbols a `.config` has a line for, with their values: `n` for one
/// that is not set, a string's text without the quotes.
fn parse_config(text: &str) -> BTreeMap<String, String> {
    let mut values = BTreeMap::new();
    for line in text.lines() {
        if let Some(name) = line
            .strip_prefix("# CONFIG_")
            .and_then(|rest| rest.strip_suffix(" is not set"))
        {
            values.insert(name.to_string(), "n".to_string());
        } else if let Some((name, value)) = line
            .strip_prefix("CONFIG_")
            .and_then(|rest| rest.split_once('='))
        {
            let value = match value
                .strip_prefix('"')
                .and_then(|rest| rest.strip_suffix('"'))
            {
                Some(text) => unescape(text),
                None => value.to_string(),
            };
            values.insert(name.to_string(), value);
        }
    }
    values
}

/// A Starlark literal as the value a `.config` has: `True` is `y`.
fn literal(text: &str) -> String {
    match text {
        "True" => "y".to_string(),
        "False" => "n".to_string(),
        _ => match text
            .strip_prefix('"')
            .and_then(|rest| rest.strip_suffix('"'))
        {
            Some(text) => unescape(text),
            None => text.to_string(),
        },
    }
}

/// The name in `    name = "CONFIG_FOO",` or `"...CONFIG_FOO": ...`.
fn config_name(line: &str) -> Option<&str> {
    let rest = &line[line.find("CONFIG_")? + "CONFIG_".len()..];
    Some(&rest[..rest.find('"')?])
}

/// A setting that follows labeled symbols: for the values of the ones it
/// follows, its value, or None where the configuration gives it none.
type Cases = Vec<(Vec<(String, String)>, Option<String>)>;

/// The settings of a generated BUILD file.
#[derive(Default)]
struct Settings {
    /// The default of every flag.
    flags: BTreeMap<String, String>,
    derived: BTreeMap<String, Cases>,
    /// The flags the configuration gives no value while they have their
    /// default.
    unset: BTreeSet<String>,
    /// The flags the configuration writes without a value while they have
    /// their default.
    empty: BTreeSet<String>,
}

fn parse_build(text: &str) -> Settings {
    let mut settings = Settings::default();
    let lines: Vec<&str> = text.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if line.ends_with("_flag(") {
            let name = config_name(lines[i + 1]).unwrap().to_string();
            let default = lines[i + 2]
                .trim()
                .strip_prefix("build_setting_default = ")
                .and_then(|rest| rest.strip_suffix(','))
                .unwrap();
            settings.flags.insert(name, literal(default));
        } else if line == "kconfig_derived_setting(" {
            let name = config_name(lines[i + 1]).unwrap().to_string();
            let mut cases = Cases::new();
            while lines[i] != ")" {
                // One value whatever the labeled symbols are.
                if let Some(value) = lines[i]
                    .strip_prefix("    value = [")
                    .and_then(|rest| rest.strip_suffix("],"))
                {
                    cases.push((Vec::new(), (!value.is_empty()).then(|| literal(value))));
                }
                if let Some(rest) = lines[i].trim().strip_prefix("\":kconfig_when.") {
                    let (key, value) = rest.split_once("\": [").unwrap();
                    let key = key
                        .split('.')
                        .map(|part| {
                            // `S3_y`, or a range of a number: `S3_ge_4_lt_9`.
                            let (input, value) = part.split_once('_').unwrap();
                            (input.to_string(), value.to_string())
                        })
                        .collect();
                    let value = value.strip_suffix("],").unwrap();
                    cases.push((key, (!value.is_empty()).then(|| literal(value))));
                }
                i += 1;
            }
            settings.derived.insert(name, cases);
        } else if line == "kconfig_autoconf(" {
            while lines[i] != ")" {
                for (attribute, names) in [
                    ("    unset = {", &mut settings.unset),
                    ("    empty = {", &mut settings.empty),
                ] {
                    if lines[i] == attribute {
                        i += 1;
                        while lines[i] != "    }," {
                            names.insert(config_name(lines[i]).unwrap().to_string());
                            i += 1;
                        }
                    }
                }
                i += 1;
            }
        }
        i += 1;
    }
    settings
}

/// A table of `defs.bzl`, by symbol.
fn parse_table(text: &str, name: &str) -> BTreeMap<String, String> {
    let mut table = BTreeMap::new();
    let mut inside = false;
    for line in text.lines() {
        if line == format!("{name} = {{") {
            inside = true;
        } else if line == "}" {
            inside = false;
        } else if inside && let Some(symbol) = config_name(line) {
            let (_, value) = line.split_once("\": ").unwrap();
            table.insert(
                symbol.to_string(),
                literal(value.strip_suffix(',').unwrap()),
            );
        }
    }
    table
}

/// A value as the comparison takes it: an `int` by its number.
fn normal(typ: Type, value: Option<&String>) -> Option<String> {
    let value = value?;
    if typ != Type::Int {
        return Some(value.clone());
    }
    let parsed = match value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
    {
        Some(digits) => i64::from_str_radix(digits, 16).ok(),
        None => value.parse::<i64>().ok(),
    };
    Some(parsed.map_or_else(|| value.clone(), |number| number.to_string()))
}

/// A number as a tree writes it: decimal, or hex with `0x`.
fn number(text: &str) -> Option<i64> {
    match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        Some(digits) => i64::from_str_radix(digits, 16).ok(),
        None => text.parse().ok(),
    }
}

/// Whether a labeled symbol with the value `actual` is in the case `wanted`
/// of a `kconfig_when` name: the value itself (`y`), or a range of a number
/// (`ge_4`, `lt_9`, `ge_4_lt_9`).
fn holds(wanted: &str, actual: Option<&String>) -> bool {
    let Some(actual) = actual else {
        return false;
    };
    if !wanted.starts_with("ge_") && !wanted.starts_with("lt_") {
        return actual == wanted;
    }
    let Some(actual) = number(actual) else {
        return false;
    };
    let mut parts = wanted.split('_');
    while let (Some(bound), Some(limit)) = (parts.next(), parts.next()) {
        let limit: i64 = limit.parse().unwrap();
        let inside = match bound {
            "ge" => actual >= limit,
            _ => actual < limit,
        };
        if !inside {
            return false;
        }
    }
    true
}

/// What the build writes for a symbol when the labeled ones have the values
/// of `combination`: None when it leaves the symbol out.
fn built(
    settings: &Settings,
    name: &str,
    combination: &BTreeMap<String, String>,
) -> Option<String> {
    if let Some(cases) = settings.derived.get(name) {
        let matching: Vec<&Option<String>> = cases
            .iter()
            .filter(|(key, _)| {
                key.iter()
                    .all(|(input, value)| holds(value, combination.get(input)))
            })
            .map(|(_, value)| value)
            .collect();
        return match matching.as_slice() {
            [value] => (*value).clone(),
            _ => Some(format!("<{} cases match>", matching.len())),
        };
    }
    match settings.flags.get(name) {
        Some(_) if settings.unset.contains(name) => None,
        Some(_) if settings.empty.contains(name) => Some(String::new()),
        Some(value) => Some(value.clone()),
        None => Some("<no setting>".to_string()),
    }
}

// -- The checks ---------------------------------------------------------------------

struct Case {
    tree: Tree,
    dir: PathBuf,
    defconfig: Option<&'static str>,
    problems: Vec<String>,
}

impl Case {
    fn write(&self, name: &str, content: &str) {
        std::fs::write(self.dir.join(name), content).unwrap();
    }

    fn path(&self, name: &str) -> String {
        self.dir.join(name).to_string_lossy().into_owned()
    }

    fn defaults(&self) -> Value {
        self.defconfig
            .map_or(Value::Null, |name| json!(self.path(name)))
    }

    /// Compare what the build writes for every symbol outside `combination`
    /// with a `.config` of `conf`.
    fn compare_settings(
        &mut self,
        what: &str,
        settings: &Settings,
        combination: &BTreeMap<String, String>,
        conf: &str,
    ) {
        let want = parse_config(conf);
        for position in 0..self.tree.syms.len() {
            let (name, typ) = {
                let def = self.tree.sym(position);
                (def.name.clone(), def.typ)
            };
            if combination.contains_key(&name) {
                continue;
            }
            let got = built(settings, &name, combination);
            if normal(typ, got.as_ref()) != normal(typ, want.get(&name)) {
                self.problems.push(format!(
                    "{what}: CONFIG_{name} is {got:?} in the build, {:?} for conf",
                    want.get(&name)
                ));
            }
        }
    }

    fn run(&mut self) {
        let plain = run_tool(
            &self.dir,
            "repository",
            json!({"defaults": self.defaults()}),
        );
        let conf = run_conf(&self.dir, "Kconfig", self.defconfig);
        let (plain, conf) = match (plain, conf) {
            // Some trees crash the release's own conf, and the parser with it.
            (None, Conf::Failed { signal: true, .. }) => return,
            (None, _) => return self.problems.push("the tool crashed".to_string()),
            (Some(plain), Conf::Failed { log, .. }) => {
                if plain["status"] != "error" {
                    self.problems
                        .push(format!("conf fails and the tool does not: {log}"));
                }
                return;
            }
            (Some(plain), Conf::Config(conf)) => (plain, conf),
        };
        if plain["status"] != "ok" {
            return self
                .problems
                .push(format!("the tool fails and conf does not: {plain}"));
        }
        let rendered = file(&plain, "rendered.config").to_string();
        if rendered != conf {
            self.problems.push(format!(
                "rendered.config differs from conf\n--- conf\n{conf}--- rendered.config\n{rendered}"
            ));
        }
        let settings = parse_build(file(&plain, "BUILD.bazel"));
        self.compare_settings("flags", &settings, &BTreeMap::new(), &conf);

        self.labels(&rendered);
        self.values();
        self.write_invisible(&rendered);
        self.overrides(&rendered);
        self.numbers(&rendered);
    }

    /// `settings_labels`: the render is unchanged, and every combination of
    /// the labeled symbols' values is `conf`'s for the tree whose labeled
    /// symbols default to it.
    fn labels(&mut self, rendered: &str) {
        let legacy = self.tree.legacy;
        let candidates: Vec<(String, Type)> = (0..self.tree.syms.len())
            .map(|position| self.tree.sym(position))
            // A member of a choice takes no default after the rework.
            .filter(|def| def.typ.logic() && !def.modules && (legacy || !def.in_choice))
            .map(|def| (def.name.clone(), def.typ))
            .collect();
        if candidates.is_empty() {
            return;
        }
        let count = candidates.len().min(*self.tree.rng.pick(&[1, 1, 2, 3]));
        let mut labeled: Vec<(String, Type)> = Vec::new();
        while labeled.len() < count {
            let candidate = self.tree.rng.pick(&candidates).clone();
            if !labeled.contains(&candidate) {
                labeled.push(candidate);
            }
        }
        let labels: serde_json::Map<String, Value> = labeled
            .iter()
            .map(|(name, _)| {
                (
                    format!("CONFIG_{name}"),
                    json!(format!("@//:{}", name.to_lowercase())),
                )
            })
            .collect();
        let what = format!("labeled {:?}", labels.keys().collect::<Vec<_>>());
        let response = run_tool(
            &self.dir,
            "repository",
            json!({"defaults": self.defaults(), "settings_labels": labels}),
        );
        let response = match response {
            Some(response) if response["status"] == "ok" => response,
            Some(response) => {
                return self.problems.push(format!(
                    "{what}: the tool fails: {}",
                    response["message"].as_str().unwrap_or_default()
                ));
            }
            None => return self.problems.push(format!("{what}: the tool crashed")),
        };
        if file(&response, "rendered.config") != rendered {
            self.problems.push(format!(
                "{what}: rendered.config changes\n{}",
                file(&response, "rendered.config")
            ));
        }
        let settings = parse_build(file(&response, "BUILD.bazel"));
        let mut combinations: Vec<BTreeMap<String, String>> = vec![BTreeMap::new()];
        for (name, typ) in &labeled {
            let values: &[&str] = match typ {
                Type::Bool => &["y", "n"],
                _ => &["y", "m", "n"],
            };
            combinations = combinations
                .iter()
                .flat_map(|combination| {
                    values.iter().map(move |value| {
                        let mut combination = combination.clone();
                        combination.insert(name.clone(), value.to_string());
                        combination
                    })
                })
                .collect();
        }
        for (i, combination) in combinations.iter().enumerate() {
            let kconfig = format!("Kconfig.c{i}");
            self.write(&kconfig, &self.tree.render(combination));
            match run_conf(&self.dir, &kconfig, self.defconfig) {
                Conf::Config(conf) => self.compare_settings(
                    &format!("{what} as {combination:?}"),
                    &settings,
                    combination,
                    &conf,
                ),
                Conf::Failed { log, .. } => self
                    .problems
                    .push(format!("{what} as {combination:?}: conf fails: {log}")),
            }
        }
    }

    /// `settings_labels` of an `int` or a `hex`, with a `bool` or a
    /// `tristate` at times: the symbols that follow the number through
    /// comparisons are `conf`'s for the tree whose labeled symbols default
    /// to the values, at and around every number the build compares it
    /// with. A tree that makes anything else of the number is refused.
    fn numbers(&mut self, rendered: &str) {
        let candidates: Vec<(String, Type)> = (0..self.tree.syms.len())
            .map(|position| self.tree.sym(position))
            .filter(|def| matches!(def.typ, Type::Int | Type::Hex) && !def.in_choice)
            .map(|def| (def.name.clone(), def.typ))
            .collect();
        if candidates.is_empty() {
            return;
        }
        let mut labeled: Vec<(String, Type)> = vec![self.tree.rng.pick(&candidates).clone()];
        let logic: Vec<(String, Type)> = (0..self.tree.syms.len())
            .map(|position| self.tree.sym(position))
            .filter(|def| def.typ.logic() && !def.modules && !def.in_choice)
            .map(|def| (def.name.clone(), def.typ))
            .collect();
        if !logic.is_empty() && self.tree.rng.chance(50) {
            labeled.push(self.tree.rng.pick(&logic).clone());
        }
        let labels: serde_json::Map<String, Value> = labeled
            .iter()
            .map(|(name, _)| {
                (
                    format!("CONFIG_{name}"),
                    json!(format!("@//:{}", name.to_lowercase())),
                )
            })
            .collect();
        let what = format!("labeled {:?}", labels.keys().collect::<Vec<_>>());
        let response = run_tool(
            &self.dir,
            "repository",
            json!({"defaults": self.defaults(), "settings_labels": labels}),
        );
        let response = match response {
            Some(response) if response["status"] == "ok" => response,
            Some(response) => {
                let message = response["message"].as_str().unwrap_or_default();
                // The tree takes the number's value, or compares it with a
                // symbol: no `select()` says that.
                if !message.contains("has no `select()`") && !message.contains("combinations") {
                    self.problems
                        .push(format!("{what}: the tool fails: {message}"));
                }
                return;
            }
            None => return self.problems.push(format!("{what}: the tool crashed")),
        };
        if file(&response, "rendered.config") != rendered {
            self.problems.push(format!(
                "{what}: rendered.config changes\n{}",
                file(&response, "rendered.config")
            ));
        }
        let build = file(&response, "BUILD.bazel").to_string();
        let settings = parse_build(&build);
        // The numbers the build compares each labeled one with.
        let cuts = |name: &str| -> Vec<i64> {
            let prefix = format!("    name = \"kconfig_at_least.{name}.");
            build
                .lines()
                .filter_map(|line| line.strip_prefix(prefix.as_str()))
                .filter_map(|rest| rest.strip_suffix("\","))
                .filter_map(|cut| cut.parse().ok())
                .collect()
        };
        for _ in 0..6 {
            let mut combination = BTreeMap::new();
            for (name, typ) in &labeled {
                let value = match typ {
                    Type::Bool => self.tree.rng.pick(&["y", "n"]).to_string(),
                    Type::Tristate => self.tree.rng.pick(&["y", "m", "n"]).to_string(),
                    _ => {
                        let cuts = cuts(name);
                        let floor = if *typ == Type::Hex { 0 } else { -40 };
                        let picked = if cuts.is_empty() || self.tree.rng.chance(20) {
                            self.tree.rng.between(floor, 90)
                        } else {
                            *self.tree.rng.pick(&cuts) + self.tree.rng.between(-1, 1)
                        };
                        let picked = picked.max(floor);
                        if *typ == Type::Hex {
                            format!("0x{picked:x}")
                        } else {
                            picked.to_string()
                        }
                    }
                };
                combination.insert(name.clone(), value);
            }
            let kconfig = "Kconfig.number";
            self.write(kconfig, &self.tree.render(&combination));
            match run_conf(&self.dir, kconfig, self.defconfig) {
                Conf::Config(conf) => self.compare_settings(
                    &format!("{what} as {combination:?}"),
                    &settings,
                    &combination,
                    &conf,
                ),
                Conf::Failed { log, .. } => self
                    .problems
                    .push(format!("{what} as {combination:?}: conf fails: {log}")),
            }
        }
    }

    /// `settings_values`: as the tree whose symbols default to the values.
    fn values(&mut self) {
        let candidates: Vec<(String, Type)> = (0..self.tree.syms.len())
            .map(|position| self.tree.sym(position))
            .filter(|def| !def.modules && !def.in_choice)
            .map(|def| (def.name.clone(), def.typ))
            .collect();
        if candidates.is_empty() || !self.tree.rng.chance(70) {
            return;
        }
        let mut values = serde_json::Map::new();
        let mut replaced = BTreeMap::new();
        for _ in 0..*self.tree.rng.pick(&[1, 1, 2, 4]) {
            let (name, typ) = self.tree.rng.pick(&candidates).clone();
            if replaced.contains_key(&name) {
                continue;
            }
            let (value, default) = self.tree.setting_value(typ);
            values.insert(format!("CONFIG_{name}"), json!(value));
            replaced.insert(name, default);
        }
        let what = format!("settings_values {values:?}");
        self.write("Kconfig.values", &self.tree.render(&replaced));
        let conf = run_conf(&self.dir, "Kconfig.values", self.defconfig);
        let response = run_tool(
            &self.dir,
            "repository",
            json!({"defaults": self.defaults(), "settings_values": values}),
        );
        let ok = response
            .as_ref()
            .is_some_and(|response| response["status"] == "ok");
        match conf {
            Conf::Failed { log, .. } if ok => self
                .problems
                .push(format!("{what}: conf fails and the tool does not: {log}")),
            Conf::Failed { .. } => {}
            Conf::Config(_) if !ok => self.problems.push(format!("{what}: the tool fails")),
            Conf::Config(conf) => {
                let rendered = file(response.as_ref().unwrap(), "rendered.config");
                if rendered != conf {
                    self.problems.push(format!(
                        "{what}: rendered.config differs from conf\n--- conf\n{conf}--- rendered.config\n{rendered}"
                    ));
                }
            }
        }
    }

    /// `write_invisible`: the same lines in the same order, and a line for
    /// every symbol.
    fn write_invisible(&mut self, rendered: &str) {
        let response = run_tool(
            &self.dir,
            "repository",
            json!({"defaults": self.defaults(), "write_invisible": true}),
        );
        let Some(response) = response.filter(|response| response["status"] == "ok") else {
            return self
                .problems
                .push("write_invisible: the tool fails".to_string());
        };
        let text = file(&response, "rendered.config");
        let mut lines = text.lines();
        if !rendered
            .lines()
            .all(|line| lines.any(|other| other == line))
        {
            self.problems.push(format!(
                "write_invisible: lines of rendered.config are lost\n{text}"
            ));
        }
        let written: BTreeSet<String> = parse_config(text).into_keys().collect();
        let symbols: BTreeSet<String> = (0..self.tree.syms.len())
            .map(|position| self.tree.sym(position).name.clone())
            .collect();
        if written != symbols {
            self.problems.push(format!(
                "write_invisible: the lines are not the tree's symbols: {:?}",
                written.symmetric_difference(&symbols).collect::<Vec<_>>()
            ));
        }
    }

    /// Overrides: `conf`'s for the repository's `rendered.config` followed
    /// by the overrides' `.config`.
    fn overrides(&mut self, rendered: &str) {
        let density = *self.tree.rng.pick(&[5, 15, 40]);
        let config = self.tree.defconfig(density);
        self.write("base.config", rendered);
        self.write("override.config", &config);
        self.write("merged.config", &format!("{rendered}\n{config}"));
        let response = run_tool(
            &self.dir,
            "overrides",
            json!({
                "config": self.path("override.config"),
                "base_config": self.path("base.config"),
                "kconfig_repo": "@@ext+",
                "config_ws_path": "override.config",
            }),
        );
        let Some(response) = response.filter(|response| response["status"] == "ok") else {
            return self.problems.push("overrides: the tool fails".to_string());
        };
        let conf = match run_conf(&self.dir, "Kconfig", Some("merged.config")) {
            Conf::Config(conf) => conf,
            Conf::Failed { log, .. } => {
                return self.problems.push(format!("overrides: conf fails: {log}"));
            }
        };
        let rendered = file(&response, "rendered.config");
        if rendered != conf {
            self.problems.push(format!(
                "overrides: rendered.config differs from conf\n--- conf\n{conf}--- rendered.config\n{rendered}"
            ));
        }
        // The transition's flags: the source's defaults under the overrides.
        let defs = file(&response, "defs.bzl");
        let mut settings = parse_build(file(&response, "BUILD.bazel"));
        settings.flags = parse_table(defs, "_ORIGINAL_DEFAULTS");
        settings.flags.extend(parse_table(defs, "_OVERRIDES"));
        self.compare_settings("overrides", &settings, &BTreeMap::new(), &conf);
    }
}

/// The problems of a seed's tree, and the tree for the message.
fn check(seed: u64) -> Option<String> {
    let mut tree = Tree::generate(seed);
    let base = std::env::var_os("TEST_TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join("parity_test").join(seed.to_string());
    if dir.exists() {
        std::fs::remove_dir_all(&dir).unwrap();
    }
    std::fs::create_dir_all(&dir).unwrap();
    let kconfig = tree.render(&BTreeMap::new());
    std::fs::write(dir.join("Kconfig"), &kconfig).unwrap();
    let mut defconfig = String::new();
    let has_defconfig = tree.rng.chance(85);
    if has_defconfig {
        let density = *tree.rng.pick(&[10, 30, 60, 100]);
        defconfig = tree.defconfig(density);
        std::fs::write(dir.join("defconfig"), &defconfig).unwrap();
    }
    let mut case = Case {
        tree,
        dir: dir.clone(),
        defconfig: has_defconfig.then_some("defconfig"),
        problems: Vec::new(),
    };
    case.run();
    std::fs::remove_dir_all(&dir).unwrap();
    if case.problems.is_empty() {
        return None;
    }
    let mut message = format!("seed {seed}:\n");
    for problem in case.problems.iter().take(6) {
        writeln!(message, "  - {problem}").unwrap();
    }
    write!(
        message,
        "--- Kconfig\n{kconfig}--- defconfig{}\n{defconfig}",
        if has_defconfig { "" } else { " (none)" }
    )
    .unwrap();
    Some(message)
}

#[test]
fn repositories_say_what_conf_writes() {
    let seeds = std::env::var("KCONFIG_PARITY_SEEDS").unwrap_or_else(|_| "0-500".to_string());
    let (first, end) = seeds
        .split_once('-')
        .expect("KCONFIG_PARITY_SEEDS is FIRST-END");
    let (first, end): (u64, u64) = (first.parse().unwrap(), end.parse().unwrap());

    let next = AtomicU64::new(first);
    let failures = Mutex::new(Vec::new());
    let workers = std::thread::available_parallelism().map_or(1, usize::from);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let seed = next.fetch_add(1, Ordering::Relaxed);
                    if seed >= end {
                        break;
                    }
                    if let Some(message) = check(seed) {
                        failures.lock().unwrap().push((seed, message));
                    }
                }
            });
        }
    });

    let mut failures = failures.into_inner().unwrap();
    failures.sort();
    assert!(
        failures.is_empty(),
        "{} of the seeds {first} to {end} differ from conf ({}); the first:\n{}",
        failures.len(),
        failures
            .iter()
            .map(|(seed, _)| seed.to_string())
            .collect::<Vec<_>>()
            .join(", "),
        failures[0].1
    );
}
