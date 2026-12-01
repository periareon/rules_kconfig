"""The parser backends of the kconfig repository rules.

A release of rules_kconfig publishes the parser (kconfig/private/parser: the
Linux kernel's Kconfig parser and this repository's generators, in Rust)
twice: as `kconfig.wasm`, which Bazel 9.3 or newer runs through
`repository_ctx.execute_wasm` (`--experimental_repository_ctx_execute_wasm`),
and as a native build per platform, `kconfig_tool-<os>-<cpu>`, which any
Bazel runs through `repository_ctx.execute`. Both are the same program and
generate the same repository. The release bakes their URLs and integrities
into `parser/module.bzl`; the `kconfig` extension declares a repository for
each build, `kconfig_parser_wasm` and `kconfig_parser_tool_<os>_<cpu>`, the
same set on every host; and the repository rules fetch the one they run,
the module where Bazel can run it and the host's native build otherwise, or
where `RULES_KCONFIG_USE_WASM=0` asks for it. The others stay unfetched,
except by `bazel fetch --all` or `bazel vendor --all`, which take them all,
so that an output base or vendor directory can serve another host offline.

The parser cannot read files, list directories, read the environment or run
commands, so a repository is generated in rounds: this code reads the source
tree ahead (every directory's listing and every `Kconfig*` file) and the
variables the parser reads of its own accord, the parser answers with
whatever else it is missing, this code reads or runs it, and calls again.
Each round reruns the whole generation, so the first request carries as much
as can be known. Everything read is recorded as an input of the repository:
a source tree Bazel fetched whole, with one `watch_tree`, any other file by
file and directory by directory (see `_seed_tree`), environment variables
through `getenv`. See
`kconfig/private/parser/src/lib.rs` for the protocol.
"""

load(
    "//kconfig/private/parser:module.bzl",
    "MODULE_INTEGRITY",
    "MODULE_URL",
    "TOOL_INTEGRITIES",
    "TOOL_URLS",
)

# A module to use instead of the release's: the absolute path of a file, or a
# URL (`http://`, `https://`, `file://`), for instance the output of
# `bazel build --config=wasm32 @rules_kconfig//kconfig/private/parser:kconfig_wasm`.
# A source checkout of rules_kconfig has no builds of its own and needs this
# or `RULES_KCONFIG_TOOL`.
MODULE_ENV = "RULES_KCONFIG_WASM"

# The expected integrity (`sha256-<base64>`) of a module named by a URL in
# `RULES_KCONFIG_WASM`; optional.
MODULE_INTEGRITY_ENV = "RULES_KCONFIG_WASM_INTEGRITY"

# A native build to use instead of the release's, likewise: for instance the
# output of `bazel build @rules_kconfig//kconfig/private/parser:kconfig_tool`.
TOOL_ENV = "RULES_KCONFIG_TOOL"

# The expected integrity of a native build named by a URL in
# `RULES_KCONFIG_TOOL`; optional.
TOOL_INTEGRITY_ENV = "RULES_KCONFIG_TOOL_INTEGRITY"

# Whether to run the module where Bazel can: `0` (or `false`, `no`, `off`)
# takes the native build instead, where there is one, as Bazel interprets
# the module, which on a large tree is many times slower than the native
# build. Unset or `1` runs the module. Read only where Bazel can run the
# module; elsewhere the native build is the only one, and the variable is
# not looked at. A value that is neither is a warning, and reads as unset.
USE_WASM_ENV = "RULES_KCONFIG_USE_WASM"

_TRUE = ("1", "true", "yes", "on")
_FALSE = ("0", "false", "no", "off")

_EXPORT = "run"
_MEMORY_LIMIT = 512 * 1024 * 1024
_TIMEOUT = 600
_MAX_ROUNDS = 256

# Starlark has no `while`; a tree with more directories than this is an error.
_MAX_TREE_DIRS = 1000000

# The environment variables the parser reads of its own accord: the prefix
# of the symbols and the header of the `.config`. A Kconfig file may name any other, through `$(NAME)` or
# `option env=`; the parser asks for those as it meets them, like files.
_PARSER_ENV = [
    "CONFIG_",
    "KCONFIG_CONFIG_HEADER",
]

def _getenv(ctx, name):
    if hasattr(ctx, "getenv"):
        return ctx.getenv(name)
    return ctx.os.environ.get(name)

def _is_url(location):
    return location.startswith(("http://", "https://", "file://"))

def _is_windows(ctx):
    return ctx.os.name.lower().startswith("windows")

def host_key(ctx):
    """The `<os>-<cpu>` of the host, as `TOOL_URLS` keys it; None if unknown.

    Args:
        ctx: A module extension's or repository rule's context.

    Returns:
        str: For instance `"linux-x86_64"`.
    """
    os_name = ctx.os.name.lower()
    if os_name.startswith("linux"):
        os = "linux"
    elif os_name.startswith("mac"):
        os = "macos"
    elif os_name.startswith("windows"):
        os = "windows"
    else:
        return None
    arch = ctx.os.arch.lower()
    if arch in ("amd64", "x86_64", "x64"):
        cpu = "x86_64"
    elif arch in ("aarch64", "arm64"):
        cpu = "aarch64"
    else:
        return None
    return "{}-{}".format(os, cpu)

def tool_filename(ctx):
    """The name of a native build of this host in its repository.

    Args:
        ctx: A module extension's or repository rule's context.

    Returns:
        str: `kconfig_tool`, with `.exe` on Windows.
    """
    return "kconfig_tool.exe" if _is_windows(ctx) else "kconfig_tool"

def _release_tool_filename(key):
    """The name of a release's native build for a platform, as the release names it."""
    return "kconfig_tool-{}{}".format(key, ".exe" if key.startswith("windows") else "")

# The key under which the repository rules' `tools` carry a build of this
# host, the one `RULES_KCONFIG_TOOL` names, taken over the platform's.
HOST_TOOL_KEY = "host"

def _location(ctx, env, integrity_env, url, integrity):
    """Where a build comes from: the environment's override, the release's, or nowhere."""
    override = _getenv(ctx, env)
    if override:
        if _is_url(override):
            return struct(
                url = override,
                integrity = _getenv(ctx, integrity_env) or "",
                path = None,
            )
        return struct(url = None, integrity = "", path = override)
    if url and integrity:
        return struct(url = url, integrity = integrity, path = None)
    return None

def parser_builds(module_ctx):
    """The parser's builds, for the `kconfig` extension to declare a repository of each.

    The set does not depend on the host: the release's module and every
    native build the release carries, and whatever `RULES_KCONFIG_WASM` and
    `RULES_KCONFIG_TOOL` name. A build the release has no integrity for, as
    a source checkout has none, is left out rather than declared to fail.

    Args:
        module_ctx: The module extension's context.

    Returns:
        list of struct: Each `name` (of its repository), `output` (the
            file's name in it), `executable`, `key` (None for the module,
            `HOST_TOOL_KEY` for the host's own native build, or the
            `<os>-<cpu>` of a release's), and `location` (`url` and
            `integrity`, or `path`).
    """
    builds = []
    wasm = _location(module_ctx, MODULE_ENV, MODULE_INTEGRITY_ENV, MODULE_URL, MODULE_INTEGRITY)
    if wasm != None:
        builds.append(struct(
            name = "kconfig_parser_wasm",
            output = "kconfig.wasm",
            executable = False,
            key = None,
            location = wasm,
        ))
    host_tool = _location(module_ctx, TOOL_ENV, TOOL_INTEGRITY_ENV, None, "")
    if host_tool != None:
        builds.append(struct(
            name = "kconfig_parser_tool_" + HOST_TOOL_KEY,
            output = tool_filename(module_ctx),
            executable = True,
            key = HOST_TOOL_KEY,
            location = host_tool,
        ))
    for key in sorted(TOOL_URLS):
        if not TOOL_INTEGRITIES.get(key):
            continue
        builds.append(struct(
            name = "kconfig_parser_tool_" + key.replace("-", "_"),
            output = _release_tool_filename(key),
            executable = True,
            key = key,
            location = struct(url = TOOL_URLS[key], integrity = TOOL_INTEGRITIES[key], path = None),
        ))
    return builds

def _kconfig_parser_repository_impl(repository_ctx):
    attr = repository_ctx.attr
    if attr.path:
        source = repository_ctx.path(attr.path)
        repository_ctx.watch(source)
        if not source.exists:
            fail("{} names `{}`, which does not exist".format(TOOL_ENV if attr.executable else MODULE_ENV, attr.path))
        repository_ctx.symlink(source, attr.output)
    else:
        repository_ctx.download(
            url = attr.url,
            output = attr.output,
            integrity = attr.integrity,
            executable = attr.executable,
        )
    repository_ctx.file("BUILD.bazel", "exports_files({})\n".format(json.encode([attr.output])))

kconfig_parser_repository = repository_rule(
    doc = """\
Holds one build of the parser, the WebAssembly module or a native build for
one platform, downloaded from a release or taken from a local build. The
`kconfig` extension declares one per build; a repository rule fetches only
the one it runs.
""",
    implementation = _kconfig_parser_repository_impl,
    attrs = {
        "executable": attr.bool(
            doc = "Whether the build is a native one, to be executed.",
        ),
        "integrity": attr.string(
            doc = "The expected integrity of the build at `url`; may be empty.",
        ),
        "output": attr.string(
            doc = "The name of the build's file in the repository.",
            mandatory = True,
        ),
        "path": attr.string(
            doc = "The absolute path of a local build, used instead of `url`.",
        ),
        "url": attr.string(
            doc = "Where to download the build from.",
        ),
    },
)

def _use_wasm(repository_ctx):
    """Whether `RULES_KCONFIG_USE_WASM` allows the module; True when unset."""
    value = _getenv(repository_ctx, USE_WASM_ENV)
    if value == None or value.strip() == "" or value.strip().lower() in _TRUE:
        return True
    if value.strip().lower() in _FALSE:
        return False

    # buildifier: disable=print
    print("{} is '{}', which is neither of {} nor of {}; the module is used as if it were unset".format(
        USE_WASM_ENV,
        value,
        ", ".join(_TRUE),
        ", ".join(_FALSE),
    ))
    return True

def select_backend(repository_ctx):
    """Decide how to generate a repository.

    The WebAssembly module is used whenever Bazel can run it (Bazel 9.3 or
    newer with `--experimental_repository_ctx_execute_wasm`) and there is one,
    unless `RULES_KCONFIG_USE_WASM=0` (through `--repo_env`) asks for the
    native build; otherwise the native build, where there is one for the
    host, and the variable is not read. Only the build chosen is fetched. A
    release carries both; `RULES_KCONFIG_WASM` and `RULES_KCONFIG_TOOL` name
    them for a source checkout. Without either the repository cannot be
    generated.

    Args:
        repository_ctx: The repository rule's context. Its rule has the
            `wasm_module` attribute (a label, or None) and `tools` (labels
            to the `<os>-<cpu>` each is built for, or `HOST_TOOL_KEY`).

    Returns:
        struct: `name` is `"wasm"` or `"native"`; `module` is the path of the
            module for `"wasm"`, `tool` the path of the native build for
            `"native"`.
    """

    # The build is an input of the repository: a source checkout names one
    # that is rebuilt in place, and the repository is generated again with it.
    # Resolving a label fetches its repository, so only the chosen one is.
    def watched(label):
        path = repository_ctx.path(label)
        repository_ctx.watch(path)
        return path

    can_run_module = hasattr(repository_ctx, "execute_wasm")
    use_wasm = can_run_module and _use_wasm(repository_ctx)
    if use_wasm and repository_ctx.attr.wasm_module:
        return struct(
            name = "wasm",
            module = watched(repository_ctx.attr.wasm_module),
            tool = None,
        )
    tools = {key: label for label, key in repository_ctx.attr.tools.items()}
    key = host_key(repository_ctx)
    tool = tools.get(HOST_TOOL_KEY)
    if tool == None and key != None:
        tool = tools.get(key)
    if tool != None:
        return struct(
            name = "native",
            module = None,
            tool = watched(tool),
        )
    if not can_run_module:
        module_reason = "Bazel does not expose `execute_wasm` (Bazel 9.3 or newer with `--experimental_repository_ctx_execute_wasm`)"
    elif not use_wasm:
        module_reason = "{}={} asks for the native build".format(USE_WASM_ENV, _getenv(repository_ctx, USE_WASM_ENV))
    else:
        module_reason = "this checkout of rules_kconfig carries no module (build one with `bazel build --config=wasm32 @rules_kconfig//kconfig/private/parser:kconfig_wasm` and name it with {})".format(MODULE_ENV)
    if key == None:
        host = "{} {}, which no release has a native build for".format(repository_ctx.os.name, repository_ctx.os.arch)
    else:
        host = "`{}` (a release has them for {})".format(key, ", ".join(sorted(TOOL_URLS)))
    fail(
        "{} cannot be generated: neither build of the parser can be used. {}; ".format(repository_ctx.name, module_reason) +
        "and there is no native build for this host, {}; a source checkout needs ".format(host) +
        "`bazel build @rules_kconfig//kconfig/private/parser:kconfig_tool`, named with {}.".format(TOOL_ENV),
    )

def new_request(repository_ctx, command, kconfig, srctree, env = {}):
    """The request of a first round.

    The source tree is read ahead, every directory's listing and every
    `Kconfig*` file, and so are the environment variables the parser reads on
    its own, so that the first round sees the whole tree and only what cannot
    be known ahead takes another: `$(shell,...)` commands, files with other
    names, and variables a Kconfig names.

    Args:
        repository_ctx: The repository rule's context.
        command: `"repository"` or `"overrides"`.
        kconfig: The path of the root Kconfig file.
        srctree: The path of the source tree.
        env: The variables the Kconfig tree is given, over the repository
            rule's environment (`repository_ctx.getenv`).

    Returns:
        struct: `request`, the dict of the request, to be completed with the
            command's fields; `tree_watched`, whether the source tree is
            recorded as one input, in which case nothing under it is
            recorded by itself.
    """
    variables = dict(env)
    for name in _PARSER_ENV:
        if name not in variables:
            variables[name] = repository_ctx.getenv(name)
    request = {
        "command": command,
        "dirs": {},
        "env": variables,
        "files": {},
        "kconfig": str(kconfig),
        "shell": {},
        "srctree": str(srctree),
    }
    tree_watched = _seed_tree(repository_ctx, request, srctree)
    return struct(request = request, tree_watched = tree_watched)

def seed_file(repository_ctx, seeded, path):
    """Read a file into the request ahead of the first round.

    Args:
        repository_ctx: The repository rule's context.
        seeded: From `new_request`.
        path: The path of the file, which is recorded as an input.
    """
    seeded.request["files"][str(path)] = _stat(repository_ctx, str(path), seeded)

def _seed_tree(repository_ctx, request, srctree):
    """Read the source tree into the request ahead of the first round, and record it as an input.

    Every directory's listing and every `Kconfig*` file. A tree Bazel fetched
    (`_fetched`) is recorded whole, with one `watch_tree`: its files are what
    the fetch put there, and Bazel's digest of it follows a symlink into any
    directory, which the walk here first rules out leading out of the tree
    or back up it (a workspace's `bazel-out` leads into the output base, and
    into the repository being generated). Any other tree, the workspace's
    own or one a `local_repository` or `local_path_override` links, where
    such a symlink can appear after the fetch, is recorded as it is read:
    each directory's listing and each file, here and in `_stat`. A recorded
    input is a Skyframe dependency of its own, and on a large tree the
    thousands of them take longer than the parser.

    Args:
        repository_ctx: The repository rule's context.
        request: A request from `new_request`.
        srctree: The path of the source tree.

    Returns:
        bool: Whether the tree is recorded whole.
    """
    if _fetched(repository_ctx, srctree) and _walk(repository_ctx, request, srctree, "no"):
        repository_ctx.watch_tree(srctree)
        return True
    _walk(repository_ctx, request, srctree, "auto")
    return False

def _fetched(repository_ctx, srctree):
    """Whether the tree is in a repository Bazel fetched, holding what the fetch put there.

    Such a repository is a directory of the output base's `external/`, or an
    entry of the repo contents cache that its `external/<repo>` links to,
    an `<id>` directory beside its `<id>.recorded_inputs`. The symlink of a
    `local_repository` or a `local_path_override` leads to a directory of
    the user's, where a workspace's convenience symlinks can appear after
    the fetch; a vendored repository is not told apart from one.
    """
    external = repository_ctx.path("").dirname
    prefix = str(external) + "/"
    tree = str(srctree)
    if not tree.startswith(prefix):
        return False
    parts = tree[len(prefix):].split("/", 1)
    repo = external.get_child(parts[0]).realpath
    if str(repo) != str(external.realpath) + "/" + parts[0]:
        if not repo.dirname.get_child(repo.basename + ".recorded_inputs").exists:
            return False

    # Below the repository, the tree's own directories, not a symlink's.
    return str(srctree.realpath) == str(repo) + ("/" + parts[1] if len(parts) > 1 else "")

def _walk(repository_ctx, request, srctree, watch):
    """Read every directory's listing and every `Kconfig*` file into the request.

    A directory a symlink leads to outside the tree is not read (the parser
    asks for what it needs there), nor one read already; `.git` is not a
    source.

    Args:
        repository_ctx: The repository rule's context.
        request: A request from `new_request`.
        srctree: The path of the source tree.
        watch: That of `readdir` and `read`: `"no"` where the tree is
            recorded whole.

    Returns:
        bool: Whether every symlink to a directory stays in the tree and
            leads down it, which recording the tree whole needs.
    """

    # The parser asks for files under `srctree` as the request names it.
    def record(kind, path, value):
        request[kind][str(path)] = value

    tree_real = str(srctree.realpath)
    plain = True

    # Each directory with the real path of the one it was listed in.
    stack = [(srctree, None)]
    seen = {}
    for _ in range(_MAX_TREE_DIRS):
        if not stack:
            return plain
        directory, parent_real = stack.pop()
        real = str(directory.realpath)
        if real != tree_real and not real.startswith(tree_real + "/"):
            plain = False
            continue
        if parent_real != None and (real == parent_real or parent_real.startswith(real + "/")):
            plain = False
            continue
        if real in seen:
            continue
        seen[real] = True
        entries = directory.readdir(watch = watch)
        record("dirs", directory, [[entry.basename, entry.is_dir] for entry in entries])
        for entry in entries:
            if entry.is_dir:
                if entry.basename != ".git":
                    stack.append((entry, real))
            elif entry.basename.startswith("Kconfig"):
                record("files", entry, _file_info(repository_ctx, entry, watch))
    fail("{} has more than {} directories".format(srctree, _MAX_TREE_DIRS))

def host_independent(request, replayed = {}):
    """Whether a finished request took nothing from the host but its files.

    Files and environment variables are recorded inputs, so a repository that
    ran no `$(shell,...)` command is a function of its inputs, which lets it
    be shared through the repo contents cache
    (`repository_ctx.repo_metadata(reproducible = True)`).

    Args:
        request: The request `run_parser` finished with.
        replayed: The `$(shell,...)` answers the request was given from a
            manifest, which are a file's, not the host's.

    Returns:
        bool: Whether the repository is reproducible.
    """
    return not [command for command in request["shell"] if command not in replayed]

def _watch(seeded, path):
    """The `watch` of a read of `path`: none under a tree recorded whole."""
    tree = seeded.request["srctree"]
    if seeded.tree_watched and (path == tree or path.startswith(tree + "/")):
        return "no"
    return "auto"

def _file_info(repository_ctx, target, watch):
    """What the parser asks of a file: whether it exists, and its content.

    Recorded as an input unless `watch` is `"no"`.
    """
    if not target.exists:
        if watch != "no":
            repository_ctx.watch(target)
        return {"content": None, "exists": False, "is_dir": False}
    if target.is_dir:
        if watch != "no":
            repository_ctx.watch(target)
        return {"content": None, "exists": True, "is_dir": True}
    return {"content": repository_ctx.read(target, watch = watch), "exists": True, "is_dir": False}

def _stat(repository_ctx, path, seeded):
    """`_file_info` of a path the parser asked for, or of a file seeded ahead."""
    return _file_info(repository_ctx, repository_ctx.path(path), _watch(seeded, path))

def _shell(repository_ctx, command, srctree, env):
    """Run a `$(shell,...)` command as `conf` would, in the tree's variables."""
    if _is_windows(repository_ctx):
        argv = ["cmd.exe", "/c", command]
    else:
        argv = ["/bin/sh", "-c", command]
    result = repository_ctx.execute(
        argv,
        timeout = _TIMEOUT,
        environment = dict(env, srctree = str(srctree)),
        quiet = True,
        working_directory = str(srctree),
    )
    return {
        "return_code": result.return_code,
        "stderr": result.stderr,
        "stdout": result.stdout,
    }

def _call_wasm(repository_ctx, module, payload):
    """One round with the module."""
    result = repository_ctx.execute_wasm(
        module,
        _EXPORT,
        input = payload,
        timeout = _TIMEOUT,
        memory_limit = _MEMORY_LIMIT,
    )
    if result.return_code != 0:
        fail("The kconfig module failed (code {}): {}\n{}".format(
            result.return_code,
            result.error_message,
            result.output,
        ))
    return result.output

def _call_tool(repository_ctx, tool, scratch, payload):
    """One round with the native build: the request in a file, the response in another.

    `repository_ctx.execute` has no standard input, and its standard output
    is text; files carry the bytes through unchanged.
    """
    request_path = scratch.get_child("request.json")
    response_path = scratch.get_child("response.json")
    repository_ctx.file(request_path, payload, executable = False, legacy_utf8 = False)
    result = repository_ctx.execute(
        [tool, request_path, response_path],
        timeout = _TIMEOUT,
        quiet = True,
    )
    if result.return_code != 0:
        fail("The kconfig parser failed (code {}):\n{}".format(result.return_code, result.stderr))
    return repository_ctx.read(response_path, watch = "no")

def run_parser(repository_ctx, backend, seeded, env = {}):
    """Run the parser until it produces the repository's files.

    Args:
        repository_ctx: The repository rule's context.
        backend: From `select_backend`, `"wasm"` or `"native"`.
        seeded: From `new_request`, its request completed for its command.
        env: The variables the Kconfig tree is given, as `new_request` had
            them: a variable the parser asks for is answered from these before
            the repository rule's environment, and `$(shell,...)` commands run
            with them set.

    Returns:
        dict: The parser's `ok` response: `files` maps repository paths to
            contents, `manifest` is the repository's manifest where there is one.
    """

    # What may wait on Bazel (a path into another repository) comes before
    # the parser is loaded, so the rounds, which are the expensive part, run
    # uninterrupted.
    request = seeded.request
    srctree = repository_ctx.path(request["srctree"])
    module = None
    scratch = None
    if backend.name == "wasm":
        module = repository_ctx.load_wasm(backend.module)
    else:
        scratch = repository_ctx.path(".kconfig_parser")

    for _ in range(_MAX_ROUNDS):
        payload = json.encode(request)
        if module != None:
            output = _call_wasm(repository_ctx, module, payload)
        else:
            output = _call_tool(repository_ctx, backend.tool, scratch, payload)
        response = json.decode(output)
        status = response.get("status")
        if status == "ok":
            if scratch != None:
                repository_ctx.delete(scratch)
            return response
        if status == "error":
            fail("Failed to generate the kconfig repository:\n{}".format(response.get("message")))
        if status != "need":
            fail("The kconfig parser answered with an unknown status: {}".format(status))

        for path in response.get("files", []):
            request["files"][path] = _stat(repository_ctx, path, seeded)
        for command in response.get("shell", []):
            request["shell"][command] = _shell(repository_ctx, command, srctree, env)
        for name in response.get("env", []):
            request["env"][name] = env[name] if name in env else repository_ctx.getenv(name)

    fail("The kconfig parser did not finish within {} rounds".format(_MAX_ROUNDS))

def write_files(repository_ctx, files):
    """Write the parser's output files into the repository.

    Args:
        repository_ctx: The repository rule's context.
        files: `path` to content, from an `ok` response.
    """
    for path, content in files.items():
        repository_ctx.file(path, content, executable = False, legacy_utf8 = False)
