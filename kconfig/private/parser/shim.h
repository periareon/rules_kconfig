/* The surface of the kernel's parser the Rust module uses, and what the parser
 * asks of Rust in return. See shim.c for the C side and src/ffi.rs for the
 * Rust side. Every struct stays opaque to Rust: the accessors here are the
 * binding, so one declaration serves wasm32 and the 64-bit hosts alike. */
#ifndef RULES_KCONFIG_SHIM_H
#define RULES_KCONFIG_SHIM_H

#include <stddef.h>

struct symbol;
struct menu;

/* How a symbol's definition uses another (`kconfig_shim.symbol_refs`). */
enum kconfig_ref_op {
    /* As a condition, or the value of a bool or tristate. */
    KCONFIG_REF_OPERAND = 0,
    /* For its value: the default of an int, hex or string, or a bound of
     * a range. */
    KCONFIG_REF_VALUE = 1,
    /* `left` compared with `right`. */
    KCONFIG_REF_EQUAL = 2,
    KCONFIG_REF_UNEQUAL = 3,
    KCONFIG_REF_LTH = 4,
    KCONFIG_REF_LEQ = 5,
    KCONFIG_REF_GTH = 6,
    KCONFIG_REF_GEQ = 7,
};

struct kconfig_ref {
    struct symbol* left;
    /* The other side of a comparison, or NULL. */
    struct symbol* right;
    /* An `enum kconfig_ref_op`. */
    int op;
};

/* -- Provided by Rust --------------------------------------------------------
 *
 * The host of the round protocol: files, directories and the environment
 * as Starlark has provided them so far. What is not known yet is
 * answered with a placeholder and recorded. Strings returned are `malloc`ed
 * for the caller to `free`. */

/* The bytes of a file. `status` is 0 with the content (empty while unknown),
 * 1 when the file does not exist, 2 when it is a directory. */
char* kconfig_rust_read(const char* path, size_t* len, int* status);
int kconfig_rust_isdir(const char* path);
int kconfig_rust_exists(const char* path);
/* The variable's value, or NULL when unset or unknown. */
char* kconfig_rust_getenv(const char* name);

/* -- The parsers ------------------------------------------------------------
 *
 * The parser of each kernel release is linked in once, every exported name
 * under the release's prefix (kernel/prefix_<id>.h), and reached through its
 * table: `kconfig_shim_vtable` of shim.c, which the prefix renames too, and
 * which `kconfig_parsers` (parsers.c, generated) lists newest first, ending
 * in NULL. A parser keeps its state in globals and cannot start over: one
 * parse per process, or per instance of the WebAssembly module. */
struct kconfig_shim {
    /* The kernel release, "6.12", as `kconfig_version` names it. */
    const char* version;

    /* Parse the tree rooted at `filename`. 0 on success; 1 when the root
     * cannot be opened, with `errno` set; 2 when the parse failed, with the
     * message in `diagnostics`; 3 when a tree was parsed already. */
    int (*parse)(const char* filename);

    /* What the parser wrote to stderr so far. */
    const char* (*diagnostics)(size_t* len);

    /* The Kconfig files read while parsing, in order, relative to `srctree`
     * where they are under it. */
    const char* const* (*filenames)(size_t* count);

    /* Calculate the tree as one run of `conf` does, from the state the
     * parse left: `conf --defconfig` of the `.config` given as text, or
     * `conf --alldefconfig` when `text` is NULL. Everything read of a
     * symbol afterwards, and `config_contents`, is of that run. Nonzero on
     * failure. */
    int (*calculate)(const char* text, size_t len);

    /* The `.config` `conf_write` writes for the last `calculate`, once per
     * `calculate`: without its heading, and with the symbols it would
     * leave out when `write_invisible` is set (see
     * `kconfig_host_write_unset`); NULL on failure. */
    const char* (*config_contents)(size_t* len, int write_invisible);

    /* The symbol of every menu node, depth first in the order of the tree,
     * with repeats and without choices; `free` the array. */
    struct symbol** (*menu_symbols)(size_t* count);

    const char* (*symbol_name)(struct symbol* sym);
    /* The type: UNKNOWN 0, BOOL 1, TRISTATE 2, STRING 3, INT 4, HEX 5. */
    int (*symbol_type)(struct symbol* sym);
    /* The value as `conf` writes it, calculated (`sym_get_string_value`).
     * A symbol `config_contents` leaves out has no value, whatever this
     * returns. */
    const char* (*symbol_str_value)(struct symbol* sym);
    /* Whether a `.config` set the symbol. */
    int (*symbol_has_user_value)(struct symbol* sym);
    /* Whether a `.config` can set the symbol: it has a prompt whose
     * condition holds (calculated). */
    int (*symbol_visible)(struct symbol* sym);
    /* The user value of a bool or tristate: 0, 1 or 2. */
    int (*symbol_user_tri)(struct symbol* sym);
    /* The user value of any other type. */
    const char* (*symbol_user_str)(struct symbol* sym);
    /* The menu nodes defining the symbol; `free` the array. */
    struct menu** (*symbol_nodes)(struct symbol* sym, size_t* count);
    /* How the symbol's definition uses `$(shell,...)`, which the parser
     * does not run: bit 1 when a default's value comes from a command, bit
     * 2 when a condition (`depends on`, `if`) does. Either way the symbol
     * is for `symbol_set_default` to decide; a condition then holds. */
    int (*symbol_shell_use)(struct symbol* sym);
    /* Every symbol the definition is calculated from, constants included:
     * its dependencies, the symbols that select or imply it, its prompts'
     * and defaults' conditions and values, its ranges, its choice (or, of
     * a choice, its members) and the modules symbol of a tristate. A
     * default `symbol_set_default` replaced is not one. `free` the array. */
    struct kconfig_ref* (*symbol_refs)(struct symbol* sym, size_t* count);
    /* `symbol_refs` as the tree was last calculated, of the varying
     * symbols only and only where the definition turns on them: a term
     * that is `n` or `y` whatever they are (`n && X`, `y || X`) has none,
     * nor does a property whose condition never holds. Without one, the
     * symbol is what it was calculated to be whatever the varying symbols
     * are. `free` the array. */
    struct kconfig_ref* (*symbol_live_refs)(struct symbol* sym, size_t* count);
    /* Add the symbol to the varying ones: its value is not the tree's to
     * know, a build setting's or calculated from one. */
    void (*symbol_set_varying)(struct symbol* sym);
    /* No symbol is varying. */
    void (*clear_varying)(void);
    /* Whether the symbol is a constant, whose name is its value: a quoted
     * text of an expression, `y`, `m`, `n`, or a word no `config` defines
     * (a number). */
    int (*symbol_is_const)(struct symbol* sym);
    /* Replace the symbol's defaults with `value`, under its dependencies:
     * `y`, `m` or `n` for a bool or tristate, the text otherwise. It
     * applies from the next `calculate`. */
    void (*symbol_set_default)(struct symbol* sym, const char* value);
    /* Remember the symbol's defaults as they are, for `restore_defaults`
     * to put back after `symbol_set_default` was tried on it. */
    void (*symbol_save_defaults)(struct symbol* sym);
    /* Put back the defaults of every symbol saved, and forget them; they
     * apply from the next `calculate`. */
    void (*restore_defaults)(void);

    const char* (*menu_filename)(struct menu* menu);
    int (*menu_lineno)(struct menu* menu);
};

/* The table of the release shim.c is compiled for. */
extern const struct kconfig_shim kconfig_shim_vtable;

/* The tables of every release linked in, newest first, then NULL. */
extern const struct kconfig_shim* const kconfig_parsers[];

#endif
