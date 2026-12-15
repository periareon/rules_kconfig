//! Tests of the parser, run natively as `kconfig_tool`, at one version.
//!
//! A small host answers the tool's requests from the filesystem the way the
//! Starlark loop does, one process per round, and the files it produces are
//! compared with the golden files under `testdata/<version>/`, which fix the
//! repository the parser of that kernel release generates for each tree. The
//! release is `KCONFIG_VERSION`, which every request names as its
//! `parser_version`, as the repository rules do; the tool `KCONFIG_TOOL` has
//! the parsers of every release. To regenerate the goldens after a deliberate
//! change, run the test with `KCONFIG_PARSER_GOLDENS` naming the absolute
//! path of `testdata` (as a `--test_env`; the sandbox lets the test write
//! there), and review the diff.
//!
//! The trees use what the kernel's parser accepts: `source` with a path, no
//! globs and no `rsource`, which were kconfiglib's own; and `modules` as the
//! release spells it, a property since 6.10 and `option modules` before.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use runfiles::{Runfiles, rlocation};
use serde_json::{Map, Value, json};

/// The variables `new_request` in `parser_backend.bzl` looks up ahead of the
/// first round: the ones the module reads of its own accord.
const PARSER_ENV: [&str; 2] = ["CONFIG_", "KCONFIG_CONFIG_HEADER"];

/// The kernel release the tool under test is built from.
fn version() -> String {
    std::env::var("KCONFIG_VERSION").expect("KCONFIG_VERSION names the release under test")
}

fn version_tuple() -> (u32, u32) {
    let version = version();
    let mut parts = version.split('.').map(|part| part.parse::<u32>().unwrap());
    (parts.next().unwrap(), parts.next().unwrap())
}

/// How the release declares the modules symbol.
fn modules() -> &'static str {
    if version_tuple() >= (6, 10) {
        "modules"
    } else {
        "option modules"
    }
}

fn runfile(variable: &str) -> PathBuf {
    let runfiles = Runfiles::create().expect("the runfiles");
    let rlocationpath = std::env::var(variable).unwrap_or_else(|_| panic!("{variable} is set"));
    let path = rlocation!(runfiles, &rlocationpath)
        .unwrap_or_else(|| panic!("{rlocationpath} is in the runfiles"));
    assert!(path.exists(), "{} exists", path.display());
    path
}

/// The native build of the module.
fn tool() -> PathBuf {
    runfile("KCONFIG_TOOL")
}

/// `testdata/<version>`: the directory of the file `KCONFIG_TESTDATA` names,
/// which is in one of its cases.
fn testdata() -> PathBuf {
    runfile("KCONFIG_TESTDATA")
        .parent()
        .and_then(Path::parent)
        .expect("KCONFIG_TESTDATA is a file of a case")
        .to_path_buf()
}

/// A fresh directory for a test, under Bazel's `TEST_TMPDIR`.
fn tmp_path(name: &str) -> PathBuf {
    let base = std::env::var_os("TEST_TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let path = base.join("parser_test").join(name);
    if path.exists() {
        std::fs::remove_dir_all(&path).unwrap();
    }
    std::fs::create_dir_all(&path).unwrap();
    path
}

/// One round: the tool's response to a request.
fn run_tool(payload: &[u8]) -> Vec<u8> {
    let mut child = Command::new(tool())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the tool starts");
    child.stdin.take().unwrap().write_all(payload).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn parse(response: &[u8]) -> Value {
    serde_json::from_slice(response)
        .unwrap_or_else(|error| panic!("{error}: {}", String::from_utf8_lossy(response)))
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .unwrap_or_else(|| panic!("{value} is an array"))
        .iter()
        .map(|item| item.as_str().unwrap().to_string())
        .collect()
}

/// Answers the module's requests from the filesystem, like Starlark.
struct Host {
    rounds: usize,
    first_response: Option<Value>,
    /// Every `need` response, in order.
    needs: Vec<Value>,
    /// Variables as the host has them, over the process environment: a
    /// value, or `None` for one unset.
    env: BTreeMap<String, Option<String>>,
}

impl Host {
    fn new() -> Self {
        Host {
            rounds: 0,
            first_response: None,
            needs: Vec::new(),
            env: BTreeMap::new(),
        }
    }

    fn with_env(mut self, name: &str, value: Option<&str>) -> Self {
        self.env.insert(name.to_string(), value.map(str::to_string));
        self
    }

    fn getenv(&self, name: &str) -> Value {
        let value = match self.env.get(name) {
            Some(value) => value.clone(),
            None => std::env::var(name).ok(),
        };
        value.map(Value::String).unwrap_or(Value::Null)
    }

    /// Call the tool until it answers with something other than `need`.
    fn run(&mut self, mut request: Value) -> Value {
        for _ in 0..32 {
            self.rounds += 1;
            let response = parse(&run_tool(&serde_json::to_vec(&request).unwrap()));
            if self.first_response.is_none() {
                self.first_response = Some(response.clone());
            }
            if response["status"] != "need" {
                return response;
            }
            self.needs.push(response.clone());
            for path in strings(&response["files"]) {
                request["files"][&path] = Self::stat(Path::new(&path));
            }
            for name in strings(&response["env"]) {
                request["env"][&name] = self.getenv(&name);
            }
        }
        panic!("the module did not finish");
    }

    fn stat(path: &Path) -> Value {
        if !path.exists() {
            return json!({"exists": false, "is_dir": false, "content": null});
        }
        if path.is_dir() {
            return json!({"exists": true, "is_dir": true, "content": null});
        }
        // The file's bytes, as Bazel hands them over.
        let content = String::from_utf8_lossy(&std::fs::read(path).unwrap()).into_owned();
        json!({"exists": true, "is_dir": false, "content": content})
    }

    fn listdir(path: &Path) -> Value {
        if !path.is_dir() {
            return Value::Null;
        }
        let entries: Vec<Value> = std::fs::read_dir(path)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                json!([entry.file_name().to_string_lossy(), entry.path().is_dir()])
            })
            .collect();
        Value::Array(entries)
    }

    /// Fill a request as `new_request` in `parser_backend.bzl` does: every
    /// directory's listing, every `Kconfig*` file and the module's variables.
    fn seed(&self, request: &mut Value, srctree: &Path) {
        for name in PARSER_ENV {
            request["env"][name] = self.getenv(name);
        }
        let mut directories = vec![srctree.to_path_buf()];
        while let Some(directory) = directories.pop() {
            request["dirs"][host_path(&directory)] = Self::listdir(&directory);
            for entry in std::fs::read_dir(&directory).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    directories.push(path);
                } else if path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("Kconfig")
                {
                    request["files"][host_path(&path)] = Self::stat(&path);
                }
            }
        }
    }
}

/// A path as Starlark gives one to the tool: absolute, with `/` between its
/// names on every host (`str(repository_ctx.path(...))` on Windows is
/// `C:/...`), which the tool's own paths follow.
fn host_path(path: &Path) -> String {
    std::path::absolute(path)
        .unwrap()
        .to_string_lossy()
        .replace('\\', "/")
}

fn object(fields: Value) -> Map<String, Value> {
    match fields {
        Value::Object(map) => map,
        other => panic!("{other} is an object"),
    }
}

fn request(command: &str, kconfig: &Path, srctree: Option<&Path>, fields: Value) -> Value {
    let srctree = srctree.unwrap_or_else(|| kconfig.parent().unwrap());
    let mut request = object(json!({
        "command": command,
        "env": {},
        "srctree": host_path(srctree),
        "kconfig": host_path(kconfig),
        "files": {},
        "dirs": {},
        "parser_version": version(),
    }));
    request.extend(object(fields));
    Value::Object(request)
}

fn repository_request(kconfig: &Path, fields: Value) -> Value {
    let mut request = object(request(
        "repository",
        kconfig,
        None,
        json!({
            "repo_name": "test_kconfig",
            "defaults": null,
            "config_ws_path": null,
            "settings_labels": {},
            "settings_options": {},
            "settings_values": {},
        }),
    ));
    request.extend(object(fields));
    Value::Object(request)
}

/// A `repository_request` for `tree`, with the values its symbols need.
fn tree_request(kconfig: &Path, fields: Value) -> Value {
    let mut request = object(repository_request(
        kconfig,
        json!({"settings_values": tree_values()}),
    ));
    request.extend(object(fields));
    Value::Object(request)
}

fn decoded_files(response: &Value) -> BTreeMap<String, String> {
    assert_eq!(response["status"], "ok", "{response}");
    response["files"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(name, content)| (name.clone(), content.as_str().unwrap().to_string()))
        .collect()
}

fn write_tree(root: &Path, files: &[(&str, String)]) {
    for (name, content) in files {
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
}

/// The values of the symbols of `tree` whose default a `$(shell,...)`
/// command would give, which every repository of it is given as its
/// `settings_values`: no command is run.
fn tree_values() -> Value {
    json!({"CONFIG_TAINTED": "from-shell", "CONFIG_INDIRECT": "7"})
}

fn tree() -> Vec<(&'static str, String)> {
    vec![
        (
            "Kconfig",
            r#"mainmenu "Module test"

config FOO
    bool "Enable FOO"
    default n

config COUNT
    int "Count"
    default 3

config LABEL
    string "Label"
    default "héllo"

config ADDR
    hex "Address"
    default 0x1000

config MODULES
    bool
    default y
    {modules}

menu "Drivers"
source "drivers/a/Kconfig"
source "drivers/b/Kconfig"
endmenu

source "extra/Kconfig.extra"

config TAINTED
    string "Tainted"
    default "$(shell,echo from-shell)"

VERSION := $(shell,echo 7)

config INDIRECT
    int "Through a variable"
    default $(VERSION)

choice
    prompt "Pick one"
    default PICK_A

config PICK_A
    bool "A"

config PICK_B
    bool "B"

endchoice
"#
            .replace("{modules}", modules()),
        ),
        (
            "drivers/a/Kconfig",
            "config DRIVER_A\n    tristate \"Driver A\"\n    default y\n".to_string(),
        ),
        (
            "drivers/b/Kconfig",
            "config DRIVER_B\n    bool \"Driver B\"\n    depends on FOO\n    default y\n\n\
             config DRIVER_B_RANGE\n    int \"Ranged\"\n    range 2 9\n    depends on DRIVER_B\n"
                .to_string(),
        ),
        (
            "extra/Kconfig.extra",
            "config EXTRA\n    int \"Extra\"\n    default 7\n\n\
             config QUOTED\n    string \"Quoted\"\n    default \"with \\\"quotes\\\" and \\\\ backslash\"\n"
                .to_string(),
        ),
    ]
}

/// The expected files of a case, by their name in the repository.
fn golden(case: &str) -> BTreeMap<String, String> {
    let root = testdata().join(case);
    let mut files = BTreeMap::new();
    let mut directories = vec![root.clone()];
    while let Some(directory) = directories.pop() {
        for entry in std::fs::read_dir(&directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                directories.push(path);
                continue;
            }
            let relative = path
                .strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if let Some(name) = relative.strip_suffix(".golden") {
                // As text: a checkout on Windows may have given the goldens
                // CRLF line endings, and the tool writes LF.
                let content = std::fs::read_to_string(&path)
                    .unwrap()
                    .replace("\r\n", "\n");
                files.insert(name.to_string(), content);
            }
        }
    }
    files
}

/// Compare the files of a response with the case's goldens, or rewrite them.
/// The files with the manifest's `srctree`, the tree's path on this host,
/// as a placeholder, for the goldens.
fn without_srctree(files: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    const KEY: &str = "\"srctree\": \"";
    let mut files = files.clone();
    if let Some(manifest) = files.get_mut("kconfig.manifest.json")
        && let Some(start) = manifest.find(KEY)
    {
        let value = start + KEY.len();
        if let Some(len) = manifest[value..].find('"') {
            manifest.replace_range(value..value + len, "<srctree>");
        }
    }
    files
}

fn assert_golden(case: &str, actual: &BTreeMap<String, String>) {
    let actual = &without_srctree(actual);
    if let Some(update) =
        std::env::var_os("KCONFIG_PARSER_GOLDENS").filter(|value| !value.is_empty())
    {
        let root = PathBuf::from(update).join(version()).join(case);
        if root.exists() {
            std::fs::remove_dir_all(&root).unwrap();
        }
        for (name, content) in actual {
            let path = root.join(format!("{name}.golden"));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        return;
    }
    let expected = golden(case);
    assert_eq!(
        actual.keys().collect::<Vec<_>>(),
        expected.keys().collect::<Vec<_>>()
    );
    for (name, content) in &expected {
        assert_eq!(&actual[name], content, "{case}/{name}");
    }
}

fn contains(files: &BTreeMap<String, String>, name: &str, needle: &str) -> bool {
    files[name].contains(needle)
}

// `command: repository` produces the repository of the goldens.

/// A tree with sources, a choice, a shell macro and a variable made of one.
#[test]
fn repository() {
    let tmp = tmp_path("repository");
    write_tree(&tmp, &tree());
    let mut host = Host::new();
    let response = host.run(tree_request(
        &tmp.join("Kconfig"),
        json!({"settings_options": {"CONFIG_COUNT": ["1", "3"]}}),
    ));
    let files = decoded_files(&response);
    assert_golden("options", &files);
    assert_eq!(
        response["manifest"]["files"],
        json!([
            "Kconfig",
            "drivers/a/Kconfig",
            "drivers/b/Kconfig",
            "extra/Kconfig.extra"
        ])
    );
    assert!(contains(&files, "BUILD.bazel", "default = \"héllo\""));
    // The symbols a command would give a default have the values given.
    assert!(contains(
        &files,
        "BUILD.bazel",
        "name = \"CONFIG_TAINTED\",\n    build_setting_default = \"from-shell\","
    ));
    assert!(contains(
        &files,
        "BUILD.bazel",
        "name = \"CONFIG_INDIRECT\",\n    build_setting_default = 7,"
    ));
    assert_eq!(response["manifest"]["settings_values"], tree_values());
}

/// Labeled symbols become aliases, in the BUILD file and the manifest.
#[test]
fn labels() {
    let tmp = tmp_path("labels");
    write_tree(&tmp, &tree());
    let labels = json!({"CONFIG_TAINTED": "@//:tainted", "CONFIG_COUNT": "@//:count"});
    let response = Host::new().run(tree_request(
        &tmp.join("Kconfig"),
        json!({"settings_labels": labels}),
    ));
    let files = decoded_files(&response);
    assert_golden("labels", &files);
    assert_eq!(response["manifest"]["settings_labels"], labels);
}

/// The first round asks for the root file; sources follow as they are found.
#[test]
fn rounds() {
    let tmp = tmp_path("rounds");
    write_tree(&tmp, &tree());
    let mut host = Host::new();
    host.run(tree_request(&tmp.join("Kconfig"), json!({})));
    let first = host.first_response.as_ref().unwrap();
    assert_eq!(first["status"], "need");
    assert_eq!(first["files"], json!([host_path(&tmp.join("Kconfig"))]));
    assert!(
        2 < host.rounds && host.rounds <= 8,
        "{} rounds",
        host.rounds
    );
}

fn level_tree() -> Vec<(&'static str, String)> {
    let mut tree = vec![(
        "Kconfig",
        (0..3)
            .map(|i| format!("source \"level1/{i}/Kconfig\"\n"))
            .collect::<String>(),
    )];
    let level1: [&str; 3] = ["level1/0/Kconfig", "level1/1/Kconfig", "level1/2/Kconfig"];
    let level2: [&str; 3] = ["level2/0/Kconfig", "level2/1/Kconfig", "level2/2/Kconfig"];
    for i in 0..3 {
        tree.push((
            level1[i],
            format!("config L1_{i}\n\tbool\nsource \"level2/{i}/Kconfig\"\n"),
        ));
        tree.push((level2[i], format!("config L2_{i}\n\tbool\n\tdefault y\n")));
    }
    tree
}

fn sorted_files(tree: &[(&str, String)]) -> Vec<String> {
    let mut names: Vec<String> = tree.iter().map(|(name, _)| name.to_string()).collect();
    names.sort();
    names
}

fn sorted_strings(value: &Value) -> Vec<String> {
    let mut items: Vec<String> = strings(value)
        .into_iter()
        .map(|item| item.replace('\\', "/"))
        .collect();
    items.sort();
    items
}

/// Rounds go by the depth of the tree, not the number of files in it.
#[test]
fn a_round_finds_every_file_at_its_level() {
    let tmp = tmp_path("a_round_finds_every_file_at_its_level");
    let tree = level_tree();
    write_tree(&tmp, &tree);
    let mut host = Host::new();
    let response = host.run(repository_request(&tmp.join("Kconfig"), json!({})));
    assert_eq!(response["status"], "ok");
    let level = |prefix: &str| -> Vec<String> {
        let mut paths: Vec<String> = (0..3)
            .map(|i| host_path(&tmp.join(format!("{prefix}/{i}/Kconfig"))))
            .collect();
        paths.sort();
        paths
    };
    let asked: Vec<Vec<String>> = host
        .needs
        .iter()
        .map(|need| sorted_strings(&need["files"]))
        .collect();
    assert_eq!(
        asked,
        vec![
            vec![host_path(&tmp.join("Kconfig"))],
            level("level1"),
            level("level2")
        ]
    );
    assert_eq!(
        sorted_strings(&response["manifest"]["files"]),
        sorted_files(&tree)
    );
}

/// A `source` of a file that does not exist fails as it does natively.
#[test]
fn missing_source_is_an_error() {
    let tmp = tmp_path("missing_source_is_an_error");
    write_tree(
        &tmp,
        &[("Kconfig", "source \"nowhere/Kconfig\"\n".to_string())],
    );
    let response = Host::new().run(repository_request(&tmp.join("Kconfig"), json!({})));
    assert_eq!(response["status"], "error");
    assert!(
        response["message"]
            .as_str()
            .unwrap()
            .contains("nowhere/Kconfig")
    );
}

/// A `.config` of defaults is read through the host and rendered.
#[test]
fn defaults() {
    let tmp = tmp_path("defaults");
    write_tree(&tmp, &tree());
    std::fs::write(
        tmp.join(".config"),
        "CONFIG_FOO=y\nCONFIG_COUNT=42\nCONFIG_TAINTED=\"set\"\nCONFIG_INDIRECT=5\nCONFIG_DRIVER_A=m\nCONFIG_PICK_B=y\n",
    )
    .unwrap();
    let response = Host::new().run(tree_request(
        &tmp.join("Kconfig"),
        json!({
            "defaults": host_path(&tmp.join(".config")),
            "config_ws_path": "defaults/.config",
        }),
    ));
    let files = decoded_files(&response);
    assert_golden("defaults", &files);
    assert!(contains(&files, "rendered.config", "CONFIG_COUNT=42"));
    assert!(contains(
        &files,
        "BUILD.bazel",
        "config = \"defaults/.config\""
    ));
}

/// A symbol whose default is the output of a command, with no value given,
/// is an error that lists every one, in the form of the attribute.
#[test]
fn a_shell_default_without_a_value_is_an_error() {
    let tmp = tmp_path("a_shell_default_without_a_value_is_an_error");
    write_tree(&tmp, &tree());
    let mut host = Host::new();
    let response = host.run(repository_request(&tmp.join("Kconfig"), json!({})));
    assert_eq!(response["status"], "error");
    let message = response["message"].as_str().unwrap();
    assert!(
        message.contains("        \"CONFIG_TAINTED\": \"\",  # string, Kconfig:31\n"),
        "{message}"
    );
    assert!(
        message.contains("        \"CONFIG_INDIRECT\": \"\",  # int, Kconfig:37\n"),
        "{message}"
    );
    assert!(!message.contains("CONFIG_COUNT"), "{message}");
}

/// A root Kconfig that does not exist is reported, not retried.
#[test]
fn missing_root_is_an_error() {
    let tmp = tmp_path("missing_root_is_an_error");
    let response = Host::new().run(repository_request(&tmp.join("Kconfig"), json!({})));
    assert_eq!(response["status"], "error");
    assert!(response["message"].as_str().unwrap().contains("Kconfig"));
}

/// `command: overrides` produces the repository of the goldens: overrides
/// stacked on a base config, the tree read through the host.
#[test]
fn overrides() {
    let tmp = tmp_path("overrides");
    let srcs = tmp.join("kconfig_srcs");
    write_tree(&srcs, &tree());
    // The base is the tree's own repository, as `plain` has it.
    std::fs::write(
        tmp.join("rendered.config"),
        &golden("plain")["rendered.config"],
    )
    .unwrap();
    let config = tmp.join("override.config");
    std::fs::write(
        &config,
        "CONFIG_FOO=y\nCONFIG_COUNT=42\nCONFIG_TAINTED=\"x\"\nCONFIG_INDIRECT=1\n",
    )
    .unwrap();

    let response = Host::new().run(request(
        "overrides",
        &srcs.join("Kconfig"),
        Some(&srcs),
        json!({
            "config": host_path(&config),
            "base_config": host_path(&tmp.join("rendered.config")),
            "kconfig_repo": "@@ext+",
            "config_ws_path": "override.config",
            "settings_labels": {},
            "settings_values": tree_values(),
        }),
    ));
    let files = decoded_files(&response);
    assert_golden("overrides", &files);
    assert!(contains(
        &files,
        "defs.bzl",
        "\"@@ext+//:CONFIG_COUNT\": 42"
    ));
    assert_eq!(response["manifest"], Value::Null);
}

/// A command the module does not know is an error.
#[test]
fn unknown_command_is_an_error() {
    let tmp = tmp_path("unknown_command_is_an_error");
    let response = Host::new().run(request("nonsense", &tmp.join("Kconfig"), None, json!({})));
    assert_eq!(response["status"], "error");
    assert!(
        response["message"]
            .as_str()
            .unwrap()
            .contains("unknown command")
    );
}

/// A payload that is not JSON is an error, not a crash.
#[test]
fn malformed_payload_is_an_error() {
    let response = parse(&run_tool(b"not json"));
    assert_eq!(response["status"], "error");
}

fn replace_bytes(haystack: &[u8], needle: &[u8], replacement: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(haystack.len());
    let mut i = 0;
    while i < haystack.len() {
        if haystack[i..].starts_with(needle) {
            out.extend_from_slice(replacement);
            i += needle.len();
        } else {
            out.push(haystack[i]);
            i += 1;
        }
    }
    out
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

/// A byte that is not UTF-8 in a source comes back as it went in.
#[test]
fn bytes_pass_through() {
    let tmp = tmp_path("bytes_pass_through");
    std::fs::write(
        tmp.join("Kconfig"),
        b"config LATIN\n\tstring \"Latin\"\n\tdefault \"caf\xe9\"\n",
    )
    .unwrap();
    let host = Host::new();
    let mut request = repository_request(&tmp.join("Kconfig"), json!({}));
    // The host reads the file lossily, as this test's JSON library cannot
    // carry the byte; the payload gets it back before it is sent, as
    // Starlark would have handed it over.
    host.seed(&mut request, &tmp);
    let payload = replace_bytes(
        &serde_json::to_vec(&request).unwrap(),
        "caf\u{FFFD}".as_bytes(),
        b"caf\xe9",
    );
    assert!(contains_bytes(&payload, b"caf\xe9"));
    let response = run_tool(&payload);
    assert!(contains_bytes(&response, b"caf\xe9"));
    // The expectation is spelled out: the bytes pass through as they came,
    // inside the JSON encoding of the BUILD file.
    assert!(contains_bytes(
        &response,
        b"name = \\\"CONFIG_LATIN\\\",\\n    build_setting_default = \\\"caf\xe9\\\",",
    ));
    let decoded = parse(&replace_bytes(&response, b"\xe9", b"?"));
    assert_eq!(decoded["status"], "ok", "{decoded}");
}

/// Drive paths, which POSIX rules would not treat as absolute: every path
/// asked of Starlark is `C:/...`, never `/C:/...`.
#[test]
fn paths_are_returned_in_host_form() {
    let files: BTreeMap<&str, &str> = BTreeMap::from([
        (
            "C:/tree/Kconfig",
            "mainmenu \"Win\"\n\nconfig A\n\tbool \"A\"\n\nsource \"sub/Kconfig\"\n",
        ),
        (
            "C:/tree/sub/Kconfig",
            "config B\n\tint \"B\"\n\tdefault 2\n",
        ),
    ]);
    let mut request = json!({
        "command": "repository",
        "env": {},
        "srctree": "C:/tree",
        "kconfig": "C:/tree/Kconfig",
        "files": {},
        "dirs": {},
        "repo_name": "win_kconfig",
        "defaults": null,
        "config_ws_path": null,
        "settings_labels": {},
        "settings_options": {},
    });
    // Answer requests from `files`, as Starlark on Windows would, by host path.
    let mut response = Value::Null;
    for _ in 0..10 {
        response = parse(&run_tool(&serde_json::to_vec(&request).unwrap()));
        if response["status"] != "need" {
            break;
        }
        for path in strings(&response["files"]) {
            let key = path.replace('\\', "/");
            assert!(!key.starts_with('/'), "{path}");
            let content = files.get(key.as_str());
            request["files"][&path] = json!({
                "exists": content.is_some(),
                "is_dir": false,
                "content": content,
            });
        }
        for name in strings(&response["env"]) {
            request["env"][&name] = Value::Null;
        }
    }
    assert_eq!(response["status"], "ok", "{response}");
    assert_eq!(
        response["manifest"]["files"],
        json!(["Kconfig", "sub/Kconfig"])
    );
    assert_eq!(response["manifest"]["root"], "Kconfig");
    let generated = decoded_files(&response);
    assert!(contains(
        &generated,
        "BUILD.bazel",
        "name = \"CONFIG_B\",\n    build_setting_default = 2,"
    ));
    let asked: BTreeSet<String> = request["files"]
        .as_object()
        .unwrap()
        .keys()
        .map(|path| path.replace('\\', "/"))
        .collect();
    assert_eq!(asked, files.keys().map(|key| key.to_string()).collect());
}

/// With the tree read ahead there is nothing left to ask for.
#[test]
fn a_seeded_request_finishes_in_one_round() {
    let tmp = tmp_path("a_seeded_request_finishes_in_one_round");
    let tree = level_tree();
    write_tree(&tmp, &tree);
    let mut host = Host::new();
    let mut request = repository_request(&tmp.join("Kconfig"), json!({}));
    host.seed(&mut request, &tmp);
    let response = host.run(request);
    assert_eq!(response["status"], "ok");
    assert_eq!(host.rounds, 1);
    assert_eq!(
        sorted_strings(&response["manifest"]["files"]),
        sorted_files(&tree)
    );
}

/// A `source` of a file that is not in its directory's listing costs no round.
#[test]
fn a_listed_directory_answers_for_a_missing_file() {
    let tmp = tmp_path("a_listed_directory_answers_for_a_missing_file");
    write_tree(
        &tmp,
        &[("Kconfig", "source \"optional/Kconfig\"\n".to_string())],
    );
    std::fs::create_dir(tmp.join("optional")).unwrap();
    let mut host = Host::new();
    let mut request = repository_request(&tmp.join("Kconfig"), json!({}));
    host.seed(&mut request, &tmp);
    let response = host.run(request);
    assert_eq!(response["status"], "error");
    assert!(
        response["message"]
            .as_str()
            .unwrap()
            .contains("optional/Kconfig")
    );
    assert_eq!(host.rounds, 1);
}

/// `$(NAME)` names a variable the request did not carry; the next round has it.
#[test]
fn a_variable_is_asked_for_when_met() {
    let tmp = tmp_path("a_variable_is_asked_for_when_met");
    write_tree(
        &tmp,
        &[(
            "Kconfig",
            "config BOARD\n\tstring\n\tdefault \"$(MODULE_TEST_BOARD)\"\n\
             config FALLBACK\n\tstring\n\tdefault \"$(MODULE_TEST_UNSET)none\"\n"
                .to_string(),
        )],
    );
    let mut host = Host::new()
        .with_env("MODULE_TEST_BOARD", Some("k2"))
        .with_env("MODULE_TEST_UNSET", None);
    let mut request = repository_request(&tmp.join("Kconfig"), json!({}));
    host.seed(&mut request, &tmp);
    let response = host.run(request);
    assert_eq!(response["status"], "ok");
    let asked: Vec<Vec<String>> = host
        .needs
        .iter()
        .map(|need| sorted_strings(&need["env"]))
        .collect();
    assert_eq!(
        asked,
        vec![vec![
            "MODULE_TEST_BOARD".to_string(),
            "MODULE_TEST_UNSET".to_string()
        ]]
    );
    let files = decoded_files(&response);
    assert!(contains(
        &files,
        "BUILD.bazel",
        "name = \"CONFIG_BOARD\",\n    build_setting_default = \"k2\","
    ));
    assert!(contains(
        &files,
        "BUILD.bazel",
        "name = \"CONFIG_FALLBACK\",\n    build_setting_default = \"none\","
    ));
    assert_golden("env", &files);
}

/// The trees of examples/simple and examples/settings_labels, which CI also
/// generates with the module itself.
fn example(name: &str) -> String {
    let text = match name {
        "simple" => {
            "# Minimal Kconfig for rules_kconfig examples.\n\
             # See https://www.kernel.org/doc/html/latest/kbuild/kconfig-language.html\n\
             \n\
             mainmenu \"Simple example Kconfig\"\n\
             \n\
             config FOO\n\tbool \"Enable FOO\"\n\tdefault n\n\thelp\n\t  Example boolean option.\n\
             \n\
             config COUNT\n\tint \"Count\"\n\tdefault 3\n\thelp\n\t  Example integer option.\n\
             \n\
             config LABEL\n\tstring \"Label\"\n\tdefault \"hello\"\n\thelp\n\t  Example string option.\n\
             \n\
             config BASE_ADDR\n\thex \"Base address\"\n\tdefault 0x1000\n\thelp\n\t  Example hex option.\n\
             \n\
             config NUMERIC_STRING\n\tstring \"A string that looks like a number\"\n\tdefault \"42\"\n\thelp\n\
             \t  A string symbol is always quoted in config.h, whatever it holds.\n\
             \n\
             config EMPTY\n\tstring \"An empty string\"\n\tdefault \"\"\n\thelp\n\
             \t  A string set to \"\" is set: config.h defines it as \"\".\n\
             \n\
             config DEPENDENT_COUNT\n\tint \"Count behind FOO\"\n\tdepends on FOO\n\tdefault 5\n\thelp\n\
             \t  Generated with FOO at its default of n, this has no value, and\n\
             \t  config.h leaves it undefined rather than defining it as 0.\n\
             \n\
             config MODULES\n\tbool\n\tdefault y\n\t{modules}\n\thelp\n\t  Lets tristate symbols take the value m.\n\
             \n\
             config TRISTATE\n\ttristate \"Tristate Feature support\"\n\thelp\n\t  Example tristate option.\n"
        }
        "settings_labels" => {
            "# Kconfig demonstrating setting_labels for a default a command gives.\n\
             \n\
             mainmenu \"Setting Labels example\"\n\
             \n\
             config ENABLED\n\tbool \"Enable feature\"\n\tdefault n\n\thelp\n\t  Example boolean option.\n\
             \n\
             config VERSION\n\tint\n\tdefault $(shell,echo 99)\n\thelp\n\
             \t  Version derived from the build environment.\n\
             \t  No $(shell,...) command is run at repository-rule time; use\n\
             \t  setting_labels to supply the value from a custom rule.\n"
        }
        _ => unreachable!(),
    };
    text.replace("{modules}", modules())
}

/// The example trees generate the repositories of their goldens.
fn check_example(name: &str) {
    let tmp = tmp_path(&format!("example_{name}"));
    std::fs::write(tmp.join("Kconfig"), example(name)).unwrap();
    let labels = if name == "settings_labels" {
        json!({"CONFIG_VERSION": "@//:version"})
    } else {
        json!({})
    };
    let response = Host::new().run(repository_request(
        &tmp.join("Kconfig"),
        json!({"settings_labels": labels}),
    ));
    assert_golden(&format!("example_{name}"), &decoded_files(&response));
}

#[test]
fn example_simple() {
    check_example("simple");
}

#[test]
fn example_settings_labels() {
    check_example("settings_labels");
}

/// The request names the kernel release whose parser to use; one the tool
/// has not is an error naming the ones it has, and the manifest records the
/// one used.
#[test]
fn the_parser_of_the_request() {
    let tmp = tmp_path("the_parser_of_the_request");
    write_tree(
        &tmp,
        &[(
            "Kconfig",
            "config A\n\tbool \"A\"\n\tdefault y\n".to_string(),
        )],
    );
    let response = Host::new().run(repository_request(&tmp.join("Kconfig"), json!({})));
    assert_eq!(response["manifest"]["parser_version"], version());
    assert_eq!(response["manifest"]["kconfig_version"], version());
    let response = Host::new().run(repository_request(
        &tmp.join("Kconfig"),
        json!({"parser_version": "3.0"}),
    ));
    assert_eq!(response["status"], "error", "{response}");
    let message = response["message"].as_str().unwrap();
    assert!(
        message.contains("3.0") && message.contains(&version()),
        "{message}"
    );
    // Without one, the newest.
    let mut request = repository_request(&tmp.join("Kconfig"), json!({}));
    request.as_object_mut().unwrap().remove("parser_version");
    let response = Host::new().run(request);
    assert_eq!(response["status"], "ok", "{response}");
}

/// With two arguments the tool reads the request from a file and writes the
/// response to another, as the repository rules run it.
#[test]
fn files_in_and_out() {
    let tmp = tmp_path("files_in_and_out");
    write_tree(
        &tmp,
        &[(
            "Kconfig",
            "config A\n\tbool \"A\"\n\tdefault y\n".to_string(),
        )],
    );
    let mut request = repository_request(&tmp.join("Kconfig"), json!({}));
    Host::new().seed(&mut request, &tmp);
    let request_path = tmp.join("request.json");
    let response_path = tmp.join("response.json");
    std::fs::write(&request_path, serde_json::to_vec(&request).unwrap()).unwrap();
    let output = Command::new(tool())
        .arg(&request_path)
        .arg(&response_path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stdout.is_empty());
    let response = parse(&std::fs::read(&response_path).unwrap());
    assert_eq!(response["status"], "ok", "{response}");
    assert!(
        response["files"]["rendered.config"]
            .as_str()
            .unwrap()
            .contains("CONFIG_A=y")
    );

    let output = Command::new(tool()).arg("one").output().unwrap();
    assert!(!output.status.success());
    assert!(contains_bytes(&output.stderr, b"usage"));
}

/// An int with a range and no default takes the bound, as `conf` has it.
///
/// The kernel's range check clamps the value to the bound it falls outside
/// of, a named bound calculated as it is read; the kernel's lib/Kconfig has
/// `BCH_CONST_M` so.
#[test]
fn a_range_bound_is_calculated_before_it_is_read() {
    let tmp = tmp_path("a_range_bound_is_calculated_before_it_is_read");
    write_tree(
        &tmp,
        &[(
            "Kconfig",
            "config BOUNDED\n\tint\n\trange 5 15\n\
             config LOW\n\tint\n\tdefault 3\n\
             config NAMED_BOUNDS\n\tint\n\trange LOW 9\n\
             config PROMPTED\n\tint \"Prompted\"\n\trange 5 15\n"
                .to_string(),
        )],
    );
    let response = Host::new().run(repository_request(&tmp.join("Kconfig"), json!({})));
    let files = decoded_files(&response);
    assert!(contains(
        &files,
        "BUILD.bazel",
        "name = \"CONFIG_BOUNDED\",\n    build_setting_default = 5,"
    ));
    assert!(contains(
        &files,
        "BUILD.bazel",
        "name = \"CONFIG_NAMED_BOUNDS\",\n    build_setting_default = 3,"
    ));
    // Without a prompt the symbols above are not written; with one the
    // clamped value is.
    assert!(contains(&files, "rendered.config", "CONFIG_PROMPTED=5\n"));
}

/// With `write_invisible`, a symbol the configuration makes invisible is
/// written as BusyBox's kconfig writes it: in its place in the tree's order,
/// not set or with the type's empty value, and `config.h` defines it so (no
/// `unset`). Without, the Linux tools' way: left out of `rendered.config`,
/// and undefined. The manifest records it, and an overrides repository
/// layered on the repository writes its `rendered.config` the same way.
#[test]
fn write_invisible_writes_every_symbol() {
    let tmp = tmp_path("write_invisible_writes_every_symbol");
    write_tree(
        &tmp,
        &[(
            "Kconfig",
            "config OFF\n\tbool\n\
             config PATH\n\tstring \"Path\"\n\tdefault \"/sbin/telinit\"\n\tdepends on OFF\n\
             config DELAY\n\tint \"Delay\"\n\tdefault 3\n\tdepends on OFF\n\
             config FLAG\n\tbool \"Flag\"\n\tdefault y\n\tdepends on OFF\n\
             config SHOWN\n\tstring \"Shown\"\n\tdefault \"x\"\n"
                .to_string(),
        )],
    );
    let files =
        decoded_files(&Host::new().run(repository_request(&tmp.join("Kconfig"), json!({}))));
    assert!(!contains(&files, "rendered.config", "CONFIG_PATH"));
    let unset = files["BUILD.bazel"].split("unset = {").nth(1).unwrap();
    assert!(unset.contains(
        "\"CONFIG_PATH\": \"\",\n        \"CONFIG_DELAY\": \"0\",\n        \"CONFIG_FLAG\": \"False\","
    ));

    let response = Host::new().run(repository_request(
        &tmp.join("Kconfig"),
        json!({"write_invisible": true}),
    ));
    assert_eq!(response["manifest"]["write_invisible"], json!(true));
    let files = decoded_files(&response);
    assert!(
        files["rendered.config"].ends_with(
            "# CONFIG_OFF is not set\nCONFIG_PATH=\"\"\nCONFIG_DELAY=0\n# CONFIG_FLAG is not set\nCONFIG_SHOWN=\"x\"\n"
        ),
        "{}",
        files["rendered.config"]
    );
    assert!(!contains(&files, "BUILD.bazel", "unset = {"));
    assert!(contains(
        &files,
        "BUILD.bazel",
        "name = \"CONFIG_PATH\",\n    build_setting_default = \"\","
    ));

    // An overrides repository is given the manifest's `write_invisible`.
    let config = tmp.join("override.config");
    std::fs::write(&config, "CONFIG_SHOWN=\"y\"\n").unwrap();
    let files = decoded_files(&Host::new().run(request(
        "overrides",
        &tmp.join("Kconfig"),
        Some(&tmp),
        json!({
            "config": host_path(&config),
            "kconfig_repo": "@@ext+",
            "settings_labels": {},
            "write_invisible": true,
        }),
    )));
    assert!(
        files["rendered.config"].ends_with(
            "# CONFIG_OFF is not set\nCONFIG_PATH=\"\"\nCONFIG_DELAY=0\n# CONFIG_FLAG is not set\nCONFIG_SHOWN=\"y\"\n"
        ),
        "{}",
        files["rendered.config"]
    );
}

/// The value given for a symbol replaces its defaults and nothing else: its
/// dependencies still decide whether it has a value, and a `.config` still
/// sets one with a prompt.
#[test]
fn a_value_replaces_the_defaults_under_the_dependencies() {
    let tmp = tmp_path("a_value_replaces_the_defaults_under_the_dependencies");
    write_tree(
        &tmp,
        &[(
            "Kconfig",
            "config PROBE\n\tbool\n\tdefault $(shell,echo y)\n\
             config NEGATED\n\tdef_bool !$(shell,echo y)\n\
             config OFF\n\tbool\n\
             config HIDDEN\n\tint \"Hidden\"\n\tdepends on OFF\n\tdefault $(shell,echo 4)\n\
             config SET\n\tint \"Set\"\n\tdefault $(shell,echo 8)\n\
             config BOTH\n\tint\n\tdefault $(shell,echo 1) if OFF\n\tdefault 3\n\
             config USES\n\tint\n\tdefault 5 if PROBE && !NEGATED\n\tdefault 6\n"
                .to_string(),
        )],
    );
    std::fs::write(tmp.join(".config"), "CONFIG_SET=2\n").unwrap();
    let values = json!({
        "CONFIG_PROBE": "y",
        "CONFIG_NEGATED": "n",
        "CONFIG_HIDDEN": "4",
        "CONFIG_SET": "8",
        "CONFIG_BOTH": "9",
    });
    let response = Host::new().run(repository_request(
        &tmp.join("Kconfig"),
        json!({"settings_values": values}),
    ));
    let files = decoded_files(&response);
    assert_eq!(
        files["rendered.config"],
        "CONFIG_PROBE=y\nCONFIG_SET=8\nCONFIG_BOTH=9\nCONFIG_USES=5\n"
    );

    let response = Host::new().run(repository_request(
        &tmp.join("Kconfig"),
        json!({
            "settings_values": values,
            "defaults": host_path(&tmp.join(".config")),
            "config_ws_path": ".config",
        }),
    ));
    let files = decoded_files(&response);
    assert!(contains(&files, "rendered.config", "CONFIG_SET=2\n"));
}

/// A symbol with a `$(shell,...)` in a condition needs a value like one
/// whose default is a command: without, it is an error; with one, the
/// value is its default and the condition holds. An `$(error-if,...)` over
/// a command does not fire.
#[test]
fn a_shell_condition_needs_a_value() {
    let tmp = tmp_path("a_shell_condition_needs_a_value");
    write_tree(
        &tmp,
        &[(
            "Kconfig",
            "success = $(shell,{ $(1); } >/dev/null 2>&1 && echo \"y\" || echo \"n\")\n\
             $(error-if,$(success,false),no compiler)\n\
             config GATED\n\tbool \"Gated\"\n\tdepends on $(success,true)\n\tdefault y\n\
             config CONDITIONAL\n\tint\n\tdefault 5 if $(success,true)\n\tdefault 6\n\
             if $(success,true)\n\
             config INSIDE\n\tbool\n\tdefault y\n\
             endif\n\
             config PLAIN\n\tbool\n\tdefault y\n"
                .to_string(),
        )],
    );
    let response = Host::new().run(repository_request(&tmp.join("Kconfig"), json!({})));
    assert_eq!(response["status"], "error");
    let message = response["message"].as_str().unwrap();
    for name in ["GATED", "CONDITIONAL", "INSIDE"] {
        assert!(
            message.contains(&format!("        \"CONFIG_{name}\": \"\",  # ")),
            "{message}"
        );
    }
    assert!(!message.contains("CONFIG_PLAIN"), "{message}");

    let response = Host::new().run(repository_request(
        &tmp.join("Kconfig"),
        json!({"settings_values": {
            "CONFIG_GATED": "y",
            "CONFIG_CONDITIONAL": "7",
            "CONFIG_INSIDE": "n",
        }}),
    ));
    let files = decoded_files(&response);
    assert_eq!(
        files["rendered.config"],
        "CONFIG_GATED=y\nCONFIG_CONDITIONAL=7\nCONFIG_PLAIN=y\n"
    );
}

/// Any symbol may be given a value, one that runs no command and has no
/// prompt too; the symbols that depend on it follow.
#[test]
fn any_symbol_may_be_given_a_value() {
    let tmp = tmp_path("any_symbol_may_be_given_a_value");
    write_tree(
        &tmp,
        &[(
            "Kconfig",
            "config PLAIN\n\tint\n\tdefault 1\n\
             config HIDDEN\n\tbool\n\
             config USES\n\tint\n\tdefault 5 if HIDDEN\n\tdefault 6\n"
                .to_string(),
        )],
    );
    let response = Host::new().run(repository_request(
        &tmp.join("Kconfig"),
        json!({"settings_values": {"CONFIG_PLAIN": "2", "CONFIG_HIDDEN": "y"}}),
    ));
    let files = decoded_files(&response);
    assert_eq!(
        files["rendered.config"],
        "CONFIG_PLAIN=2\nCONFIG_HIDDEN=y\nCONFIG_USES=5\n"
    );
}

/// A value for a symbol the tree does not have, or that the symbol's type
/// cannot have, is an error naming each.
#[test]
fn a_value_that_cannot_apply_is_an_error() {
    let tmp = tmp_path("a_value_that_cannot_apply_is_an_error");
    write_tree(
        &tmp,
        &[(
            "Kconfig",
            "config PROBE\n\tbool\n\tdefault $(shell,echo y)\n\
             config COUNT\n\tint\n\tdefault $(shell,echo 4)\n"
                .to_string(),
        )],
    );
    let response = Host::new().run(repository_request(
        &tmp.join("Kconfig"),
        json!({"settings_values": {
            "CONFIG_PROBE": "y",
            "CONFIG_COUNT": "four",
            "CONFIG_GONE": "y",
        }}),
    ));
    assert_eq!(response["status"], "error");
    let message = response["message"].as_str().unwrap();
    assert!(
        message.contains("CONFIG_COUNT (int) cannot be \"four\""),
        "{message}"
    );
    assert!(
        message.contains("CONFIG_GONE is not a symbol of the tree"),
        "{message}"
    );
    assert!(!message.contains("CONFIG_PROBE"), "{message}");
}

/// A symbol a build setting stands in for needs no value: it has the empty
/// one of its type where the tree is calculated.
#[test]
fn a_labeled_symbol_needs_no_value() {
    let tmp = tmp_path("a_labeled_symbol_needs_no_value");
    write_tree(
        &tmp,
        &[(
            "Kconfig",
            "config VERSION\n\tint\n\tdefault $(shell,echo 99)\n\
             config NEWER\n\tdef_bool VERSION > 50\n"
                .to_string(),
        )],
    );
    let response = Host::new().run(repository_request(
        &tmp.join("Kconfig"),
        json!({"settings_values": {}, "settings_labels": {"CONFIG_VERSION": "@//:version"}}),
    ));
    let files = decoded_files(&response);
    assert_eq!(files["rendered.config"], "CONFIG_VERSION=0\n");
}

/// A symbol that compares a labeled number with numbers selects on the
/// ranges those cut it into, each through a target that says whether the
/// build's value is at least a number.
#[test]
fn a_labeled_number_is_followed_through_comparisons() {
    let tmp = tmp_path("a_labeled_number_is_followed_through_comparisons");
    write_tree(
        &tmp,
        &[(
            "Kconfig",
            "config VERSION\n\tint\n\tdefault $(shell,echo 99)\n\
             config BROKEN\n\tdef_bool VERSION < 5 || (VERSION >= 7 && VERSION < 9)\n\
             config PLAIN\n\tdef_bool y\n"
                .to_string(),
        )],
    );
    let response = Host::new().run(repository_request(
        &tmp.join("Kconfig"),
        json!({"settings_values": {}, "settings_labels": {"CONFIG_VERSION": "@//:version"}}),
    ));
    let files = decoded_files(&response);
    let build = &files["BUILD.bazel"];
    for cut in ["5", "7", "9"] {
        let threshold = format!(
            "kconfig_threshold_setting(\n    name = \"kconfig_at_least.VERSION.{cut}\",\n    \
             at_least = \"{cut}\",\n    setting = \":CONFIG_VERSION\",\n)\n"
        );
        assert!(build.contains(&threshold), "{build}");
    }
    let broken = "kconfig_derived_setting(\n    name = \"CONFIG_BROKEN\",\n    type = \"bool\",\n    \
         value = select({\n        \
         \":kconfig_when.VERSION_lt_5\": [\"y\"],\n        \
         \":kconfig_when.VERSION_ge_5_lt_7\": [],\n        \
         \":kconfig_when.VERSION_ge_7_lt_9\": [\"y\"],\n        \
         \":kconfig_when.VERSION_ge_9\": [],\n    }),\n";
    assert!(build.contains(broken), "{build}");
    let range = "config_setting(\n    name = \"kconfig_when.VERSION_ge_5_lt_7\",\n    flag_values = {\n        \
         \":kconfig_at_least.VERSION.5\": \"y\",\n        \
         \":kconfig_at_least.VERSION.7\": \"n\",\n    },\n)\n";
    assert!(build.contains(range), "{build}");
    // What follows nothing stays a flag.
    assert!(
        build.contains("bool_flag(\n    name = \"CONFIG_PLAIN\""),
        "{build}"
    );
}

/// A symbol that takes a labeled number's value, or depends on a labeled
/// string, has no `select()`: an error that names it, not a value from
/// somewhere else.
#[test]
fn what_has_no_select_is_an_error() {
    let tmp = tmp_path("what_has_no_select_is_an_error");
    write_tree(
        &tmp,
        &[(
            "Kconfig",
            "config VERSION\n\tint\n\tdefault $(shell,echo 99)\n\
             config NAME\n\tstring\n\tdefault \"$(shell,echo name)\"\n\
             config COPY\n\tint\n\tdefault VERSION\n\
             config OTHER\n\tint\n\tdefault 3\n\
             config AGAINST\n\tdef_bool VERSION > OTHER\n\
             config NAMED\n\tdef_bool NAME = \"name\"\n\
             config FINE\n\tdef_bool VERSION > 3\n"
                .to_string(),
        )],
    );
    let response = Host::new().run(repository_request(
        &tmp.join("Kconfig"),
        json!({
            "settings_values": {},
            "settings_labels": {"CONFIG_VERSION": "@//:version", "CONFIG_NAME": "@//:name"},
        }),
    ));
    assert_eq!(response["status"], "error");
    let message = response["message"].as_str().unwrap();
    for line in [
        "  - CONFIG_COPY (Kconfig:7) takes the value of CONFIG_VERSION\n",
        "  - CONFIG_AGAINST (Kconfig:13) compares CONFIG_VERSION with CONFIG_OTHER (Kconfig:10), which is no number\n",
        "  - CONFIG_NAMED (Kconfig:15) depends on CONFIG_NAME (Kconfig:4), a string\n",
    ] {
        assert!(message.contains(line), "{message}");
    }
    assert!(!message.contains("CONFIG_FINE"), "{message}");
}

/// A comparison that holds for every number a `hex` can be cuts nothing,
/// and its symbol is still calculated with a number: the tree's own value
/// of the labeled symbol may be none. A `hex` threshold says so, for the
/// text of the setting to be read in base 16.
#[test]
fn a_comparison_no_number_changes_is_calculated_once() {
    let tmp = tmp_path("a_comparison_no_number_changes_is_calculated_once");
    write_tree(
        &tmp,
        &[(
            "Kconfig",
            "config BASE\n\thex\n\
             config ANY\n\tdef_bool BASE >= 0\n\
             config NEVER\n\tdef_bool BASE < 0\n\
             config HIGH\n\tdef_bool BASE >= 0x20\n"
                .to_string(),
        )],
    );
    let response = Host::new().run(repository_request(
        &tmp.join("Kconfig"),
        json!({"settings_values": {}, "settings_labels": {"CONFIG_BASE": "@//:base"}}),
    ));
    assert_eq!(response["status"], "ok", "{response}");
    let files = decoded_files(&response);
    let build = &files["BUILD.bazel"];
    let threshold = "kconfig_threshold_setting(\n    name = \"kconfig_at_least.BASE.32\",\n    \
         at_least = \"32\",\n    hex = True,\n    setting = \":CONFIG_BASE\",\n)\n";
    assert!(build.contains(threshold), "{build}");
    assert!(!build.contains("kconfig_at_least.BASE.0"), "{build}");
    // Before 5.x a hex without a value is empty, which is no number: the
    // tree alone compares it as text, and no build setting is that.
    for (name, flag, value) in [("ANY", "True", "[\"y\"]"), ("NEVER", "False", "[]")] {
        let target = if version_tuple() < (5, 0) {
            format!(
                "kconfig_derived_setting(\n    name = \"CONFIG_{name}\",\n    type = \"bool\",\n    \
                 value = {value},\n"
            )
        } else {
            format!(
                "bool_flag(\n    name = \"CONFIG_{name}\",\n    build_setting_default = {flag},\n"
            )
        };
        assert!(build.contains(&target), "{build}");
    }
}

/// An `int` takes its value from a default that is a single symbol. Any
/// other expression there gives it none, so a labeled number in one is
/// nothing the symbol follows.
#[test]
fn a_default_that_is_no_symbol_follows_nothing() {
    let tmp = tmp_path("a_default_that_is_no_symbol_follows_nothing");
    write_tree(
        &tmp,
        &[(
            "Kconfig",
            "config VERSION\n\tint\n\tdefault $(shell,echo 99)\n\
             config PLAIN\n\tdef_bool y\n\
             config ODD\n\tint\n\tdefault VERSION && PLAIN\n"
                .to_string(),
        )],
    );
    let response = Host::new().run(repository_request(
        &tmp.join("Kconfig"),
        json!({"settings_values": {}, "settings_labels": {"CONFIG_VERSION": "@//:version"}}),
    ));
    assert_eq!(response["status"], "ok", "{response}");
    let build = &decoded_files(&response)["BUILD.bazel"];
    assert!(
        build.contains("int_flag(\n    name = \"CONFIG_ODD\""),
        "{build}"
    );
}

/// The values given are kept in the manifest, for an overrides repository
/// to parse the tree with the same.
#[test]
fn the_values_given_are_recorded_and_replayed() {
    let tmp = tmp_path("the_values_given_are_recorded_and_replayed");
    write_tree(
        &tmp,
        &[(
            "Kconfig",
            "config PROBED\n\tstring\n\tdefault \"$(shell,echo probed)\"\n\
             config SET\n\tint \"Set\"\n\tdefault 1\n"
                .to_string(),
        )],
    );
    let values = json!({"CONFIG_PROBED": "as given"});
    let response = Host::new().run(repository_request(
        &tmp.join("Kconfig"),
        json!({"settings_values": values}),
    ));
    assert_eq!(response["manifest"]["settings_values"], values);
    let files = decoded_files(&response);
    assert!(contains(
        &files,
        "rendered.config",
        "CONFIG_PROBED=\"as given\"\n"
    ));

    let config = tmp.join("override.config");
    std::fs::write(&config, "CONFIG_SET=2\n").unwrap();
    let request = request(
        "overrides",
        &tmp.join("Kconfig"),
        Some(&tmp),
        json!({
            "config": host_path(&config),
            "kconfig_repo": "@@ext+",
            "settings_labels": {},
            "settings_values": values,
        }),
    );
    let files = decoded_files(&Host::new().run(request));
    assert!(contains(
        &files,
        "rendered.config",
        "CONFIG_PROBED=\"as given\"\nCONFIG_SET=2\n"
    ));
}

/// The variables of the `env` attribute, which Starlark merges into the
/// request's, are kept in the manifest for an overrides repository.
#[test]
fn the_variables_given_are_recorded() {
    let tmp = tmp_path("the_variables_given_are_recorded");
    write_tree(
        &tmp,
        &[(
            "Kconfig",
            "config BOARD\n\tstring\n\tdefault \"$(MODULE_TEST_BOARD)\"\n".to_string(),
        )],
    );
    let mut request = repository_request(
        &tmp.join("Kconfig"),
        json!({"kconfig_env": {"MODULE_TEST_BOARD": "k3"}}),
    );
    request["env"]["MODULE_TEST_BOARD"] = json!("k3");
    let mut host = Host::new();
    let response = host.run(request);
    let files = decoded_files(&response);
    assert!(contains(
        &files,
        "BUILD.bazel",
        "name = \"CONFIG_BOARD\",\n    build_setting_default = \"k3\","
    ));
    assert_eq!(
        response["manifest"]["env"],
        json!({"MODULE_TEST_BOARD": "k3"})
    );
    assert!(contains(
        &files,
        "kconfig.manifest.json",
        "\"env\": {\n    \"MODULE_TEST_BOARD\": \"k3\"\n  }"
    ));
    // Given ahead, the variable was never asked for.
    assert!(host.needs.iter().all(|need| {
        !strings(&need["env"])
            .iter()
            .any(|name| name == "MODULE_TEST_BOARD")
    }));
}

/// A tree with CRLF line endings, as a checkout on Windows may have, parses
/// as the same tree with LF: the shim reads files as text. The kernel's
/// lexer alone would keep the `\r` at the end of a variable's value.
#[test]
fn crlf_line_endings_read_as_text() {
    let tmp = tmp_path("crlf_line_endings_read_as_text");
    let text = "VERSION := 7\r\nconfig INDIRECT\r\n\tint \"Through a variable\"\r\n\tdefault $(VERSION)\r\n";
    std::fs::write(tmp.join("Kconfig"), text).unwrap();
    assert!(contains_bytes(
        &std::fs::read(tmp.join("Kconfig")).unwrap(),
        b"\r\n"
    ));
    let response = Host::new().run(repository_request(&tmp.join("Kconfig"), json!({})));
    let files = decoded_files(&response);
    assert!(contains(&files, "rendered.config", "CONFIG_INDIRECT=7\n"));
    // The name itself came through without the `\r`.
    assert!(contains(
        &files,
        "BUILD.bazel",
        "name = \"CONFIG_INDIRECT\",\n    build_setting_default = 7,"
    ));
}

/// A tree whose symbols follow two labeled ones, as a compiler's kind and
/// what is calculated from it.
const FOLLOWING_TREE: &str = "config CC_IS_GCC\n\tdef_bool $(shell,echo y)\n\
     config NIGHTLY\n\tbool\n\
     config PLUGINS\n\tdef_bool CC_IS_GCC\n\
     config LIMIT\n\tint\n\tdefault 600 if PLUGINS\n\tdefault 100\n\
     config BOTH\n\tbool \"Both\"\n\tdepends on PLUGINS && NIGHTLY\n\
     config ALONE\n\tbool \"Alone\"\n";

fn following_labels() -> Value {
    json!({"CONFIG_CC_IS_GCC": "@//:cc_is_gcc", "CONFIG_NIGHTLY": "@//:nightly"})
}

/// A symbol calculated from a labeled bool has the value the build's
/// setting makes of it: a `select()` over the labeled symbols it follows,
/// for each value they can have, where any other symbol is a flag.
#[test]
fn a_symbol_that_follows_a_labeled_one_is_selected() {
    let tmp = tmp_path("a_symbol_that_follows_a_labeled_one_is_selected");
    write_tree(&tmp, &[("Kconfig", FOLLOWING_TREE.to_string())]);
    let defaults = tmp.join("defaults.config");
    std::fs::write(&defaults, "CONFIG_BOTH=y\nCONFIG_ALONE=y\n").unwrap();
    let response = Host::new().run(repository_request(
        &tmp.join("Kconfig"),
        json!({"defaults": host_path(&defaults), "settings_labels": following_labels()}),
    ));
    let files = decoded_files(&response);
    for expected in [
        "config_setting(\n    name = \"kconfig_when.CC_IS_GCC_y\",\n    flag_values = {\n        \":CONFIG_CC_IS_GCC\": \"y\",\n    },\n)\n",
        "kconfig_derived_setting(\n    name = \"CONFIG_PLUGINS\",\n    type = \"bool\",\n    value = select({\n        \":kconfig_when.CC_IS_GCC_y\": [\"y\"],\n        \":kconfig_when.CC_IS_GCC_n\": [],\n    }),\n",
        // Not a bool, and one symbol further from the labeled one.
        "    name = \"CONFIG_LIMIT\",\n    type = \"int\",\n    value = select({\n        \":kconfig_when.CC_IS_GCC_y\": [\"600\"],\n        \":kconfig_when.CC_IS_GCC_n\": [\"100\"],\n    }),\n",
        // Both labeled symbols, and the `.config` that turns it on.
        "    name = \"CONFIG_BOTH\",\n    type = \"bool\",\n    value = select({\n        \":kconfig_when.CC_IS_GCC_y.NIGHTLY_y\": [\"y\"],\n        \":kconfig_when.CC_IS_GCC_y.NIGHTLY_n\": [],\n        \":kconfig_when.CC_IS_GCC_n.NIGHTLY_y\": [],\n        \":kconfig_when.CC_IS_GCC_n.NIGHTLY_n\": [],\n    }),\n",
        "bool_flag(\n    name = \"CONFIG_ALONE\",\n    build_setting_default = True,\n",
    ] {
        assert!(contains(&files, "BUILD.bazel", expected), "{expected}");
    }
    // The configuration is as it was once the values were tried: the
    // labeled symbols have the empty value.
    assert_eq!(
        files["rendered.config"],
        "CONFIG_LIMIT=100\nCONFIG_ALONE=y\n"
    );
    // A bool that is no flag has `config_setting`s all the same.
    assert!(contains(
        &files,
        "settings.bzl",
        "_BOOL_SETTINGS = [\n    Label(\"//:CONFIG_CC_IS_GCC\"),\n    Label(\"//:CONFIG_NIGHTLY\"),\n    Label(\"//:CONFIG_PLUGINS\"),\n    Label(\"//:CONFIG_BOTH\"),\n]\n"
    ));
    assert!(contains(
        &files,
        "settings.bzl",
        "_BOOL_FLAGS = [\n    Label(\"//:CONFIG_ALONE\"),\n]\n"
    ));
}

/// An overrides repository leaves the symbols that follow labeled ones to
/// the source repository, as it leaves the labeled ones: its transition
/// sets flags. A `.config` line for one would change nothing, and is an
/// error that names what to remove or to list in `ignored_settings`; with
/// the symbols listed the rest of the file applies.
#[test]
fn overrides_leave_the_symbols_that_follow_labeled_ones() {
    let tmp = tmp_path("overrides_leave_the_symbols_that_follow_labeled_ones");
    write_tree(&tmp, &[("Kconfig", FOLLOWING_TREE.to_string())]);
    let config = tmp.join("override.config");
    std::fs::write(
        &config,
        "# CONFIG_CC_IS_GCC is not set\nCONFIG_BOTH=y\nCONFIG_ALONE=y\n",
    )
    .unwrap();
    let base_config = tmp.join("base.config");
    std::fs::write(&base_config, "CONFIG_BOTH=y\n").unwrap();
    let overrides = |ignored: Value| {
        request(
            "overrides",
            &tmp.join("Kconfig"),
            Some(&tmp),
            json!({
                "config": host_path(&config),
                "base_config": host_path(&base_config),
                "kconfig_repo": "@@ext+",
                "settings_labels": following_labels(),
                "settings_values": {},
                "ignored_settings": ignored,
            }),
        )
    };
    let response = Host::new().run(overrides(json!(["CONFIG_BOTH"])));
    assert_eq!(response["status"], "error");
    let message = response["message"].as_str().unwrap();
    assert!(
        message.contains(
            "  - CONFIG_CC_IS_GCC has its value from a build setting (`settings_labels`)"
        ),
        "{message}"
    );
    assert!(message.contains("ignored_settings = [\n        \"CONFIG_CC_IS_GCC\",\n    ],"));
    assert!(!message.contains("CONFIG_BOTH"), "{message}");

    let response = Host::new().run(overrides(json!(["CONFIG_CC_IS_GCC"])));
    let message = response["message"].as_str().unwrap();
    assert!(
        message.contains(
            "  - CONFIG_BOTH follows the build setting of CONFIG_CC_IS_GCC, CONFIG_NIGHTLY"
        ),
        "{message}"
    );

    let files =
        decoded_files(&Host::new().run(overrides(json!(["CONFIG_CC_IS_GCC", "CONFIG_BOTH"]))));
    assert!(contains(
        &files,
        "defs.bzl",
        "_ORIGINAL_DEFAULTS = {\n    \"@@ext+//:CONFIG_ALONE\": False,\n}\n"
    ));
    assert!(contains(
        &files,
        "defs.bzl",
        "_OVERRIDES = {\n    \"@@ext+//:CONFIG_ALONE\": True,\n}\n"
    ));
}

/// The source repository's selection of a symbol that follows labeled ones
/// stands under the overrides, so a `.config` that would have it otherwise
/// is an error whatever `ignored_settings` names: by setting the symbol, or
/// by setting a flag the symbol depends on as well.
#[test]
fn overrides_cannot_change_what_follows_a_labeled_symbol() {
    let tmp = tmp_path("overrides_cannot_change_what_follows_a_labeled_symbol");
    write_tree(
        &tmp,
        &[(
            "Kconfig",
            "config GCC\n\tbool\n\
             config OPT\n\tbool \"Opt\"\n\
             config FAST\n\tdef_bool GCC && OPT\n\
             config CHOSEN\n\tbool \"Chosen\"\n\tdepends on GCC\n"
                .to_string(),
        )],
    );
    let base_config = tmp.join("base.config");
    std::fs::write(&base_config, "CONFIG_CHOSEN=y\n").unwrap();
    let overrides = |name: &str, text: &str, ignored: Value| {
        let config = tmp.join(name);
        std::fs::write(&config, text).unwrap();
        Host::new().run(request(
            "overrides",
            &tmp.join("Kconfig"),
            Some(&tmp),
            json!({
                "config": host_path(&config),
                "base_config": host_path(&base_config),
                "kconfig_repo": "@@ext+",
                "settings_labels": {"CONFIG_GCC": "@//:gcc"},
                "settings_values": {},
                "ignored_settings": ignored,
            }),
        ))
    };

    // The source has FAST off whatever the compiler, as OPT is off there.
    let response = overrides("flag.config", "CONFIG_OPT=y\n", json!([]));
    assert_eq!(response["status"], "error");
    let message = response["message"].as_str().unwrap();
    assert!(
        message.contains("  - CONFIG_FAST follows the build setting of CONFIG_GCC"),
        "{message}"
    );
    assert!(!message.contains("ignored_settings"), "{message}");

    // The source has CHOSEN on with GCC, and naming it changes nothing.
    let response = overrides(
        "symbol.config",
        "# CONFIG_CHOSEN is not set\n",
        json!(["CONFIG_CHOSEN"]),
    );
    let message = response["message"].as_str().unwrap();
    assert!(
        message.contains("  - CONFIG_CHOSEN follows the build setting of CONFIG_GCC"),
        "{message}"
    );

    // As the source has it, the line is only noise.
    let response = overrides("same.config", "CONFIG_CHOSEN=y\n", json!(["CONFIG_CHOSEN"]));
    assert_eq!(response["status"], "ok");
}

/// Whether the release has `optional` and tristate choices, which 6.9 to
/// 6.11 took out of the language.
fn has_legacy_choices() -> bool {
    version_tuple() < (6, 9)
}

const OPTIONAL_CHOICE_TREE: &str = "config TOOL_FLAG\n\tbool\n\tdefault y\n\n\
    choice\n\tprompt \"Viewport\"\n\toptional\n\n\
    config VIEW_A\n\tbool \"A\"\n\n\
    config VIEW_B\n\tbool \"B\"\n\n\
    endchoice\n\n\
    config USES_VIEW\n\tbool \"uses a viewport\"\n\tdepends on VIEW_A || VIEW_B\n";

const OPTIONAL_CHOICE_CONFIG: &str =
    "CONFIG_TOOL_FLAG=y\nCONFIG_VIEW_A=y\n# CONFIG_VIEW_B is not set\nCONFIG_USES_VIEW=y\n";

/// A defaults file selects a member of an optional choice without a line
/// for the others, and the selection holds however often the tree is
/// calculated: a labeled symbol the choice has nothing to do with changes
/// neither the configuration nor what the members are.
#[test]
fn a_labeled_symbol_leaves_an_optional_choice_selected() {
    if !has_legacy_choices() {
        return;
    }
    let tmp = tmp_path("a_labeled_symbol_leaves_an_optional_choice_selected");
    write_tree(&tmp, &[("Kconfig", OPTIONAL_CHOICE_TREE.to_string())]);
    let defaults = tmp.join("defaults.config");
    std::fs::write(&defaults, "CONFIG_VIEW_A=y\nCONFIG_USES_VIEW=y\n").unwrap();
    for labels in [json!({}), json!({"CONFIG_TOOL_FLAG": "@//:tool_flag"})] {
        let files = decoded_files(&Host::new().run(repository_request(
            &tmp.join("Kconfig"),
            json!({"defaults": host_path(&defaults), "settings_labels": labels}),
        )));
        assert_eq!(files["rendered.config"], OPTIONAL_CHOICE_CONFIG, "{labels}");
        for expected in [
            "bool_flag(\n    name = \"CONFIG_VIEW_A\",\n    build_setting_default = True,\n",
            "bool_flag(\n    name = \"CONFIG_USES_VIEW\",\n    build_setting_default = True,\n",
        ] {
            assert!(contains(&files, "BUILD.bazel", expected), "{labels}");
        }
        assert!(!contains(&files, "BUILD.bazel", "kconfig_derived_setting"));
    }
}

/// The same under overrides, which calculate the tree for the source
/// repository's configuration and again for their own.
#[test]
fn overrides_leave_an_optional_choice_selected() {
    if !has_legacy_choices() {
        return;
    }
    let tmp = tmp_path("overrides_leave_an_optional_choice_selected");
    write_tree(&tmp, &[("Kconfig", OPTIONAL_CHOICE_TREE.to_string())]);
    let base = tmp.join("rendered.config");
    std::fs::write(&base, "CONFIG_TOOL_FLAG=y\n").unwrap();
    let config = tmp.join("override.config");
    std::fs::write(&config, "CONFIG_VIEW_A=y\nCONFIG_USES_VIEW=y\n").unwrap();
    let files = decoded_files(&Host::new().run(request(
        "overrides",
        &tmp.join("Kconfig"),
        Some(&tmp),
        json!({
            "config": host_path(&config),
            "base_config": host_path(&base),
            "kconfig_repo": "@@ext+",
            "config_ws_path": "override.config",
            "settings_labels": {"CONFIG_TOOL_FLAG": "@//:tool_flag"},
        }),
    )));
    assert_eq!(files["rendered.config"], OPTIONAL_CHOICE_CONFIG);
    assert!(contains(
        &files,
        "defs.bzl",
        "\"@@ext+//:CONFIG_VIEW_A\": True"
    ));
}

/// The configuration is the one `conf --defconfig` writes, which gives the
/// symbols a defaults file left out their values after reading it and
/// calculates the tree again: a tristate choice a file sets two members of,
/// one to `y`, comes out with that member alone.
#[test]
fn a_configuration_is_calculated_as_conf_does() {
    if !has_legacy_choices() {
        return;
    }
    let tmp = tmp_path("a_configuration_is_calculated_as_conf_does");
    let kconfig = "config MODULES\n\tbool\n\toption modules\n\tdefault y\n\n\
        choice\n\ttristate \"Pick\"\n\n\
        config FIRST\n\ttristate \"first\"\n\n\
        config SECOND\n\ttristate \"second\"\n\n\
        endchoice\n";
    write_tree(&tmp, &[("Kconfig", kconfig.to_string())]);
    let defaults = tmp.join("defaults.config");
    std::fs::write(&defaults, "CONFIG_FIRST=y\nCONFIG_SECOND=m\n").unwrap();
    let files = decoded_files(&Host::new().run(repository_request(
        &tmp.join("Kconfig"),
        json!({"defaults": host_path(&defaults)}),
    )));
    assert_eq!(
        files["rendered.config"],
        "CONFIG_MODULES=y\nCONFIG_FIRST=y\n# CONFIG_SECOND is not set\n"
    );
}

/// A value replaces the defaults in each of a symbol's definitions, under
/// that definition's dependencies, as a `default` written there would
/// apply: the first definition has none, so the value holds.
#[test]
fn a_value_applies_in_every_definition() {
    let tmp = tmp_path("a_value_applies_in_every_definition");
    let kconfig = "config GATE\n\tbool\n\n\
        config TWICE\n\tint\n\tdefault 1\n\n\
        config TWICE\n\tint\n\tdefault 2\n\tdepends on GATE\n";
    write_tree(&tmp, &[("Kconfig", kconfig.to_string())]);
    let files = decoded_files(&Host::new().run(repository_request(
        &tmp.join("Kconfig"),
        json!({"settings_values": {"CONFIG_TWICE": "7"}}),
    )));
    assert_eq!(files["rendered.config"], "CONFIG_TWICE=7\n");
}

/// An `int` nothing gives a value is written without one by the kernels
/// before 5.x (`CONFIG_PLAIN=`), where the later ones write `0`. Its
/// setting is `0` either way, so the repository lists it as `empty`, and a
/// symbol that follows a labeled one has the empty value in its `select()`.
#[test]
fn an_int_without_a_value_is_written_empty() {
    let tmp = tmp_path("an_int_without_a_value_is_written_empty");
    let kconfig = "config GATE\n\tbool\n\tdefault y\n\n\
        config PLAIN\n\tint \"Plain\"\n\n\
        config GATED\n\tint \"Gated\"\n\tdepends on GATE\n";
    write_tree(&tmp, &[("Kconfig", kconfig.to_string())]);
    let files = decoded_files(&Host::new().run(repository_request(
        &tmp.join("Kconfig"),
        json!({"settings_labels": {"CONFIG_GATE": "@//:gate"}}),
    )));
    let empty = "    empty = {\n        \"CONFIG_PLAIN\": \"0\",\n    },\n";
    let (rendered, gated) = if version_tuple() < (5, 0) {
        ("CONFIG_GATE=y\nCONFIG_PLAIN=\nCONFIG_GATED=\n", "[\"\"]")
    } else {
        ("CONFIG_GATE=y\nCONFIG_PLAIN=0\nCONFIG_GATED=0\n", "[\"0\"]")
    };
    assert_eq!(files["rendered.config"], rendered);
    assert_eq!(
        contains(&files, "BUILD.bazel", empty),
        version_tuple() < (5, 0)
    );
    assert!(contains(
        &files,
        "BUILD.bazel",
        "int_flag(\n    name = \"CONFIG_PLAIN\",\n    build_setting_default = 0,\n"
    ));
    assert!(contains(
        &files,
        "BUILD.bazel",
        &format!(
            "    name = \"CONFIG_GATED\",\n    type = \"int\",\n    value = select({{\n        \":kconfig_when.GATE_y\": {gated},\n        \":kconfig_when.GATE_n\": [],\n    }}),\n"
        )
    ));
}
