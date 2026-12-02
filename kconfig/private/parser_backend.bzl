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
commands, so a repository is generated in rounds: this code reads the
variables the parser reads of its own accord, the parser answers with
whatever else it is missing, this code reads it, and calls again. Each round
reruns the whole generation and asks for everything it can, so the rounds
are about one per level of `source` nesting (four for U-Boot). Only what the
parser asked for is read, and everything read is recorded as an input of the
repository: files through `watch`, environment variables through `getenv`.
This code runs no command either: the tree's `$(shell,...)` commands are
answered from the `shell` the repository was given, and one without an
answer is an error naming it. So a repository is a function of its inputs,
and reproducible. See `kconfig/private/parser/src/lib.rs` for the protocol.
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

# How a `$(shell,...)` command names the tree's directory in `shell` and in
# the manifest; the parser expands it to the path the request gives.
_SRCTREE = "$(srctree)"

def new_request(repository_ctx, command, kconfig, srctree, env = {}, shell = {}):
    """The request of a first round.

    The environment variables the parser reads on its own are read ahead,
    and the answers of the tree's `$(shell,...)` commands are given. The
    files are not: the parser asks for them, a level of `source` nesting a
    round, and each is recorded as an input as it is read.

    Args:
        repository_ctx: The repository rule's context.
        command: `"repository"` or `"overrides"`.
        kconfig: The path of the root Kconfig file.
        srctree: The path of the source tree.
        env: The variables the Kconfig tree is given, over the repository
            rule's environment (`repository_ctx.getenv`).
        shell: What the tree's `$(shell,...)` commands answer, by command,
            with `$(srctree)` for the tree's directory: the `shell` of a
            `kconfig.repo`, or what a manifest recorded.

    Returns:
        dict: The request, to be completed with the command's fields.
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
        "shell": {
            text.replace(_SRCTREE, str(srctree)): {"stdout": stdout}
            for text, stdout in shell.items()
        },
        "srctree": str(srctree),
    }
    return request

def seed_file(repository_ctx, request, path):
    """Read a file into the request ahead of the first round.

    Args:
        repository_ctx: The repository rule's context.
        request: From `new_request`.
        path: The path of the file, which is recorded as an input.
    """
    request["files"][str(path)] = _stat(repository_ctx, str(path))

def _stat(repository_ctx, path):
    """What the parser asks of a file: whether it exists, and its content, recorded as an input."""
    target = repository_ctx.path(path)
    if not target.exists:
        repository_ctx.watch(target)
        return {"content": None, "exists": False, "is_dir": False}
    if target.is_dir:
        repository_ctx.watch(target)
        return {"content": None, "exists": True, "is_dir": True}
    return {"content": repository_ctx.read(target), "exists": True, "is_dir": False}

def _unanswered_shell(commands, srctree):
    """The error for `$(shell,...)` commands the repository has no answer for."""
    lines = [
        "        {}: \"\",".format(json.encode(command.replace(str(srctree), _SRCTREE)))
        for command in commands
    ]
    return """\
The Kconfig tree runs `$(shell,...)` commands, which the repository rule does \
not run: the output of each is given by `shell` of its `kconfig.repo`, as the \
tree's own build would get it. These have none:

    shell = {{
{}
    }},

`$(srctree)` stands for the tree's directory. A command whose text has \
another's output in it is asked with `n` in its place until that one is \
answered.""".format("\n".join(lines))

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

def run_parser(repository_ctx, backend, request, env = {}):
    """Run the parser until it produces the repository's files.

    Args:
        repository_ctx: The repository rule's context.
        backend: From `select_backend`, `"wasm"` or `"native"`.
        request: From `new_request`, completed for its command.
        env: The variables the Kconfig tree is given, as `new_request` had
            them: a variable the parser asks for is answered from these before
            the repository rule's environment.

    Returns:
        dict: The parser's `ok` response: `files` maps repository paths to
            contents, `manifest` is the repository's manifest where there is one.
    """

    # What may wait on Bazel (a path into another repository) comes before
    # the parser is loaded, so the rounds, which are the expensive part, run
    # uninterrupted.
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
            request["files"][path] = _stat(repository_ctx, path)
        for name in response.get("env", []):
            request["env"][name] = env[name] if name in env else repository_ctx.getenv(name)

        # A `$(shell,...)` command the request has no answer for: nothing is
        # run, so there is none to give. While files are missing the parser
        # asks again, and may find more; once nothing else is, these are what
        # the repository lacks.
        commands = response.get("shell", [])
        if commands and not response.get("files") and not response.get("env"):
            fail(_unanswered_shell(commands, srctree))

    fail("The kconfig parser did not finish within {} rounds".format(_MAX_ROUNDS))

def write_files(repository_ctx, files):
    """Write the parser's output files into the repository.

    Args:
        repository_ctx: The repository rule's context.
        files: `path` to content, from an `ok` response.
    """
    for path, content in files.items():
        repository_ctx.file(path, content, executable = False, legacy_utf8 = False)
