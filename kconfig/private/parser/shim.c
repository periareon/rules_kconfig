/* The C side of the module: the kernel's parser of one release behind the
 * entry points of shim.h, and the host functions its libc calls are renamed
 * to (see host.h and the BUILD file of the `kernel_kconfig_<id>` repository),
 * served from Rust. The parsers of every release link into one program: this
 * file and the kernel's sources are compiled once per release, with the
 * release's prefix header (kernel/prefix_<id>.h) renaming every exported
 * name, and parsers.c lists the releases' tables for the Rust side.
 *
 * Files the parser opens come from Rust as bytes and are read as in-memory
 * streams; what it writes, the `.config` of `kconfig_shim_config_contents`,
 * stays in memory too, and so does what it prints to stderr, which is the
 * message a failed parse ends in. The patched exit sites report through
 * `kconfig_host_fail` rather than ending the process.
 *
 * The values are the kernel's at the release the parser was built from
 * (RULES_KCONFIG_KERNEL_MAJOR and _MINOR, which `kconfig_shim` of parser.bzl
 * defines); nothing here decides a value. The
 * internals the shim reads changed between the releases: before 5.x a menu
 * node knows its `struct file` and a symbol's nodes are its P_SYMBOL
 * properties; later a node has a `filename` and a symbol a list of menus. */
/* wasi-libc declares `mmap` only as emulated, and the parser's stub is its
 * stand-in. The shim keeps the libc's names: host.h renames them for the
 * parser's sources only. */
#define _WASI_EMULATED_MMAN
#define KCONFIG_HOST_IMPLEMENTATION
#include "shim.h"

#include <errno.h>
#include <stdarg.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/types.h>

#include "host.h"

/* The kernel's headers, which this file's warnings (see .bazelrc) do not
 * hold to: an inline function of 4.19's lkc.h has a parameter it does not
 * use. */
#pragma GCC diagnostic push
#pragma GCC diagnostic ignored "-Wunused-parameter"
#include "expr.h"
#include "list.h"
#include "lkc.h"
#if RULES_KCONFIG_KERNEL_MAJOR >= 5
/* The table of the symbols, which 4.19 has in lkc.h. */
#include "internal.h"
#endif
#pragma GCC diagnostic pop

#if RULES_KCONFIG_KERNEL_MAJOR < 5
#define KCONFIG_LEGACY_MENUS 1
#endif

#define KCONFIG_STRINGIFY_(x) #x
#define KCONFIG_STRINGIFY(x) KCONFIG_STRINGIFY_(x)

/* The type constants of shim.h. */
enum {
    KL_UNKNOWN = 0,
    KL_BOOL = 1,
    KL_TRISTATE = 2,
    KL_STRING = 3,
    KL_INT = 4,
    KL_HEX = 5
};

static int g_parsing;
static int g_parsed;
static int g_failed; /* a patched exit site was reached */

/* The name every `.config` is read through and the one `conf_write` writes
 * to, and what the parser prints to stderr. */
static const char CONFIG_NAME[] = "<kconfig>/.config";
static const char OUTPUT_NAME[] = "<kconfig>/output.config";
static const char STDERR_NAME[] = "<kconfig>/stderr";

/* -- Growable arrays of strings ---------------------------------------------
 */

struct strings {
    char** items;
    size_t len;
    size_t cap;
};

static void strings_push(struct strings* s, char* item) {
    if (s->len == s->cap) {
        s->cap = s->cap ? s->cap * 2 : 16;
        s->items = realloc(s->items, s->cap * sizeof(*s->items));
    }
    s->items[s->len++] = item;
}

/* -- A set of strings -------------------------------------------------------
 * Membership for a `strings`, which keeps the order: open addressing on an
 * FNV-1a hash. Walking the names opened so far on every open is quadratic
 * in the files of a tree, which the interpreter Bazel runs the module under
 * made visible. */

struct string_set {
    const char** slots;
    size_t cap; /* a power of two, or 0 */
    size_t len;
};

static uint32_t string_hash(const char* s) {
    uint32_t h = 2166136261u;
    for (; *s; s++) {
        h = (h ^ (unsigned char)*s) * 16777619u;
    }
    return h;
}

static void string_set_grow(struct string_set* set) {
    struct string_set grown = {NULL, set->cap ? set->cap * 2 : 64, 0};
    grown.slots = calloc(grown.cap, sizeof(*grown.slots));
    for (size_t i = 0; i < set->cap; i++) {
        const char* item = set->slots[i];
        if (item == NULL) {
            continue;
        }
        size_t j = string_hash(item) & (grown.cap - 1);
        while (grown.slots[j] != NULL) {
            j = (j + 1) & (grown.cap - 1);
        }
        grown.slots[j] = item;
        grown.len++;
    }
    free(set->slots);
    *set = grown;
}

/* Adds `item`, which must outlive the set, unless an equal string is in it;
 * whether it was added. */
static bool string_set_add(struct string_set* set, const char* item) {
    if ((set->len + 1) * 2 > set->cap) {
        string_set_grow(set);
    }
    size_t i = string_hash(item) & (set->cap - 1);
    while (set->slots[i] != NULL) {
        if (strcmp(set->slots[i], item) == 0) {
            return false;
        }
        i = (i + 1) & (set->cap - 1);
    }
    set->slots[i] = item;
    set->len++;
    return true;
}

/* The Kconfig files opened while parsing, in order and as a set. */
static struct strings g_filenames;
static struct string_set g_filename_set;

/* -- In-memory files --------------------------------------------------------
 */

struct memfile {
    char* name;
    char* data;
    size_t len;
    size_t cap;
    struct memfile* next;
};

static struct memfile* g_memfiles;

static struct memfile* memfile_find(const char* name) {
    for (struct memfile* f = g_memfiles; f; f = f->next) {
        if (strcmp(f->name, name) == 0) {
            return f;
        }
    }
    return NULL;
}

static struct memfile* memfile_create(const char* name) {
    struct memfile* f = memfile_find(name);
    if (f == NULL) {
        f = calloc(1, sizeof(*f));
        f->name = strdup(name);
        f->next = g_memfiles;
        g_memfiles = f;
    }
    f->len = 0;
    return f;
}

static void memfile_set(struct memfile* f, const char* data, size_t len) {
    free(f->data);
    f->data = malloc(len + 1);
    memcpy(f->data, data, len);
    f->data[len] = 0;
    f->len = len;
    f->cap = len + 1;
}

static void memfile_remove(const char* name) {
    for (struct memfile** p = &g_memfiles; *p; p = &(*p)->next) {
        if (strcmp((*p)->name, name) == 0) {
            struct memfile* f = *p;
            *p = f->next;
            free(f->name);
            free(f->data);
            free(f);
            return;
        }
    }
}

static void memfile_append(struct memfile* f, const char* buf, size_t size) {
    if (f->len + size + 1 > f->cap) {
        size_t cap = f->cap ? f->cap : 4096;
        while (cap < f->len + size + 1) {
            cap *= 2;
        }
        f->data = realloc(f->data, cap);
        f->cap = cap;
    }
    memcpy(f->data + f->len, buf, size);
    f->len += size;
    f->data[f->len] = 0;
}

/* -- Streams ---------------------------------------------------------------
 *
 * What the parser gets as a `FILE *`: a reader over bytes the stream owns,
 * or a writer appending to a memfile. The parser's stdio calls are renamed
 * to the functions below (host.h), which are the only ones that see these;
 * the libc's stdio never does, so nothing here depends on `fopencookie` or
 * `funopen`. `stderr` and `stdout` are the libc's, and go to the
 * diagnostics. */

struct stream {
    char* data; /* a reader's bytes, owned */
    size_t len;
    size_t pos;
    struct memfile* file; /* a writer's memfile */
    int error;
};

static struct stream* as_stream(FILE* f) { return (struct stream*)f; }

static bool is_console(FILE* f) { return f == stderr || f == stdout; }

/* Takes ownership of `data`, which has `len` bytes and a NUL after them. */
static FILE* open_reader_owned(char* data, size_t len) {
    struct stream* s = calloc(1, sizeof(*s));
    s->data = data;
    s->len = len;
    return (FILE*)s;
}

static FILE* open_reader(const char* data, size_t len) {
    char* copy = malloc(len + 1);
    memcpy(copy, data, len);
    copy[len] = 0;
    return open_reader_owned(copy, len);
}

static FILE* open_writer(struct memfile* f) {
    struct stream* s = calloc(1, sizeof(*s));
    s->file = f;
    return (FILE*)s;
}

static void diagnostic(const char* text, size_t len);

/* Append to a writer, or to the diagnostics for the console. */
static size_t stream_write(FILE* f, const char* buf, size_t size) {
    if (is_console(f)) {
        diagnostic(buf, size);
        return size;
    }
    struct stream* s = as_stream(f);
    if (s->file == NULL) {
        s->error = 1;
        return 0;
    }
    memfile_append(s->file, buf, size);
    return size;
}

int kconfig_host_fclose(FILE* f) {
    if (f == NULL || is_console(f)) {
        return 0;
    }
    struct stream* s = as_stream(f);
    free(s->data);
    free(s);
    return 0;
}

size_t kconfig_host_fread(void* ptr, size_t size, size_t nmemb, FILE* f) {
    if (is_console(f) || size == 0) {
        return 0;
    }
    struct stream* s = as_stream(f);
    if (s->data == NULL) {
        s->error = 1;
        return 0;
    }
    size_t want = size * nmemb;
    size_t left = s->len - s->pos;
    size_t take = want < left ? want : left;
    take -= take % size;
    memcpy(ptr, s->data + s->pos, take);
    s->pos += take;
    return take / size;
}

int kconfig_host_fgetc(FILE* f) {
    if (is_console(f)) {
        return EOF;
    }
    struct stream* s = as_stream(f);
    if (s->data == NULL || s->pos >= s->len) {
        return EOF;
    }
    return (unsigned char)s->data[s->pos++];
}

ssize_t kconfig_host_getline(char** lineptr, size_t* n, FILE* f) {
    if (is_console(f)) {
        return -1;
    }
    struct stream* s = as_stream(f);
    if (s->data == NULL || s->pos >= s->len) {
        return -1;
    }
    const char* start = s->data + s->pos;
    const char* newline = memchr(start, '\n', s->len - s->pos);
    size_t take = newline ? (size_t)(newline - start) + 1 : s->len - s->pos;
    if (*lineptr == NULL || *n < take + 1) {
        *n = take + 1;
        *lineptr = realloc(*lineptr, *n);
    }
    memcpy(*lineptr, start, take);
    (*lineptr)[take] = 0;
    s->pos += take;
    return (ssize_t)take;
}

size_t kconfig_host_fwrite(const void* ptr, size_t size, size_t nmemb,
                           FILE* f) {
    if (size == 0) {
        return 0;
    }
    return stream_write(f, ptr, size * nmemb) / size;
}

int kconfig_host_fputs(const char* text, FILE* f) {
    size_t len = strlen(text);
    return stream_write(f, text, len) == len ? 0 : EOF;
}

int kconfig_host_fputc(int c, FILE* f) {
    char byte = (char)c;
    return stream_write(f, &byte, 1) == 1 ? (unsigned char)c : EOF;
}

int kconfig_host_vfprintf(FILE* f, const char* format, va_list ap) {
    va_list copy;
    va_copy(copy, ap);
    int len = vsnprintf(NULL, 0, format, copy);
    va_end(copy);
    if (len < 0) {
        return len;
    }
    char* text = malloc((size_t)len + 1);
    vsnprintf(text, (size_t)len + 1, format, ap);
    stream_write(f, text, (size_t)len);
    free(text);
    return len;
}

int kconfig_host_fprintf(FILE* f, const char* format, ...) {
    va_list ap;
    va_start(ap, format);
    int len = kconfig_host_vfprintf(f, format, ap);
    va_end(ap);
    return len;
}

int kconfig_host_printf(const char* format, ...) {
    va_list ap;
    va_start(ap, format);
    int len = kconfig_host_vfprintf(stdout, format, ap);
    va_end(ap);
    return len;
}

int kconfig_host_fflush(FILE* f) {
    (void)f;
    return 0;
}

int kconfig_host_ferror(FILE* f) {
    return is_console(f) ? 0 : as_stream(f)->error;
}

void kconfig_host_clearerr(FILE* f) {
    if (!is_console(f)) {
        as_stream(f)->error = 0;
    }
}

char* kconfig_host_strndup(const char* s, size_t n) {
    size_t len = 0;
    while (len < n && s[len] != 0) {
        len++;
    }
    char* copy = malloc(len + 1);
    memcpy(copy, s, len);
    copy[len] = 0;
    return copy;
}

/* -- The host ---------------------------------------------------------------
 */

/* `\r\n` read as `\n`, so that a tree checked out with CRLF line endings
 * (Windows) parses as the same tree with LF; the kernel's lexer would keep
 * the `\r` in a variable's value (`VERSION := 7`). */
static size_t strip_carriage_returns(char* data, size_t len) {
    /* Most files have none; memchr finds the first a word at a time, where
     * the loop below goes a byte at a time. */
    const char* first = memchr(data, '\r', len);
    if (first == NULL) {
        return len;
    }
    size_t out = first - data;
    for (size_t i = out; i < len; i++) {
        if (data[i] == '\r' && i + 1 < len && data[i + 1] == '\n') {
            continue;
        }
        data[out++] = data[i];
    }
    if (out < len) {
        data[out] = 0;
    }
    return out;
}

FILE* kconfig_host_fopen(const char* path, const char* mode) {
    if (strchr(mode, 'w') || strchr(mode, 'a')) {
        return open_writer(memfile_create(path));
    }
    struct memfile* f = memfile_find(path);
    if (f != NULL) {
        return open_reader(f->data ? f->data : "", f->len);
    }
    /* The module has no working directory: a relative name is not a file,
     * and the parser then tries it under `srctree`. */
    if (path[0] != '/') {
        errno = ENOENT;
        return NULL;
    }
    size_t len = 0;
    int status = 0;
    char* data = kconfig_rust_read(path, &len, &status);
    if (status != 0 || data == NULL) {
        free(data);
        errno = ENOENT;
        return NULL;
    }
    if (g_parsing) {
        /* Relative to `srctree`, where the parser found the file under it. */
        const char* srctree = kconfig_host_getenv("srctree");
        size_t prefix = srctree != NULL ? strlen(srctree) : 0;
        const char* listed = path;
        if (prefix > 0 && strncmp(path, srctree, prefix) == 0 &&
            path[prefix] == '/') {
            listed = path + prefix + 1;
        }
        char* copy = strdup(listed);
        if (string_set_add(&g_filename_set, copy)) {
            strings_push(&g_filenames, copy);
        } else {
            free(copy);
        }
    }
    len = strip_carriage_returns(data, len);
    return open_reader_owned(data, len);
}

/* The values handed out, kept alive: the parser holds on to what `getenv`
 * returns. */
struct env_value {
    char* name;
    char* value;
    struct env_value* next;
};

static struct env_value* g_env_values;

char* kconfig_host_getenv(const char* name) {
    /* `conf_write` writes in place with this set, instead of through a
     * temporary file it would rename. */
    if (strcmp(name, "KCONFIG_OVERWRITECONFIG") == 0) {
        return "1";
    }
    /* The kernel's own knobs: the lexer's debug output, and warnings (or
     * errors, with KCONFIG_WERROR) for symbols a `.config` names that the
     * tree does not. The repository is generated the same whatever the
     * host's environment, so neither is read from it. */
    if (strcmp(name, "ZCONF_DEBUG") == 0 ||
        strcmp(name, "KCONFIG_WARN_UNKNOWN_SYMBOLS") == 0 ||
        strcmp(name, "KCONFIG_WERROR") == 0) {
        return NULL;
    }
    char* value = kconfig_rust_getenv(name);
    if (value == NULL) {
        return NULL;
    }
    for (struct env_value* e = g_env_values; e; e = e->next) {
        if (strcmp(e->name, name) == 0 && strcmp(e->value, value) == 0) {
            free(value);
            return e->value;
        }
    }
    struct env_value* e = malloc(sizeof(*e));
    e->name = strdup(name);
    e->value = value;
    e->next = g_env_values;
    g_env_values = e;
    return value;
}

/* Nothing is run for `$(shell,...)`: every command answers with one word,
 * which the parser reads as the name of a symbol wherever the output stands
 * for a value or a condition (`default $(shell,...)`,
 * `depends on $(shell,...)`), and which marks the symbols defined with a
 * command (`kconfig_shim_symbol_shell_use`): the repository gives each its
 * value (`kconfig_shim_symbol_set_default`), in place of its defaults. The
 * symbol is `y` (see `define_shell_word`), so a condition of a symbol so
 * decided holds. The word
 * is not `y` itself, so an `$(error-if,...)` over a command does not fire. */
static const char SHELL_WORD[] = "__shell__";

FILE* kconfig_host_popen(const char* command, const char* mode) {
    (void)command;
    (void)mode;
    return open_reader(SHELL_WORD, sizeof(SHELL_WORD) - 1);
}

int kconfig_host_pclose(FILE* stream) { return kconfig_host_fclose(stream); }

/* What the parser prints to stderr: its warnings, and the errors it then
 * fails on. */
static void diagnostic(const char* text, size_t len) {
    struct memfile* f = memfile_find(STDERR_NAME);
    if (f == NULL) {
        f = memfile_create(STDERR_NAME);
    }
    memfile_append(f, text, len);
}

void kconfig_host_perror(const char* prefix) {
    kconfig_host_fprintf(stderr, "%s: %s\n", prefix, strerror(errno));
}

void kconfig_host_fail(void) { g_failed = 1; }

/* Out of memory, or the root file missing, which `kconfig_shim_parse` rules
 * out first: nothing to return to. */
void kconfig_host_exit(int code) {
    (void)code;
    __builtin_trap();
}

int kconfig_host_stat(const char* path, struct stat* buf) {
    memset(buf, 0, sizeof(*buf));
    struct memfile* f = memfile_find(path);
    if (f != NULL) {
        buf->st_mode = S_IFREG | 0644;
        buf->st_size = (off_t)f->len;
        return 0;
    }
    /* The in-memory names are never the host's to answer for. */
    if (strncmp(path, "<kconfig>", strlen("<kconfig>")) == 0) {
        errno = ENOENT;
        return -1;
    }
    if (kconfig_rust_isdir(path)) {
        buf->st_mode = S_IFDIR | 0755;
        return 0;
    }
    if (kconfig_rust_exists(path)) {
        buf->st_mode = S_IFREG | 0644;
        return 0;
    }
    errno = ENOENT;
    return -1;
}

int kconfig_host_mkdir(const char* path, mode_t mode) {
    (void)path;
    (void)mode;
    return 0;
}

int kconfig_host_rename(const char* from, const char* to) {
    struct memfile* f = memfile_find(from);
    if (f == NULL) {
        errno = ENOENT;
        return -1;
    }
    memfile_remove(to);
    free(f->name);
    f->name = strdup(to);
    return 0;
}

int kconfig_host_unlink(const char* path) {
    memfile_remove(path);
    return 0;
}

pid_t kconfig_host_getpid(void) { return 1; }

void* kconfig_host_mmap(void* addr, size_t length, int prot, int flags, int fd,
                        off_t offset) {
    (void)addr;
    (void)length;
    (void)prot;
    (void)flags;
    (void)fd;
    (void)offset;
    errno = ENODEV;
    return MAP_FAILED;
}

int kconfig_host_munmap(void* addr, size_t length) {
    (void)addr;
    (void)length;
    return 0;
}

/* -- The parser -------------------------------------------------------------
 */

static struct menu* next_menu(struct menu* menu) {
    if (menu->list != NULL) {
        return menu->list;
    }
    while (menu != &rootmenu && menu->next == NULL) {
        menu = menu->parent;
    }
    return menu == &rootmenu ? NULL : menu->next;
}

/* A default of `value`, which applies where `visible` holds (NULL: always),
 * after the symbol's own. */
static void add_default(struct symbol* sym, struct symbol* value,
                        struct expr* visible) {
    struct property* prop = calloc(1, sizeof(*prop));
    prop->type = P_DEFAULT;
    prop->expr = expr_alloc_symbol(value);
    prop->visible.expr = visible;
#ifdef KCONFIG_LEGACY_MENUS
    prop->sym = sym;
#endif
    struct property** end = &sym->prop;
    while (*end != NULL) {
        prop->menu = (*end)->menu ? (*end)->menu : prop->menu;
        end = &(*end)->next;
    }
    *end = prop;
}

/* The word `$(shell,...)` answers with, as a symbol: `y`, without a menu
 * node, so that it is no symbol of the tree and is never written. */
static void define_shell_word(void) {
    struct symbol* sym = sym_find(SHELL_WORD);
    if (sym == NULL || sym->type != S_UNKNOWN) {
        return;
    }
    sym->type = S_BOOLEAN;
    add_default(sym, &symbol_yes, NULL);
}

static bool is_shell_symbol(const struct symbol* sym) {
    return sym != NULL && sym->name != NULL &&
           strstr(sym->name, SHELL_WORD) != NULL;
}

/* Whether the expression has the output of a `$(shell,...)` in it: the
 * word, or a name or string made with it. */
static bool expr_uses_shell(const struct expr* e) {
    if (e == NULL) {
        return false;
    }
    switch (e->type) {
        case E_OR:
        case E_AND:
            return expr_uses_shell(e->left.expr) ||
                   expr_uses_shell(e->right.expr);
        case E_NOT:
            return expr_uses_shell(e->left.expr);
        case E_SYMBOL:
            return is_shell_symbol(e->left.sym);
        case E_EQUAL:
        case E_UNEQUAL:
        case E_LTH:
        case E_LEQ:
        case E_GTH:
        case E_GEQ:
        case E_RANGE:
            return is_shell_symbol(e->left.sym) ||
                   is_shell_symbol(e->right.sym);
#ifdef KCONFIG_LEGACY_MENUS
        case E_LIST:
            return expr_uses_shell(e->left.expr) ||
                   is_shell_symbol(e->right.sym);
#endif
        default:
            return false;
    }
}

static int kconfig_shim_symbol_shell_use(struct symbol* sym) {
    int use = 0;
    if (expr_uses_shell(sym->dir_dep.expr)) {
        use |= 2;
    }
    for (struct property* prop = sym->prop; prop != NULL; prop = prop->next) {
        if (expr_uses_shell(prop->expr)) {
            use |= prop->type == P_DEFAULT ? 1 : 2;
        }
        if (expr_uses_shell(prop->visible.expr)) {
            use |= 2;
        }
    }
    return use;
}

/* -- What a symbol is calculated from -------------------------------------
 */

struct refs {
    struct kconfig_ref* items;
    size_t len;
    size_t cap;
};

static void refs_push(struct refs* refs, struct symbol* left,
                      struct symbol* right, int op) {
    if (left == NULL) {
        return;
    }
    if (refs->len == refs->cap) {
        refs->cap = refs->cap ? refs->cap * 2 : 8;
        refs->items = realloc(refs->items, refs->cap * sizeof(*refs->items));
    }
    struct kconfig_ref* ref = &refs->items[refs->len++];
    ref->left = left;
    ref->right = right;
    ref->op = op;
}

/* The symbols whose value follows a build setting, as Rust has found them
 * so far (`kconfig_shim_symbol_set_varying`): a set of pointers. */
static struct symbol** g_varying;
static size_t g_varying_cap;
static size_t g_varying_len;

static size_t varying_slot(struct symbol** table, size_t cap,
                           const struct symbol* sym) {
    size_t slot = ((uintptr_t)sym >> 4) * 0x9E3779B1u & (cap - 1);
    while (table[slot] != NULL && table[slot] != sym) {
        slot = (slot + 1) & (cap - 1);
    }
    return slot;
}

static bool is_varying(const struct symbol* sym) {
    return g_varying_len != 0 && sym != NULL &&
           g_varying[varying_slot(g_varying, g_varying_cap, sym)] == sym;
}

static void kconfig_shim_symbol_set_varying(struct symbol* sym) {
    if ((g_varying_len + 1) * 2 > g_varying_cap) {
        size_t cap = g_varying_cap ? g_varying_cap * 2 : 1024;
        struct symbol** table = calloc(cap, sizeof(*table));
        for (size_t i = 0; i < g_varying_cap; i++) {
            if (g_varying[i] != NULL) {
                table[varying_slot(table, cap, g_varying[i])] = g_varying[i];
            }
        }
        free(g_varying);
        g_varying = table;
        g_varying_cap = cap;
    }
    size_t slot = varying_slot(g_varying, g_varying_cap, sym);
    if (g_varying[slot] == NULL) {
        g_varying[slot] = sym;
        g_varying_len++;
    }
}

static void kconfig_shim_clear_varying(void) {
    free(g_varying);
    g_varying = NULL;
    g_varying_cap = 0;
    g_varying_len = 0;
}

/* What the expression is whatever the varying symbols are, with the rest as
 * calculated: `no`, `mod` or `yes`, or -1 when it turns on a varying one.
 * `n && X` is `n` and `y || X` is `y` for any X. */
static int expr_known(struct expr* e) {
    if (e == NULL) {
        return yes;
    }
    switch (e->type) {
        case E_AND: {
            int left = expr_known(e->left.expr);
            int right = expr_known(e->right.expr);
            if (left == no || right == no) {
                return no;
            }
            if (left < 0 || right < 0) {
                return -1;
            }
            return left < right ? left : right;
        }
        case E_OR: {
            int left = expr_known(e->left.expr);
            int right = expr_known(e->right.expr);
            if (left == yes || right == yes) {
                return yes;
            }
            if (left < 0 || right < 0) {
                return -1;
            }
            return left > right ? left : right;
        }
        case E_NOT: {
            int left = expr_known(e->left.expr);
            return left < 0 ? -1 : yes - left;
        }
        case E_SYMBOL:
            return is_varying(e->left.sym) ? -1 : (int)expr_calc_value(e);
        case E_EQUAL:
        case E_UNEQUAL:
        case E_LTH:
        case E_LEQ:
        case E_GTH:
        case E_GEQ:
            return is_varying(e->left.sym) || is_varying(e->right.sym)
                       ? -1
                       : (int)expr_calc_value(e);
        default:
            return -1;
    }
}

/* The symbols of an expression: `op` for one that stands on its own, the
 * comparison for the two sides of one. With `live`, only where the
 * expression turns on them: nothing of one `expr_known` knows. */
static void expr_refs(struct refs* refs, struct expr* e, int op, bool live) {
    if (e == NULL) {
        return;
    }
    if (live && e->type != E_RANGE
#ifdef KCONFIG_LEGACY_MENUS
        && e->type != E_LIST
#endif
        && expr_known(e) >= 0) {
        return;
    }
    switch (e->type) {
        case E_OR:
        case E_AND:
            expr_refs(refs, e->left.expr, op, live);
            expr_refs(refs, e->right.expr, op, live);
            break;
        case E_NOT:
            expr_refs(refs, e->left.expr, op, live);
            break;
        case E_SYMBOL:
            refs_push(refs, e->left.sym, NULL, op);
            break;
        case E_EQUAL:
            refs_push(refs, e->left.sym, e->right.sym, KCONFIG_REF_EQUAL);
            break;
        case E_UNEQUAL:
            refs_push(refs, e->left.sym, e->right.sym, KCONFIG_REF_UNEQUAL);
            break;
        case E_LTH:
            refs_push(refs, e->left.sym, e->right.sym, KCONFIG_REF_LTH);
            break;
        case E_LEQ:
            refs_push(refs, e->left.sym, e->right.sym, KCONFIG_REF_LEQ);
            break;
        case E_GTH:
            refs_push(refs, e->left.sym, e->right.sym, KCONFIG_REF_GTH);
            break;
        case E_GEQ:
            refs_push(refs, e->left.sym, e->right.sym, KCONFIG_REF_GEQ);
            break;
        case E_RANGE:
            if (!live || is_varying(e->left.sym)) {
                refs_push(refs, e->left.sym, NULL, KCONFIG_REF_VALUE);
            }
            if (!live || is_varying(e->right.sym)) {
                refs_push(refs, e->right.sym, NULL, KCONFIG_REF_VALUE);
            }
            break;
#ifdef KCONFIG_LEGACY_MENUS
        case E_LIST:
            expr_refs(refs, e->left.expr, op, live);
            if (!live || is_varying(e->right.sym)) {
                refs_push(refs, e->right.sym, NULL, op);
            }
            break;
#endif
        default:
            break;
    }
}

/* Whether the property never applies: a default `symbol_set_default` or
 * `restore_defaults` turned off. */
static bool prop_is_off(const struct property* prop) {
    const struct expr* visible = prop->visible.expr;
    return prop->type == P_DEFAULT && visible != NULL &&
           visible->type == E_SYMBOL && visible->left.sym == &symbol_no;
}

static void push_if(struct refs* refs, struct symbol* sym, bool live) {
    if (!live || is_varying(sym)) {
        refs_push(refs, sym, NULL, KCONFIG_REF_OPERAND);
    }
}

static struct kconfig_ref* symbol_refs(struct symbol* sym, size_t* count,
                                       bool live) {
    struct refs refs = {0};
    bool is_tri = sym->type == S_BOOLEAN || sym->type == S_TRISTATE;
    expr_refs(&refs, sym->dir_dep.expr, KCONFIG_REF_OPERAND, live);
    expr_refs(&refs, sym->rev_dep.expr, KCONFIG_REF_OPERAND, live);
    expr_refs(&refs, sym->implied.expr, KCONFIG_REF_OPERAND, live);
    for (struct property* prop = sym->prop; prop != NULL; prop = prop->next) {
        /* A `select` or an `imply` is of the symbol it names, which has it
         * in `rev_dep` or `implied`. */
        if (prop->type == P_SELECT || prop->type == P_IMPLY ||
            prop_is_off(prop)) {
            continue;
        }
#ifdef KCONFIG_LEGACY_MENUS
        /* Where the symbol is defined, which names the symbol itself. */
        if (prop->type == P_SYMBOL) {
            continue;
        }
#endif
        /* Nor does a property whose condition never holds apply. */
        if (live && expr_known(prop->visible.expr) == no) {
            continue;
        }
        expr_refs(&refs, prop->visible.expr, KCONFIG_REF_OPERAND, live);
        if (prop->type == P_DEFAULT && !is_tri) {
            /* The value of an int, hex or string is a symbol's. Any other
             * expression gives it none (`prop_get_symbol`), so nothing the
             * expression names is live. */
            struct expr* value = prop->expr;
            if (value != NULL && value->type == E_SYMBOL) {
                if (!live || is_varying(value->left.sym)) {
                    refs_push(&refs, value->left.sym, NULL, KCONFIG_REF_VALUE);
                }
            } else if (!live) {
                expr_refs(&refs, value, KCONFIG_REF_VALUE, false);
            }
        } else {
            expr_refs(&refs, prop->expr, KCONFIG_REF_OPERAND, live);
        }
    }
    /* `m` is `y` where the tree has no modules. */
    if (sym->type == S_TRISTATE && modules_sym != NULL) {
        push_if(&refs, modules_sym, live);
    }
    /* A member of a choice is what the choice makes of it, and the choice
     * what its members allow. */
#ifdef KCONFIG_LEGACY_MENUS
    if (sym_is_choice_value(sym)) {
        struct property* choice = sym_get_choice_prop(sym);
        if (choice != NULL) {
            push_if(&refs, prop_get_symbol(choice), live);
        }
    }
#else
    struct menu* choice = sym_get_choice_menu(sym);
    if (choice != NULL) {
        push_if(&refs, choice->sym, live);
    }
    if (sym_is_choice(sym)) {
        struct menu* menu;
        list_for_each_entry(menu, &sym->menus, link) {
            struct menu* child;
            menu_for_each_sub_entry(child, menu) {
                push_if(&refs, child->sym, live);
            }
        }
    }
#endif
    *count = refs.len;
    return refs.items;
}

static struct kconfig_ref* kconfig_shim_symbol_refs(struct symbol* sym,
                                                    size_t* count) {
    return symbol_refs(sym, count, false);
}

static struct kconfig_ref* kconfig_shim_symbol_live_refs(struct symbol* sym,
                                                         size_t* count) {
    /* A choice and its members are calculated through one another, each
     * with what the other is so far, so no term of theirs is known from
     * the values calculated: every varying symbol they name counts. */
    if (sym_is_choice(sym) || sym_is_choice_value(sym)) {
        struct kconfig_ref* refs = symbol_refs(sym, count, false);
        size_t kept = 0;
        for (size_t i = 0; i < *count; i++) {
            if (is_varying(refs[i].left) || is_varying(refs[i].right)) {
                refs[kept++] = refs[i];
            }
        }
        *count = kept;
        return refs;
    }
    return symbol_refs(sym, count, true);
}

static int kconfig_shim_symbol_is_const(struct symbol* sym) {
    /* A word no `config` defines reads as its own name: `40`. */
    return (sym->flags & SYMBOL_CONST) != 0 || sym->type == S_UNKNOWN;
}

static struct menu** kconfig_shim_symbol_nodes(struct symbol* sym,
                                               size_t* count);

/* The defaults stop applying, and `value` is one in each of the symbol's
 * definitions, under the definition's dependencies as `menu_finalize` gives
 * them to a `default` written there. */
static void kconfig_shim_symbol_set_default(struct symbol* sym,
                                            const char* value) {
    for (struct property* prop = sym->prop; prop != NULL; prop = prop->next) {
        if (prop->type == P_DEFAULT) {
            prop->visible.expr = expr_alloc_symbol(&symbol_no);
        }
    }
    struct symbol* constant = sym_lookup(value, SYMBOL_CONST);
    size_t count = 0;
    struct menu** nodes = kconfig_shim_symbol_nodes(sym, &count);
    for (size_t i = 0; i < count; i++) {
        struct expr* visible = nodes[i]->dep;
#ifdef KCONFIG_LEGACY_MENUS
        /* Before the expressions were shared, each owner had its copy,
         * and a property of a symbol that is no tristate its conditions
         * as a bool reads them. */
        visible = visible ? expr_copy(visible) : NULL;
        if (visible != NULL && sym->type != S_TRISTATE) {
            visible = expr_trans_bool(visible);
        }
#endif
        add_default(sym, constant, visible);
    }
    free(nodes);
}

/* The defaults of the symbols `kconfig_shim_symbol_save_defaults` was
 * called for, as they were: each property and the condition it had. */
struct saved_default {
    struct symbol* sym;
    struct property* prop;
    struct expr* visible;
    struct saved_default* next;
};

static struct saved_default* g_saved_defaults;

static void kconfig_shim_symbol_save_defaults(struct symbol* sym) {
    for (struct property* prop = sym->prop; prop != NULL; prop = prop->next) {
        if (prop->type != P_DEFAULT) {
            continue;
        }
        struct saved_default* saved = malloc(sizeof(*saved));
        saved->sym = sym;
        saved->prop = prop;
        saved->visible = prop->visible.expr;
        saved->next = g_saved_defaults;
        g_saved_defaults = saved;
    }
    /* A symbol without a default is saved as such, so that the ones given
     * to it since are taken back. */
    struct saved_default* marker = malloc(sizeof(*marker));
    marker->sym = sym;
    marker->prop = NULL;
    marker->visible = NULL;
    marker->next = g_saved_defaults;
    g_saved_defaults = marker;
}

static void kconfig_shim_restore_defaults(void) {
    /* The defaults given since the save never apply again... */
    for (struct saved_default* saved = g_saved_defaults; saved != NULL;
         saved = saved->next) {
        if (saved->prop != NULL) {
            continue;
        }
        for (struct property* prop = saved->sym->prop; prop != NULL;
             prop = prop->next) {
            if (prop->type == P_DEFAULT) {
                prop->visible.expr = expr_alloc_symbol(&symbol_no);
            }
        }
    }
    /* ...and the saved ones apply as they did. */
    while (g_saved_defaults != NULL) {
        struct saved_default* saved = g_saved_defaults;
        g_saved_defaults = saved->next;
        if (saved->prop != NULL) {
            saved->prop->visible.expr = saved->visible;
        }
        free(saved);
    }
}

static int kconfig_shim_parse(const char* filename) {
    if (g_parsed) {
        return 3;
    }
    g_parsed = 1;
    /* `conf_write` would print "configuration written to" on stdout. */
    conf_set_message_callback(NULL);
    /* The parser exits for a root file it cannot open; it is ruled out here. */
    FILE* root = kconfig_host_fopen(filename, "r");
    if (root == NULL) {
        return 1;
    }
    kconfig_host_fclose(root);
    g_parsing = 1;
    conf_parse(filename);
    g_parsing = 0;
    if (g_failed) {
        return 2;
    }
    define_shell_word();
    return 0;
}

static const char* kconfig_shim_diagnostics(size_t* len) {
    struct memfile* f = memfile_find(STDERR_NAME);
    *len = f ? f->len : 0;
    return f && f->data ? f->data : "";
}

static const char* const* kconfig_shim_filenames(size_t* count) {
    *count = g_filenames.len;
    return (const char* const*)g_filenames.items;
}

/* -- A calculation, as one run of `conf` --------------------------------------
 * `conf --defconfig=FILE` and `conf --alldefconfig` read the `.config`,
 * give the symbols it left out their defaults (`conf_set_all_new_symbols`,
 * which calculates the tree a second time) and write. What a symbol comes
 * to depends on that sequence and on the state it starts from: a choice
 * keeps what the file selected only until its second calculation, and a
 * choice's member is written by what an earlier calculation made visible.
 * So every calculation is that sequence from the state the parse left,
 * which is saved before the first: the values, the flags and what was
 * visible, per symbol. The properties are not part of it; a default
 * `symbol_set_default` gave stays. */

struct symbol_state {
    struct symbol* sym;
    struct symbol_value curr;
    struct symbol_value def[S_DEF_COUNT];
    tristate visible;
    tristate dir_dep;
    tristate rev_dep;
    tristate implied;
    int flags;
};

static struct symbol_state* g_states;
static size_t g_states_len;

/* The kernel's loop over its table of symbols, which this file's warnings
 * do not hold to: 6.12's compares an `int` with a size. */
#pragma GCC diagnostic push
#pragma GCC diagnostic ignored "-Wsign-compare"
static void save_symbol_states(void) {
    size_t cap = 1024;
    struct symbol* sym;
    g_states = malloc(cap * sizeof(*g_states));
#ifdef KCONFIG_LEGACY_MENUS
    int i;
    for_all_symbols(i, sym) {
#else
    for_all_symbols(sym) {
#endif
        if (g_states_len == cap) {
            cap *= 2;
            g_states = realloc(g_states, cap * sizeof(*g_states));
        }
        struct symbol_state* state = &g_states[g_states_len++];
        state->sym = sym;
        state->curr = sym->curr;
        memcpy(state->def, sym->def, sizeof(state->def));
        state->visible = sym->visible;
        state->dir_dep = sym->dir_dep.tri;
        state->rev_dep = sym->rev_dep.tri;
        state->implied = sym->implied.tri;
        state->flags = sym->flags;
    }
}
#pragma GCC diagnostic pop

static void restore_symbol_states(void) {
    if (g_states == NULL) {
        save_symbol_states();
        return;
    }
    for (size_t i = 0; i < g_states_len; i++) {
        const struct symbol_state* state = &g_states[i];
        struct symbol* sym = state->sym;
        /* The text a `.config` gave is the symbol's own copy. */
        if ((sym->type == S_INT || sym->type == S_HEX ||
             sym->type == S_STRING) &&
            sym->def[S_DEF_USER].val != state->def[S_DEF_USER].val) {
            free(sym->def[S_DEF_USER].val);
        }
        memcpy(sym->def, state->def, sizeof(state->def));
        /* The parser keeps its own copy of the modules symbol's value,
         * which follows the symbol's when that changes, so the two stay
         * together. */
        if (sym != modules_sym) {
            sym->curr = state->curr;
        }
        sym->visible = state->visible;
        sym->dir_dep.tri = state->dir_dep;
        sym->rev_dep.tri = state->rev_dep;
        sym->implied.tri = state->implied;
        sym->flags = state->flags;
    }
#ifndef KCONFIG_LEGACY_MENUS
    expr_invalidate_all();
#endif
}

static int kconfig_shim_calculate(const char* text, size_t len) {
    restore_symbol_states();
    if (text != NULL) {
        memfile_set(memfile_create(CONFIG_NAME), text, len);
        if (conf_read(CONFIG_NAME) != 0) {
            return 1;
        }
    } else {
        /* As `conf_parse` leaves it. */
#ifdef KCONFIG_LEGACY_MENUS
        sym_set_change_count(1);
#else
        conf_set_changed(true);
#endif
    }
#ifdef KCONFIG_LEGACY_MENUS
    conf_set_all_new_symbols(def_default);
#else
    /* `conf_set_all_new_symbols(def_default)` of conf.c, which gives no
     * symbol a value in this mode. */
    sym_clear_all_valid();
#endif
    return 0;
}

int kconfig_host_write_invisible = 0;

/* A symbol `conf_write` leaves out, as BusyBox's kconfig writes it: not
 * set, or the empty value of the type (`""`, `0`; a `hex` has none, and its
 * line is empty too). It has no value of its own, as a symbol is written as
 * soon as a prompt, a default or a `select` applies; one without a type is
 * no symbol of the repository, and is left out still. */
void kconfig_host_write_unset(FILE* out, struct symbol* sym) {
    switch (sym->type) {
        case S_BOOLEAN:
        case S_TRISTATE:
            kconfig_host_fprintf(out, "# CONFIG_%s is not set\n", sym->name);
            break;
        case S_INT:
            kconfig_host_fprintf(out, "CONFIG_%s=0\n", sym->name);
            break;
        case S_HEX:
            kconfig_host_fprintf(out, "CONFIG_%s=\n", sym->name);
            break;
        case S_STRING:
            kconfig_host_fprintf(out, "CONFIG_%s=\"\"\n", sym->name);
            break;
        default:
            break;
    }
}

static const char* kconfig_shim_config_contents(size_t* len,
                                                int write_invisible) {
    kconfig_host_write_invisible = write_invisible;
    int failed = conf_write(OUTPUT_NAME) != 0;
    kconfig_host_write_invisible = 0;
    if (failed) {
        return NULL;
    }
    struct memfile* f = memfile_find(OUTPUT_NAME);
    *len = f ? f->len : 0;
    return f && f->data ? f->data : "";
}

static struct symbol** kconfig_shim_menu_symbols(size_t* count) {
    size_t cap = 256;
    size_t len = 0;
    struct symbol** syms = malloc(cap * sizeof(*syms));
    for (struct menu* menu = rootmenu.list; menu != NULL;
         menu = next_menu(menu)) {
        struct symbol* sym = menu->sym;
        /* A choice is not a symbol of the repository, named or not. */
        if (sym == NULL || sym->name == NULL || sym_is_choice(sym)) {
            continue;
        }
        if (len == cap) {
            cap *= 2;
            syms = realloc(syms, cap * sizeof(*syms));
        }
        syms[len++] = sym;
    }
    *count = len;
    return syms;
}

static const char* kconfig_shim_symbol_name(struct symbol* sym) {
    return sym->name ? sym->name : "";
}

static int kconfig_shim_symbol_type(struct symbol* sym) {
    switch (sym->type) {
        case S_BOOLEAN:
            return KL_BOOL;
        case S_TRISTATE:
            return KL_TRISTATE;
        case S_INT:
            return KL_INT;
        case S_HEX:
            return KL_HEX;
        case S_STRING:
            return KL_STRING;
        default:
            return KL_UNKNOWN;
    }
}

static const char* kconfig_shim_symbol_str_value(struct symbol* sym) {
    sym_calc_value(sym);
    return sym_get_string_value(sym);
}

static int kconfig_shim_symbol_has_user_value(struct symbol* sym) {
    return sym_has_value(sym);
}

static int kconfig_shim_symbol_visible(struct symbol* sym) {
    sym_calc_value(sym);
    return sym->visible != no;
}

static int kconfig_shim_symbol_user_tri(struct symbol* sym) {
    return (int)sym->def[S_DEF_USER].tri;
}

static const char* kconfig_shim_symbol_user_str(struct symbol* sym) {
    const char* val = sym->def[S_DEF_USER].val;
    return val ? val : "";
}

static struct menu** push_node(struct menu** nodes, size_t* len, size_t* cap,
                               struct menu* menu) {
    if (*len == *cap) {
        *cap *= 2;
        nodes = realloc(nodes, *cap * sizeof(*nodes));
    }
    nodes[(*len)++] = menu;
    return nodes;
}

static struct menu** kconfig_shim_symbol_nodes(struct symbol* sym,
                                               size_t* count) {
    size_t cap = 4;
    size_t len = 0;
    struct menu** nodes = malloc(cap * sizeof(*nodes));
#ifdef KCONFIG_LEGACY_MENUS
    struct property* prop;
    for_all_properties(sym, prop, P_SYMBOL) {
        nodes = push_node(nodes, &len, &cap, prop->menu);
    }
#else
    struct menu* menu;
    list_for_each_entry(menu, &sym->menus, link) {
        nodes = push_node(nodes, &len, &cap, menu);
    }
#endif
    *count = len;
    return nodes;
}

static const char* kconfig_shim_menu_filename(struct menu* menu) {
#ifdef KCONFIG_LEGACY_MENUS
    return menu->file && menu->file->name ? menu->file->name : "";
#else
    return menu->filename ? menu->filename : "";
#endif
}

static int kconfig_shim_menu_lineno(struct menu* menu) { return menu->lineno; }

/* The entry points, as the Rust side reaches them (shim.h); under the prefix
 * of the release (kernel/prefix_<id>.h), and listed by parsers.c. */
const struct kconfig_shim kconfig_shim_vtable = {
    .version =
        KCONFIG_STRINGIFY(RULES_KCONFIG_KERNEL_MAJOR) "." KCONFIG_STRINGIFY(
            RULES_KCONFIG_KERNEL_MINOR),
    .parse = kconfig_shim_parse,
    .diagnostics = kconfig_shim_diagnostics,
    .filenames = kconfig_shim_filenames,
    .calculate = kconfig_shim_calculate,
    .config_contents = kconfig_shim_config_contents,
    .menu_symbols = kconfig_shim_menu_symbols,
    .symbol_name = kconfig_shim_symbol_name,
    .symbol_type = kconfig_shim_symbol_type,
    .symbol_str_value = kconfig_shim_symbol_str_value,
    .symbol_has_user_value = kconfig_shim_symbol_has_user_value,
    .symbol_visible = kconfig_shim_symbol_visible,
    .symbol_user_tri = kconfig_shim_symbol_user_tri,
    .symbol_user_str = kconfig_shim_symbol_user_str,
    .symbol_nodes = kconfig_shim_symbol_nodes,
    .symbol_shell_use = kconfig_shim_symbol_shell_use,
    .symbol_refs = kconfig_shim_symbol_refs,
    .symbol_live_refs = kconfig_shim_symbol_live_refs,
    .symbol_set_varying = kconfig_shim_symbol_set_varying,
    .clear_varying = kconfig_shim_clear_varying,
    .symbol_is_const = kconfig_shim_symbol_is_const,
    .symbol_set_default = kconfig_shim_symbol_set_default,
    .symbol_save_defaults = kconfig_shim_symbol_save_defaults,
    .restore_defaults = kconfig_shim_restore_defaults,
    .menu_filename = kconfig_shim_menu_filename,
    .menu_lineno = kconfig_shim_menu_lineno,
};
