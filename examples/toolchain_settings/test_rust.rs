//! Checks the symbols that follow rustc against the compiler building this
//! file: the `unstable` feature is selected by `CONFIG_RUST_UNSTABLE`, and
//! the attribute below compiles on a nightly only.
#![cfg_attr(feature = "unstable", feature(test))]

#[test]
fn the_symbols_follow_rustc() {
    let runfiles = runfiles::Runfiles::create().unwrap();
    let path = runfiles::rlocation!(runfiles, env!("DOT_CONFIG")).unwrap();
    let config = std::fs::read_to_string(path).unwrap();
    let is_set = |name: &str| config.lines().any(|line| line == format!("{name}=y"));

    let nightly = cfg!(feature = "unstable");
    assert_eq!(is_set("CONFIG_RUSTC_IS_NIGHTLY"), nightly);
    assert_eq!(is_set("CONFIG_RUST_UNSTABLE"), nightly);

    // Follows both toolchains.
    assert_eq!(
        is_set("CONFIG_FAST_PATH"),
        is_set("CONFIG_HAVE_GCC_PLUGINS") && nightly
    );
    // Follows neither.
    assert!(is_set("CONFIG_VERBOSE"));
}
