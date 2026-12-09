//! From parsed symbols to build settings: what kconfig_parser.py did.
//!
//! A repository may give any symbol a value (`settings_values`), which
//! replaces the symbol's defaults before the tree is calculated, or name a
//! build setting that stands in for it (`settings_labels`). Nothing runs a
//! tree's `$(shell,...)` commands, so a symbol whose definition has one, as
//! a default or in a condition, is not the tree's to calculate and needs one
//! of the two; a command in a condition of a symbol so decided holds.

use std::collections::{BTreeMap, BTreeSet};

use crate::parser::{self, Kconfig, Symbol};
use crate::text;

/// A default, as the Python backend held it: a `bool`, an `int` or a `str`.
#[derive(Clone, Debug, PartialEq)]
pub enum Default {
    Bool(bool),
    /// A decimal integer, canonical.
    Int(String),
    Str(Vec<u8>),
}

/// A Kconfig symbol as a Bazel build setting.
#[derive(Clone, Debug)]
pub struct Setting {
    /// The symbol's name, without `CONFIG_`.
    pub name: Vec<u8>,
    /// `bool_flag`, `tristate_flag`, `int_flag` or `string_flag`.
    pub rule: &'static str,
    pub default: Default,
    /// `bool`, `tristate`, `int`, `hex` or `string`.
    pub kconfig_type: &'static str,
    /// Whether the configuration gives the symbol a value: the Kconfig tools
    /// write it to `.config` and `autoconf.h`. A build setting needs a value
    /// either way, so one they do not write has what the parser calculates,
    /// which is only the seed of its type (`0` for an `int`).
    pub written: bool,
    /// Whether the configuration writes the symbol without a value
    /// (`CONFIG_X=`): an `int` nothing gives one, as the kernels before 5.x
    /// write it. An `int` setting has a number, so this one has `0`.
    pub empty: bool,
}

impl Setting {
    pub fn config_name(&self) -> Vec<u8> {
        let mut name = b"CONFIG_".to_vec();
        name.extend_from_slice(&self.name);
        name
    }
}

fn rule_of(orig_type: i32) -> Option<&'static str> {
    match orig_type {
        parser::BOOL => Some("bool_flag"),
        parser::TRISTATE => Some("tristate_flag"),
        parser::INT => Some("int_flag"),
        parser::HEX | parser::STRING => Some("string_flag"),
        _ => None,
    }
}

fn kconfig_type_of(orig_type: i32) -> &'static str {
    match orig_type {
        parser::BOOL => "bool",
        parser::TRISTATE => "tristate",
        parser::INT => "int",
        parser::HEX => "hex",
        _ => "string",
    }
}

/// The value of a symbol nothing gives one, as a `.config` writes it.
fn empty_value(orig_type: i32) -> &'static [u8] {
    match orig_type {
        parser::BOOL | parser::TRISTATE => b"n",
        parser::INT => b"0",
        parser::HEX => b"0x0",
        _ => b"",
    }
}

/// Whether `value` is one a symbol of the type can have.
fn is_value_of(value: &[u8], orig_type: i32) -> bool {
    match orig_type {
        parser::BOOL => matches!(value, b"y" | b"n"),
        parser::TRISTATE => matches!(value, b"y" | b"m" | b"n"),
        parser::INT => {
            let digits = value.strip_prefix(b"-").unwrap_or(value);
            !digits.is_empty() && digits.iter().all(u8::is_ascii_digit)
        }
        parser::HEX => {
            let digits = value
                .strip_prefix(b"0x")
                .or_else(|| value.strip_prefix(b"0X"))
                .unwrap_or_default();
            !digits.is_empty() && digits.iter().all(u8::is_ascii_hexdigit)
        }
        _ => true,
    }
}

/// A symbol's resolved value as the Python backend converted it.
fn python_default(str_value: &[u8], rule: &str) -> Default {
    match rule {
        "bool_flag" => Default::Bool(str_value == b"y"),
        "int_flag" => Default::Int(text::python_int(str_value).unwrap_or_else(|| "0".to_string())),
        _ => Default::Str(str_value.to_vec()),
    }
}

/// A node's filename as `kconfig_filenames` lists the file: relative to
/// `srctree` where it is under it. The parser names the root by the path it
/// was given.
fn listed_filename(filename: &[u8], srctree: &[u8]) -> Vec<u8> {
    if !srctree.is_empty()
        && filename.starts_with(srctree)
        && filename.get(srctree.len()) == Some(&b'/')
    {
        return filename[srctree.len() + 1..].to_vec();
    }
    filename.to_vec()
}

/// Where the symbol is first defined, `init/Kconfig:19`.
fn location(sym: &Symbol, srctree: &[u8]) -> String {
    match sym.nodes().first() {
        Some(node) => format!(
            "{}:{}",
            String::from_utf8_lossy(&listed_filename(&node.filename, srctree)),
            node.linenr
        ),
        None => String::new(),
    }
}

/// Give the symbols of `values`, by `CONFIG_*` name, their value in place
/// of their defaults, before anything is calculated. A symbol whose
/// definition has a `$(shell,...)` needs one: without, where `labeled` has
/// it (a build setting stands in for it), a default that is a command's
/// output is the empty value of its type, and otherwise the symbol is an
/// error that lists them all. So is a value for a
/// symbol the tree does not have, or that the symbol's type cannot have.
/// `srctree` is the parser's, for the names of files.
pub fn apply_settings_values(
    kconf: &Kconfig,
    values: &[(Vec<u8>, Vec<u8>)],
    labeled: &BTreeSet<Vec<u8>>,
    srctree: &[u8],
) -> Result<(), String> {
    let values: BTreeMap<&[u8], &[u8]> = values
        .iter()
        .map(|(name, value)| (name.as_slice(), value.as_slice()))
        .collect();
    let mut used = BTreeSet::new();
    let mut missing = Vec::new();
    let mut invalid = Vec::new();
    for sym in kconf.unique_defined_syms() {
        let orig_type = sym.orig_type();
        if orig_type == parser::UNKNOWN {
            continue;
        }
        let mut config_name = b"CONFIG_".to_vec();
        config_name.extend_from_slice(&sym.name());
        let display = String::from_utf8_lossy(&config_name).into_owned();
        let kconfig_type = kconfig_type_of(orig_type);
        match values.get(config_name.as_slice()) {
            Some(value) => {
                used.insert(config_name.clone());
                if !is_value_of(value, orig_type) {
                    invalid.push(format!(
                        "{display} ({kconfig_type}) cannot be \"{}\"",
                        String::from_utf8_lossy(value)
                    ));
                } else {
                    sym.set_default(value)?;
                }
            }
            None if !sym.uses_shell() => {}
            None if labeled.contains(&config_name) => {
                if sym.default_uses_shell() {
                    sym.set_default(empty_value(orig_type))?;
                }
            }
            None => missing.push(format!(
                "        \"{display}\": \"\",  # {kconfig_type}, {}",
                location(&sym, srctree)
            )),
        }
    }
    for name in values.keys() {
        if !used.contains(*name) {
            invalid.push(format!(
                "{} is not a symbol of the tree",
                String::from_utf8_lossy(name)
            ));
        }
    }
    let mut message = String::new();
    if !missing.is_empty() {
        message.push_str(
            "The Kconfig tree defines these symbols with `$(shell,...)` commands, as a \
             default or in a condition (`depends on`, `if`), and the repository rule \
             runs no command. Give each its value with `settings_values` of the \
             `kconfig.repo`, as the tree's own build would calculate it, or a build \
             setting with `settings_labels`:\n\n    \
             settings_values = {\n",
        );
        message.push_str(&missing.join("\n"));
        message.push_str("\n    },\n");
    }
    if !invalid.is_empty() {
        if !message.is_empty() {
            message.push('\n');
        }
        message.push_str("`settings_values` cannot be applied:");
        for line in invalid {
            message.push_str("\n  - ");
            message.push_str(&line);
        }
        message.push('\n');
    }
    if message.is_empty() {
        Ok(())
    } else {
        Err(message)
    }
}

/// The settings of every symbol with a type the build settings have, each
/// with the value the configuration calculates for it.
pub fn collect_settings(kconf: &Kconfig) -> Vec<Setting> {
    let mut settings = Vec::new();
    for sym in kconf.unique_defined_syms() {
        let orig_type = sym.orig_type();
        let Some(rule) = rule_of(orig_type) else {
            continue;
        };
        let value = sym.str_value();
        let written = kconf.written(&sym);
        settings.push(Setting {
            name: sym.name(),
            rule,
            default: python_default(&value, rule),
            kconfig_type: kconfig_type_of(orig_type),
            written,
            empty: written && is_empty_int(orig_type, &value),
        });
    }
    settings
}

/// How many combinations of the labeled symbols' values `derive_settings`
/// calculates the tree for.
const MAX_COMBINATIONS: usize = 1024;

/// A labeled symbol whose value others are calculated from: a `bool` or a
/// `tristate`, with the values it can have.
#[derive(Clone, Debug)]
pub struct Input {
    /// The symbol's name, without `CONFIG_`.
    pub name: Vec<u8>,
    pub values: Vec<&'static [u8]>,
}

/// A symbol whose value follows labeled ones.
#[derive(Clone, Debug, PartialEq)]
pub struct Derived {
    /// The inputs the symbol follows, as indices of `Derivation::inputs`.
    pub inputs: Vec<usize>,
    /// For every combination of those inputs' values, an index of
    /// `Input::values` each, the symbol's value as a `.config` writes it.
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

/// Whether `value` is what a written `int` has when nothing gives it one.
fn is_empty_int(orig_type: i32, value: &[u8]) -> bool {
    orig_type == parser::INT && value.is_empty()
}

/// A symbol's value as its setting takes it: the text of `python_default`,
/// but for a written `int` without a value, which stays empty.
fn value_text(sym: &Symbol, rule: &str, written: bool) -> Vec<u8> {
    let value = sym.str_value();
    match rule {
        "int_flag" if written && value.is_empty() => value,
        "int_flag" => text::python_int(&value)
            .unwrap_or_else(|| "0".to_string())
            .into_bytes(),
        _ => value,
    }
}

/// Find the symbols whose value depends on a labeled `bool` or `tristate`.
/// A labeled symbol's value is a build setting's, known only to the build,
/// so the tree is calculated once per combination of the values those
/// symbols can have, each as `conf` would for a tree where they default to
/// those values, and a symbol whose result differs between two is one the
/// build has to select. The configuration is as it was afterwards.
pub fn derive_settings(
    kconf: &mut Kconfig,
    labeled: &BTreeSet<Vec<u8>>,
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
    let is_labeled = |sym: &Symbol| {
        let mut config_name = b"CONFIG_".to_vec();
        config_name.extend_from_slice(&sym.name());
        labeled.contains(&config_name)
    };
    let mut inputs = Vec::new();
    let mut input_syms = Vec::new();
    for (sym, _) in &syms {
        let values: Vec<&'static [u8]> = match sym.orig_type() {
            parser::BOOL => vec![b"y", b"n"],
            parser::TRISTATE => vec![b"y", b"m", b"n"],
            _ => continue,
        };
        if is_labeled(sym) {
            inputs.push(Input {
                name: sym.name(),
                values,
            });
            input_syms.push(sym);
        }
    }
    if inputs.is_empty() {
        return Ok(Derivation::default());
    }
    let mut total = 1usize;
    for input in &inputs {
        total = total.saturating_mul(input.values.len());
    }
    if total > MAX_COMBINATIONS {
        return Err(format!(
            "`settings_labels` names {} bool and tristate symbols, whose values combine \
             {total} ways, and the symbols that depend on them are calculated for at \
             most {MAX_COMBINATIONS} combinations.
",
            inputs.len()
        ));
    }

    // The values of combination `c` are the digits of `c`, the first
    // input's the least significant.
    let digits = |mut c: usize| -> Vec<usize> {
        inputs
            .iter()
            .map(|input| {
                let digit = c % input.values.len();
                c /= input.values.len();
                digit
            })
            .collect()
    };
    for sym in &input_syms {
        sym.save_defaults();
    }
    let mut results: Vec<Vec<Case>> = Vec::with_capacity(total);
    let mut failure = None;
    for c in 0..total {
        for (i, digit) in digits(c).into_iter().enumerate() {
            if let Err(e) = input_syms[i].set_default(inputs[i].values[digit]) {
                failure = Some(e);
            }
        }
        if let Err(e) = kconf.calculate() {
            failure = Some(e);
        }
        results.push(
            syms.iter()
                .map(|(sym, rule)| {
                    let written = kconf.written(sym);
                    Case {
                        written,
                        value: value_text(sym, rule, written),
                    }
                })
                .collect(),
        );
    }
    kconf.restore_defaults();
    kconf.calculate()?;
    if let Some(e) = failure {
        return Err(e);
    }

    let mut strides = Vec::with_capacity(inputs.len());
    let mut stride = 1;
    for input in &inputs {
        strides.push(stride);
        stride *= input.values.len();
    }
    let mut derived = BTreeMap::new();
    for (s, (sym, _)) in syms.iter().enumerate() {
        if results.iter().all(|r| r[s] == results[0][s]) || is_labeled(sym) {
            continue;
        }
        // The symbol follows an input when changing that one alone changes
        // the result somewhere.
        let follows: Vec<usize> = (0..inputs.len())
            .filter(|&i| {
                (0..total).any(|c| {
                    let digit = c / strides[i] % inputs[i].values.len();
                    digit == 0
                        && (1..inputs[i].values.len())
                            .any(|d| results[c + d * strides[i]][s] != results[c][s])
                })
            })
            .collect();
        let mut cases = BTreeMap::new();
        for (c, result) in results.iter().enumerate() {
            let all = digits(c);
            let key: Vec<usize> = follows.iter().map(|&i| all[i]).collect();
            cases.entry(key).or_insert_with(|| result[s].clone());
        }
        derived.insert(
            sym.name(),
            Derived {
                inputs: follows,
                cases: cases.into_iter().collect(),
            },
        );
    }
    Ok(Derivation { inputs, derived })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_are_checked_against_the_type() {
        assert!(is_value_of(b"y", parser::BOOL));
        assert!(!is_value_of(b"m", parser::BOOL));
        assert!(is_value_of(b"m", parser::TRISTATE));
        assert!(is_value_of(b"-12", parser::INT));
        assert!(!is_value_of(b"", parser::INT));
        assert!(!is_value_of(b"0x1", parser::INT));
        assert!(is_value_of(b"0x1F", parser::HEX));
        assert!(!is_value_of(b"1F", parser::HEX));
        assert!(is_value_of(b"", parser::STRING));
    }

    #[test]
    fn filenames_are_listed_under_the_tree() {
        assert_eq!(listed_filename(b"/t/init/Kconfig", b"/t"), b"init/Kconfig");
        assert_eq!(listed_filename(b"/tree/Kconfig", b"/t"), b"/tree/Kconfig");
    }
}
