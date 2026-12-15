//! The parsed tree, the surface of the kernel's parser the generators read
//! (see shim.c): the symbols, their values and where they are defined.

use std::collections::BTreeSet;
use std::ffi::CString;

use crate::ffi;

/// The type constants of shim.h.
pub const UNKNOWN: i32 = 0;
pub const BOOL: i32 = 1;
pub const TRISTATE: i32 = 2;
pub const STRING: i32 = 3;
pub const INT: i32 = 4;
pub const HEX: i32 = 5;

pub struct Kconfig {
    /// What `load_config` has loaded so far.
    config_text: Option<Vec<u8>>,
    /// The `.config` `conf` writes for it, without the heading.
    contents: Vec<u8>,
    /// The symbols that `.config` has a line for, by name.
    written: BTreeSet<Vec<u8>>,
}

#[derive(Clone, Copy)]
pub struct Symbol {
    inner: ffi::Symbol,
}

/// A use of `left` in a symbol's definition: as `op` says (the
/// `kconfig_ref_op` of shim.h), compared with `right` where there is one.
#[derive(Clone, Copy)]
pub struct Ref {
    pub left: Symbol,
    pub right: Option<Symbol>,
    pub op: i32,
}

/// Where a symbol is defined.
pub struct Node {
    pub filename: Vec<u8>,
    pub linenr: i32,
}

/// The value a `.config` gave a symbol: 0, 1 or 2 for a bool or tristate,
/// the text otherwise.
#[derive(Debug, PartialEq)]
pub enum UserValue {
    Tri(i32),
    Str(Vec<u8>),
}

fn c_string(bytes: &[u8]) -> Result<CString, String> {
    CString::new(bytes).map_err(|_| "a path contains a NUL byte".to_string())
}

impl Kconfig {
    /// The kernel release of the parser selected for the call, `6.12`, as
    /// `kconfig_version` names it.
    pub fn kernel_version() -> Vec<u8> {
        ffi::shim().version()
    }

    /// Parse the tree rooted at `filename`, through the session's host.
    pub fn parse(filename: &[u8]) -> Result<Kconfig, String> {
        let name = c_string(filename)?;
        match ffi::shim().parse(&name) {
            0 => Ok(Kconfig {
                config_text: None,
                contents: Vec::new(),
                written: BTreeSet::new(),
            }),
            1 => Err(format!(
                "[Errno 2] No such file or directory: '{}'",
                String::from_utf8_lossy(filename)
            )),
            2 => Err(String::from_utf8_lossy(&Self::diagnostics()).into_owned()),
            _ => Err(
                "the kernel's parser keeps its state in globals and parses one Kconfig per process"
                    .to_string(),
            ),
        }
    }

    /// What the parser printed to stderr.
    pub fn diagnostics() -> Vec<u8> {
        ffi::shim().diagnostics()
    }

    /// Put back the defaults of every symbol `Symbol::save_defaults` was
    /// called for; `calculate` has the values follow.
    pub fn restore_defaults(&self) {
        ffi::shim().restore_defaults()
    }

    /// Forget every `Symbol::set_varying`.
    pub fn clear_varying(&self) {
        ffi::shim().clear_varying()
    }

    /// The Kconfig files read, in order.
    pub fn kconfig_filenames(&self) -> Vec<Vec<u8>> {
        ffi::shim().filenames()
    }

    /// Every named symbol once, in the order the menu tree defines them.
    pub fn unique_defined_syms(&self) -> Vec<Symbol> {
        let mut seen = BTreeSet::new();
        ffi::shim()
            .menu_symbols()
            .into_iter()
            .filter(|symbol| seen.insert(symbol.id()))
            .map(|inner| Symbol { inner })
            .collect()
    }

    /// `load_config(text, replace)`: calculate the tree for a `.config`;
    /// with `replace` false the file is read after what was loaded before,
    /// so that its values override and the rest stay.
    pub fn load_config(&mut self, text: Vec<u8>, replace: bool) -> Result<(), String> {
        let text = match (&self.config_text, replace) {
            (Some(previous), false) => {
                let mut merged = previous.clone();
                merged.push(b'\n');
                merged.extend_from_slice(&text);
                merged
            }
            _ => text,
        };
        self.config_text = Some(text);
        self.calculate()
    }

    /// Calculate the tree as `conf` does in one run: `conf --defconfig` of
    /// what `load_config` loaded, or `conf --alldefconfig` when that is
    /// nothing. The symbols have no value before the first call, and one
    /// follows whatever changes a symbol's defaults.
    pub fn calculate(&mut self) -> Result<(), String> {
        self.contents = Self::run_conf(self.config_text.as_deref(), false)?;
        self.written = written_names(&self.contents, &config_prefix());
        Ok(())
    }

    /// One run of `conf`, and the `.config` it writes.
    fn run_conf(text: Option<&[u8]>, write_invisible: bool) -> Result<Vec<u8>, String> {
        if !ffi::shim().calculate(text) {
            return Err("the parser could not read the configuration".to_string());
        }
        ffi::shim()
            .config_contents(write_invisible)
            .ok_or_else(|| "the parser could not write the configuration".to_string())
    }

    /// Whether the Kconfig tools write the symbol to `.config` and
    /// `autoconf.h`: it is visible or a default applies. One they do not
    /// write has no value.
    pub fn written(&self, sym: &Symbol) -> bool {
        self.written.contains(&sym.name())
    }

    /// The `.config` the kernel writes, after `header`; with
    /// `write_invisible`, the symbols it would leave out as well, each in
    /// its place: not set, or the empty value of the type.
    pub fn config_contents(&self, header: &[u8], write_invisible: bool) -> Result<Vec<u8>, String> {
        let mut text = header.to_vec();
        if write_invisible {
            // The same run again, written the other way.
            text.extend(Self::run_conf(self.config_text.as_deref(), true)?);
        } else {
            text.extend_from_slice(&self.contents);
        }
        Ok(text)
    }
}

/// What a symbol's name follows in a `.config`: `CONFIG_`, or the value of
/// the variable of that name, as `conf` reads it.
fn config_prefix() -> Vec<u8> {
    ffi::with(|session| session.getenv(b"CONFIG_")).unwrap_or_else(|| b"CONFIG_".to_vec())
}

/// The names of the symbols a `.config` as `conf` writes it has a line for:
/// `CONFIG_FOO=y` or `# CONFIG_FOO is not set`. The title of a menu is a
/// comment too, on its own between two lines that are only `#`.
fn written_names(contents: &[u8], prefix: &[u8]) -> BTreeSet<Vec<u8>> {
    let mut names = BTreeSet::new();
    // How far into a title's three lines the walk is.
    let mut title = 0;
    for line in contents.split(|&byte| byte == b'\n') {
        match (title, line) {
            (0, b"#") => title = 1,
            (1, _) => title = 2,
            (2, _) => title = 0,
            _ => {
                if let Some(rest) = line.strip_prefix(prefix)
                    && let Some(end) = rest.iter().position(|&byte| byte == b'=')
                {
                    names.insert(rest[..end].to_vec());
                } else if let Some(rest) = line.strip_prefix(b"# ")
                    && let Some(rest) = rest.strip_prefix(prefix)
                    && let Some(name) = rest.strip_suffix(b" is not set")
                {
                    names.insert(name.to_vec());
                }
            }
        }
    }
    names
}

impl Symbol {
    /// The name, without `CONFIG_`.
    pub fn name(&self) -> Vec<u8> {
        self.inner.name()
    }

    /// What tells two handles to the same symbol apart from two symbols.
    pub fn id(&self) -> usize {
        self.inner.id()
    }

    /// Every use the definition makes of another symbol, constants
    /// included: what the symbol is calculated from.
    pub fn refs(&self) -> Vec<Ref> {
        self.inner
            .refs()
            .into_iter()
            .map(|r| Ref {
                left: Symbol { inner: r.left },
                right: r.right.map(|inner| Symbol { inner }),
                op: r.op,
            })
            .collect()
    }

    /// The uses of varying symbols the definition turns on as the tree was
    /// last calculated: none of a term another symbol decides (`n && X`).
    pub fn live_refs(&self) -> Vec<Ref> {
        self.inner
            .live_refs()
            .into_iter()
            .map(|r| Ref {
                left: Symbol { inner: r.left },
                right: r.right.map(|inner| Symbol { inner }),
                op: r.op,
            })
            .collect()
    }

    /// Say the symbol's value is not the tree's to know: a build setting's,
    /// or calculated from one. Until `Kconfig::clear_varying`.
    pub fn set_varying(&self) {
        self.inner.set_varying()
    }

    /// Whether the symbol is a constant of an expression, whose name is
    /// its value.
    pub fn is_const(&self) -> bool {
        self.inner.is_const()
    }

    /// The type as declared: one of the constants above.
    pub fn orig_type(&self) -> i32 {
        self.inner.type_()
    }

    /// The value as a string, calculated.
    pub fn str_value(&self) -> Vec<u8> {
        self.inner.str_value()
    }

    /// The value a `.config` gave, or None.
    pub fn user_value(&self) -> Option<UserValue> {
        if !self.inner.has_user_value() {
            return None;
        }
        if matches!(self.orig_type(), BOOL | TRISTATE) {
            return Some(UserValue::Tri(self.inner.user_tri()));
        }
        Some(UserValue::Str(self.inner.user_str()))
    }

    /// Whether a `.config` can set the symbol: it has a prompt whose
    /// condition holds.
    pub fn visible(&self) -> bool {
        self.inner.visible()
    }

    /// Whether a default of the symbol takes its value from `$(shell,...)`.
    /// Nothing runs the command, so the symbol has no value of its own.
    pub fn default_uses_shell(&self) -> bool {
        self.inner.shell_use() & 1 != 0
    }

    /// Whether the definition has a `$(shell,...)` anywhere: in a default,
    /// or in a condition (`depends on`, `if`, an enclosing menu's).
    pub fn uses_shell(&self) -> bool {
        self.inner.shell_use() != 0
    }

    /// Replace the symbol's defaults with `value`, as a `.config` writes it
    /// without the quotes; its dependencies still apply. The values are of
    /// the tree as it was until `Kconfig::calculate`.
    pub fn set_default(&self, value: &[u8]) -> Result<(), String> {
        let value = CString::new(value).map_err(|_| "a value contains a NUL byte".to_string())?;
        self.inner.set_default(&value);
        Ok(())
    }

    /// Remember the symbol's defaults as they are, so that values can be
    /// tried on it with `set_default` and `Kconfig::restore_defaults` puts
    /// them back.
    pub fn save_defaults(&self) {
        self.inner.save_defaults()
    }

    /// The menu nodes defining the symbol.
    pub fn nodes(&self) -> Vec<Node> {
        self.inner
            .nodes()
            .into_iter()
            .map(|menu| Node {
                filename: menu.filename(),
                linenr: menu.lineno(),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn written_names_are_the_symbol_lines() {
        let contents = b"CONFIG_A=y\n# CONFIG_B is not set\n\n#\n# CONFIG_T is not set\n#\n\
            # CONFIG_C is not set\n#\n# Next\n#\nCONFIG_D=\"x=1\"\n# end of Next\n";
        let names: Vec<Vec<u8>> = written_names(contents, b"CONFIG_").into_iter().collect();
        assert_eq!(
            names,
            [b"A".to_vec(), b"B".to_vec(), b"C".to_vec(), b"D".to_vec()]
        );
    }

    #[test]
    fn written_names_follow_the_prefix() {
        let names: Vec<Vec<u8>> = written_names(b"A=1\n# B is not set\n", b"")
            .into_iter()
            .collect();
        assert_eq!(names, [b"A".to_vec(), b"B".to_vec()]);
    }
}
