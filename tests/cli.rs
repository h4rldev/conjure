//! End-to-end tests: drive the built `conjure` binary against throwaway C
//! projects. These cover the orchestration unit tests can't reach - `cli::run`
//! dispatch, `build::build_ctx`, dep resolution/building/linking, siblings,
//! profiles - by really invoking the toolchain through `conjure`.

use std::{
  fs,
  path::{Path, PathBuf},
  process::{Command, Output},
};

const CONJURE: &str = env!("CARGO_BIN_EXE_conjure");

fn tmp(name: &str) -> PathBuf {
  static USED: std::sync::Mutex<Option<std::collections::HashSet<String>>> =
    std::sync::Mutex::new(None);
  {
    let mut used = USED.lock().unwrap();
    let used = used.get_or_insert_with(Default::default);
    assert!(used.insert(name.to_string()), "Duplicate tmp name: {name}");
  }

  let base = std::env::var_os("CARGO_TARGET_TMPDIR")
    .map(PathBuf::from)
    .unwrap_or_else(std::env::temp_dir)
    .join(format!("it_{name}"));
  let _ = fs::remove_dir_all(&base);
  fs::create_dir_all(&base).unwrap();
  base
}

fn write(path: &Path, contents: &str) {
  if let Some(parent) = path.parent() {
    fs::create_dir_all(parent).unwrap();
  }
  fs::write(path, contents).unwrap();
}

/// The host arch spelled as an explicit GNU triple. A triple naming another
/// arch would need cross binutils and a sysroot to link, so the scoping tests
/// use the host arch, which is all they exercised on x86_64.
fn gnu_triple() -> &'static str {
  match std::env::consts::ARCH {
    "aarch64" => "aarch64-unknown-linux-gnu",
    "x86_64" => "x86_64-unknown-linux-gnu",
    other => panic!("no GNU triple for {other}: add it to gnu_triple"),
  }
}

/// The same arch under a second spelling, for the two-scope test.
fn gnu_triple_alt() -> &'static str {
  match std::env::consts::ARCH {
    "aarch64" => "aarch64-pc-linux-gnu",
    "x86_64" => "x86_64-pc-linux-gnu",
    other => panic!("no GNU triple for {other}: add it to gnu_triple_alt"),
  }
}

/// The parent library of a test fixture. MSVC exports only annotated symbols,
/// so a DLL without one produces no import library for the test to link.
fn exported_core() -> &'static str {
  r#"
#if defined(_MSC_VER)
#define EXPORT __declspec(dllexport)
#else
#define EXPORT
#endif
EXPORT int core(void) { return 42; }
"#
}

fn run(dir: &Path, args: &[&str]) -> Output {
  Command::new(CONJURE)
    .current_dir(dir)
    .args(args)
    .output()
    .unwrap()
}

fn conjure(dir: &Path, args: &[&str]) -> Output {
  let out = run(dir, args);
  assert!(
    out.status.success(),
    "conjure {args:?} failed in {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
    dir.display(),
    String::from_utf8_lossy(&out.stdout),
    String::from_utf8_lossy(&out.stderr),
  );
  out
}

fn combined(out: &Output) -> String {
  format!(
    "{}{}",
    String::from_utf8_lossy(&out.stdout),
    String::from_utf8_lossy(&out.stderr)
  )
}

/// Count `name` rows in stderr, ignoring a trailing duration and the failure
/// recap.
fn row_lines(stderr: &str, name: &str) -> usize {
  stderr
    .lines()
    .map(|line| line.split(" (").next().unwrap_or(line))
    .filter(|line| line.ends_with(&format!(" {name}")))
    .filter(|line| !line.starts_with("failed: "))
    .count()
}

/// A dynamic library named `core` with the given `tests` entries, plus a header
/// and source the tests link against.
fn test_fixture(name: &str, tests: &str) -> PathBuf {
  let dir = tmp(name);
  write(
    &dir.join("conjure.kdl"),
    &format!(
      r#"project {{
  name core
  language c
  type library
  link dynamic
  compile {{ standard c11 }}
  tests {{
{tests}
  }}
}}
"#
    ),
  );
  write(
    &dir.join("src").join("core.c"),
    r#"
#if defined(_MSC_VER)
#define EXPORT __declspec(dllexport)
#else
#define EXPORT
#endif
EXPORT int core(void) { return 42; }
"#,
  );
  write(&dir.join("src").join("core.h"), "int core(void);\n");
  dir
}

fn exe(name: &str) -> String {
  if cfg!(windows) {
    format!("{name}.exe")
  } else {
    name.to_string()
  }
}

fn shared(name: &str) -> String {
  if cfg!(windows) {
    format!("{name}.dll")
  } else if cfg!(target_os = "macos") {
    format!("lib{name}.dylib")
  } else {
    format!("lib{name}.so")
  }
}

/// These build through the real `cc`/`ar`; skip quietly where there is none.
fn have_cc() -> bool {
  cfg!(windows) || Command::new("cc").arg("--version").output().is_ok()
}

/// The cross tests use clang's `--target` with the host triple, so they need
/// clang but no cross toolchain.
fn have_clang() -> bool {
  Command::new("clang").arg("--version").output().is_ok()
}

fn have_git() -> bool {
  Command::new("git").arg("--version").output().is_ok()
}

fn have_make() -> bool {
  Command::new("make").arg("--version").output().is_ok()
}

fn have_pkg_config() -> bool {
  Command::new("pkg-config")
    .arg("--version")
    .output()
    .map(|o| o.status.success())
    .unwrap_or(false)
}

fn pkg_config_has(pkg: &str) -> bool {
  Command::new("pkg-config")
    .args(["--exists", pkg])
    .status()
    .map(|s| s.success())
    .unwrap_or(false)
}

/// A git repo holding a conjure library; returns the repo path for a
/// `remote git "<path>"` dependency.
fn git_upstream(base: &Path) -> PathBuf {
  let up = base.join("upstream");
  write(&up.join("conjure.kdl"), LIB_MANIFEST);
  write(
    &up.join("include").join("greet.h"),
    "#pragma once\nint greet(void);\n",
  );
  write(
    &up.join("src").join("greet.c"),
    "int greet(void) { return 42; }\n",
  );
  git(&up, &["init", "-q"]);
  git(&up, &["add", "."]);
  git(&up, &["commit", "-qm", "init"]);
  up
}

/// A binary consumer with a `remote git` dep on `up`.
fn git_consumer(base: &Path, up: &Path) -> PathBuf {
  let app = base.join("app");
  write(
    &app.join("conjure.kdl"),
    &format!(
      r#"project {{
  name app
  language c
  type binary
  link dynamic
  compile {{ standard c11 }}
  dependencies {{
    greet {{ remote git "{}" }}
  }}
}}
"#,
      up.display().to_string().replace('\\', "/")
    ),
  );
  write(
    &app.join("src").join("main.c"),
    "#include \"greet.h\"\nint main(void) { return greet() == 42 ? 0 : 1; }\n",
  );
  app
}

fn git(dir: &Path, args: &[&str]) {
  let out = Command::new("git")
    .current_dir(dir)
    .env("GIT_AUTHOR_NAME", "t")
    .env("GIT_AUTHOR_EMAIL", "t@t")
    .env("GIT_COMMITTER_NAME", "t")
    .env("GIT_COMMITTER_EMAIL", "t@t")
    .args(args)
    .output()
    .unwrap();
  assert!(
    out.status.success(),
    "git {args:?} failed: {}",
    String::from_utf8_lossy(&out.stderr)
  );
}

const LIB_MANIFEST: &str = r#"project {
  name greet
  language c
  type library
  link static
  compile {
    standard c11
    include "include"
  }
}
"#;

const BIN_MANIFEST: &str = r#"project {
  name hello
  language c
  type binary
  link dynamic
  compile {
    standard c11
  }
}
"#;

const MAIN_C: &str = r#"#include <stdio.h>
int main(void) {
  puts("hi");
  return 0;
}
"#;

#[test]
fn new_scaffold_builds() {
  if !have_cc() {
    return;
  }
  let dir = tmp("new");
  conjure(&dir, &["new", "app", "-l", "c"]);
  let app = dir.join("app");
  assert!(app.join("conjure.kdl").is_file());
  conjure(&app, &["build"]);
  assert!(app.join("bin").join("default").join(exe("app")).is_file());
}

#[test]
fn library_dynamic_builds() {
  if !have_cc() {
    return;
  }
  let dir = tmp("lib_dyn");
  write(
    &dir.join("conjure.kdl"),
    r#"project {
  name greet
  language c
  type library
  link dynamic
  compile { standard c11 }
}
"#,
  );
  write(
    &dir.join("src").join("greet.c"),
    "int greet(void) { return 42; }\n",
  );

  conjure(&dir, &["build"]);
  assert!(dir.join("lib/default").join(shared("greet")).is_file());
}

#[test]
fn binary_builds_and_reruns_are_noops() {
  if !have_cc() {
    return;
  }
  let dir = tmp("bin");
  write(&dir.join("conjure.kdl"), BIN_MANIFEST);
  write(&dir.join("src").join("main.c"), MAIN_C);

  conjure(&dir, &["build"]);
  assert!(dir.join("bin").join("default").join(exe("hello")).is_file());

  let again = conjure(&dir, &["build"]);
  assert!(
    combined(&again).contains("Nothing to do"),
    "{}",
    combined(&again)
  );

  let forced = conjure(&dir, &["build", "--force"]);
  assert!(!combined(&forced).contains("Nothing to do"));
}

#[test]
fn binary_links_static_local_dep_and_runs() {
  if !have_cc() {
    return;
  }
  let base = tmp("localdep");

  write(
    &base.join("greet").join("conjure.kdl"),
    r#"project {
  name greet
  language c
  type library
  link static
  compile {
    standard c11
    include "include"
  }
}
"#,
  );
  write(
    &base.join("greet").join("include").join("greet.h"),
    "#pragma once\nint greet(void);\n",
  );
  write(
    &base.join("greet").join("src").join("greet.c"),
    "int greet(void) { return 42; }\n",
  );

  write(
    &base.join("app").join("conjure.kdl"),
    r#"project {
  name app
  language c
  type binary
  link dynamic
  compile { standard c11 }
  dependencies {
    greet { local "../greet" }
  }
}
"#,
  );
  write(
    &base.join("app").join("src").join("main.c"),
    "#include \"greet.h\"\nint main(void) { return greet() == 42 ? 0 : 1; }\n",
  );

  let app = base.join("app");
  conjure(&app, &["build"]);
  let bin = app.join("bin").join("default").join(exe("app"));
  assert!(bin.is_file());

  let status = Command::new(&bin).status().unwrap();
  assert!(status.success(), "app exited with {status}");
}

#[test]
fn siblings_build_together() {
  if !have_cc() {
    return;
  }
  let dir = tmp("siblings");
  write(
    &dir.join("conjure.kdl"),
    r#"project {
  name root
  language c
  type binary
  link dynamic
  compile { standard c11 }
  siblings {
    sub "sub"
  }
}
"#,
  );
  write(&dir.join("src").join("main.c"), MAIN_C);
  write(
    &dir.join("sub/conjure.kdl"),
    r#"project {
  name sub
  language c
  type binary
  link dynamic
  compile { standard c11 }
}
"#,
  );
  write(&dir.join("sub").join("src").join("main.c"), MAIN_C);

  conjure(&dir, &["build"]);
  // With siblings present, artifacts are scoped by project name.
  assert!(
    dir
      .join("bin")
      .join("root")
      .join("default")
      .join(exe("root"))
      .is_file()
  );
  assert!(
    dir
      .join("bin")
      .join("sub")
      .join("default")
      .join(exe("sub"))
      .is_file()
  );
}

#[test]
fn profile_places_artifact_under_the_profile() {
  if !have_cc() {
    return;
  }
  let dir = tmp("profile");
  write(
    &dir.join("conjure.kdl"),
    r#"project {
  name hello
  language c
  type binary
  link dynamic
  compile { standard c11 }
  profiles {
    debug { c_flags -g }
  }
}
"#,
  );
  write(&dir.join("src").join("main.c"), MAIN_C);

  conjure(&dir, &["as", "debug", "build"]);
  assert!(dir.join("bin").join("debug").join(exe("hello")).is_file());
}

#[test]
fn compile_commands_lists_sources() {
  if !have_cc() {
    return;
  }
  let dir = tmp("ccjson");
  write(&dir.join("conjure.kdl"), BIN_MANIFEST);
  write(&dir.join("src").join("main.c"), MAIN_C);

  conjure(&dir, &["compile-commands"]);
  let json = fs::read_to_string(dir.join("compile_commands.json")).unwrap();
  assert!(json.contains("main.c"), "compile_commands.json: {json}");
}

#[test]
fn missing_compile_section_is_an_error() {
  let dir = tmp("nocompile");
  write(
    &dir.join("conjure.kdl"),
    r#"project {
  name bad
  language c
  type binary
  link dynamic
}
"#,
  );
  write(&dir.join("src").join("main.c"), MAIN_C);

  let out = run(&dir, &["build"]);
  assert!(!out.status.success());
  assert!(!combined(&out).trim().is_empty());
}

#[test]
fn init_scaffolds_in_place() {
  if !have_cc() {
    return;
  }
  let dir = tmp("init");
  conjure(&dir, &["init", "-n", "initproj", "-l", "c"]);
  assert!(dir.join("conjure.kdl").is_file());
  assert!(dir.join("src").join("main.c").is_file());

  conjure(&dir, &["build"]);
  assert!(
    dir
      .join("bin")
      .join("default")
      .join(exe("initproj"))
      .is_file()
  );
}

#[test]
fn add_then_rm_rewrites_manifest() {
  if !have_cc() {
    return;
  }
  let base = tmp("addrm");
  write(&base.join("greet").join("conjure.kdl"), LIB_MANIFEST);
  write(
    &base.join("greet").join("include").join("greet.h"),
    "#pragma once\nint greet(void);\n",
  );
  write(
    &base.join("greet").join("src").join("greet.c"),
    "int greet(void) { return 42; }\n",
  );

  write(&base.join("app").join("conjure.kdl"), BIN_MANIFEST);
  write(&base.join("app").join("src").join("main.c"), MAIN_C);
  let app = base.join("app");

  conjure(&app, &["add", "local", "../greet"]);
  let manifest = fs::read_to_string(app.join("conjure.kdl")).unwrap();
  assert!(manifest.contains("greet"), "{manifest}");

  conjure(&app, &["rm", "greet"]);
  let manifest = fs::read_to_string(app.join("conjure.kdl")).unwrap();
  assert!(!manifest.contains("greet"), "{manifest}");
}

#[test]
fn rm_missing_dependency_errors() {
  let dir = tmp("rm_missing");
  write(&dir.join("conjure.kdl"), BIN_MANIFEST);
  write(&dir.join("src").join("main.c"), MAIN_C);

  let out = run(&dir, &["rm", "nope"]);
  assert!(!out.status.success());
}

#[test]
fn static_library_root_builds_archive() {
  if !have_cc() {
    return;
  }
  let dir = tmp("lib_static");
  write(&dir.join("conjure.kdl"), LIB_MANIFEST);
  write(
    &dir.join("include").join("greet.h"),
    "#pragma once\nint greet(void);\n",
  );
  write(
    &dir.join("src").join("greet.c"),
    "int greet(void) { return 42; }\n",
  );

  conjure(&dir, &["build"]);
  let archive = if cfg!(target_env = "msvc") {
    "greet.lib"
  } else {
    "libgreet.a"
  };
  assert!(dir.join("lib").join("default").join(archive).is_file());
}

#[test]
fn binary_conjure_dep_is_rejected() {
  if !have_cc() {
    return;
  }
  let base = tmp("bindep");
  write(&base.join("tool").join("conjure.kdl"), BIN_MANIFEST);
  write(&base.join("tool").join("src").join("main.c"), MAIN_C);

  write(
    &base.join("app/conjure.kdl"),
    r#"project {
  name app
  language c
  type binary
  link dynamic
  compile { standard c11 }
  dependencies {
    hello { local "../tool" }
  }
}
"#,
  );
  write(&base.join("app").join("src").join("main.c"), MAIN_C);

  let out = run(&base.join("app"), &["build"]);
  assert!(!out.status.success());
  assert!(
    combined(&out).contains("binary conjure"),
    "{}",
    combined(&out)
  );
}

#[test]
fn git_remote_dep_clones_locks_and_builds() {
  if !have_cc() || !have_git() {
    return;
  }
  let base = tmp("gitdep");
  let up = git_upstream(&base);
  let app = git_consumer(&base, &up);

  // build clones + auto-locks the unlocked dep
  conjure(&app, &["build"]);
  assert!(
    app.join("conjure.lock").is_file(),
    "auto-lock should write a lock"
  );
  let bin = app.join("bin").join("default").join(exe("app"));
  assert!(bin.is_file());
  assert!(Command::new(&bin).status().unwrap().success());

  // lock re-pins offline; update re-fetches
  conjure(&app, &["lock"]);
  conjure(&app, &["update"]);
}
#[test]
fn remote_dep_reuses_cache_on_rebuild() {
  if !have_cc() || !have_git() {
    return;
  }
  let base = tmp("gitcache");
  let up = git_upstream(&base);
  let app = git_consumer(&base, &up);

  conjure(&app, &["build"]);

  // --force makes the consumer rebuild; the dep key is its commit, unchanged,
  // so the dep library comes from cache instead of being rebuilt.
  let again = conjure(&app, &["build", "--force"]);
  assert!(
    combined(&again).contains("Reusing cached"),
    "{}",
    combined(&again)
  );
}

#[test]
fn dependency_pkg_config_is_resolved() {
  if !have_cc() || !pkg_config_has("zlib") {
    return;
  }
  let base = tmp("pkgconfig");

  write(&base.join("greet").join("conjure.kdl"), LIB_MANIFEST);
  write(
    &base.join("greet/include/greet.h"),
    "#pragma once\nint greet(void);\n",
  );
  write(
    &base.join("greet").join("src").join("greet.c"),
    "int greet(void) { return 42; }\n",
  );

  let app = base.join("app");
  write(
    &app.join("conjure.kdl"),
    r#"project {
  name app
  language c
  type binary
  link dynamic
  compile { standard c11 }
  dependencies {
    greet {
      local "../greet"
      pkg_config "zlib"
    }
  }
}
"#,
  );
  // <zlib.h> is only reachable through the pkg-config cflags, and zlibVersion
  // only links through its libs - so this fails if resolve_pkg_config is wrong.
  write(
    &app.join("src").join("main.c"),
    "#include \"greet.h\"\n#include <zlib.h>\n\
     int main(void) {\n\
     \x20 return (greet() == 42 && zlibVersion()[0] != '\\0') ? 0 : 1;\n\
     }\n",
  );

  conjure(&app, &["build"]);
  let bin = app.join("bin").join("default").join(exe("app"));
  assert!(Command::new(&bin).status().unwrap().success());
}

const MK_MAKEFILE: &str = "all: libgreet.a\n\
libgreet.a: greet.o\n\
\tar rcs $@ $^\n\
greet.o: greet.c\n\
\tcc -c $< -o $@\n";

#[test]
fn make_dep_builds_and_links() {
  if !have_cc() || !have_make() {
    return;
  }
  let base = tmp("makedep");

  let mk = base.join("mkdep");
  write(&mk.join("Makefile"), MK_MAKEFILE);
  write(&mk.join("greet.h"), "#pragma once\nint greet(void);\n");
  write(&mk.join("greet.c"), "int greet(void) { return 42; }\n");

  let app = base.join("app");
  write(
    &app.join("conjure.kdl"),
    r#"project {
  name app
  language c
  type binary
  link dynamic
  compile { standard c11 }
  dependencies {
    mk {
      local "../mkdep"
      build make
    }
  }
}
"#,
  );
  write(
    &app.join("src/main.c"),
    "#include \"greet.h\"\nint main(void) { return greet() == 42 ? 0 : 1; }\n",
  );

  conjure(&app, &["build"]);
  let bin = app.join("bin").join("default").join(exe("app"));
  assert!(bin.is_file());
  assert!(Command::new(&bin).status().unwrap().success());
}

const STAGED_MAKEFILE: &str = "all: libgreet.a\n\
libgreet.a: greet.o\n\
\t@echo \"$(CC)\" > cc.txt\n\
\tar rcs $@ $^\n\
greet.o: greet.c\n\
\t$(CC) -c $< -o $@\n";

#[cfg(target_os = "linux")]
#[test]
fn cross_local_dep_builds_from_a_staged_copy() {
  if !have_cc() || !have_make() || !have_clang() {
    return;
  }
  let base = tmp("dep_stage");

  let mk = base.join("mkdep");
  write(&mk.join("Makefile"), STAGED_MAKEFILE);
  write(&mk.join("greet.h"), "#pragma once\nint greet(void);\n");
  write(&mk.join("greet.c"), "int greet(void) { return 42; }\n");

  let app = base.join("app");
  write(
    &app.join("conjure.kdl"),
    &r#"project {
  name app
  language c
  type binary
  link dynamic
  compile { standard c11 }
  profiles {
    alt {
      cc clang
      target "x86_64-unknown-linux-gnu"
    }
  }
  dependencies {
    mk {
      local "../mkdep"
      build make
    }
  }
}
"#
    .replace("x86_64-unknown-linux-gnu", gnu_triple()),
  );
  write(
    &app.join("src/main.c"),
    "#include \"greet.h\"\nint main(void) { return greet() == 42 ? 0 : 1; }\n",
  );

  conjure(&app, &["build"]);
  let host_cc = std::fs::read_to_string(mk.join("cc.txt")).unwrap();

  conjure(&app, &["build", "-p", "alt"]);
  let staged = app.join(format!(".conjure/deps/{}/mk", gnu_triple()));
  assert!(staged.join("libgreet.a").is_file());
  let staged_cc = std::fs::read_to_string(staged.join("cc.txt")).unwrap();
  assert!(staged_cc.contains("clang"), "staged build ran {staged_cc}");
  assert_eq!(
    std::fs::read_to_string(mk.join("cc.txt")).unwrap(),
    host_cc,
    "a cross build must not build in the local dependency's tree"
  );

  conjure(&app, &["build"]);
  assert_eq!(std::fs::read_to_string(mk.join("cc.txt")).unwrap(), host_cc);
}

#[test]
fn sibling_profiles_resolve_independently() {
  if !have_cc() {
    return;
  }
  let dir = tmp("sib_profiles");
  write(
    &dir.join("conjure.kdl"),
    r#"project {
  name root
  language c
  type binary
  link dynamic
  compile { standard c11 }
  profiles { dev { c_flags "-DROOT" } }
  siblings { sib "sib" }
}
"#,
  );
  // root: ROOT set, SIB not
  write(
    &dir.join("src").join("main.c"),
    "#ifndef ROOT\n#error Root missing ROOT\n#endif\n#ifdef SIB\n#error root leaked SIB\n#endif\nint main(void){return 0;}\n",
  );
  write(
    &dir.join("sib").join("conjure.kdl"),
    r#"project {
  name sib
  language c
  type binary
  link dynamic
  compile { standard c11 }
  profiles { dev { c_flags "-DSIB" } }
}
"#,
  );
  // sib: SIB set, ROOT not
  write(
    &dir.join("sib").join("src").join("main.c"),
    "#ifndef SIB\n#error Sib missing SIB\n#endif\n#ifdef ROOT\n#error Sib leaked ROOT\n#endif\nint main(void){return 0;}\n",
  );

  conjure(&dir, &["build", "-p", "dev"]);
  assert!(dir.join("bin/root/dev").join(exe("root")).is_file());
  assert!(dir.join("bin/sib/dev").join(exe("sib")).is_file());
}

#[test]
fn sibling_without_profile_builds_default() {
  if !have_cc() {
    return;
  }
  let dir = tmp("sib_default");
  write(
    &dir.join("conjure.kdl"),
    r#"project {
  name root
  language c
  type binary
  link dynamic
  compile { standard c11 }
  profiles { dev { c_flags "-DROOT" } }
  siblings { sib "sib" }
}
"#,
  );
  write(
    &dir.join("src").join("main.c"),
    "int main(void){return 0;}\n",
  );
  write(
    &dir.join("sib/conjure.kdl"),
    r#"project {
  name sib
  language c
  type binary
  link dynamic
  compile { standard c11 }
}
"#,
  );
  // sibling has no `dev`, so it must build default and must NOT see ROOT
  write(
    &dir.join("sib").join("src").join("main.c"),
    "#ifdef ROOT\n#error Sibling inherited ROOT\n#endif\nint main(void){return 0;}\n",
  );

  let out = conjure(&dir, &["build", "-p", "dev"]);
  assert!(combined(&out).contains("no `dev` profile"));
  assert!(
    dir
      .join("bin")
      .join("root")
      .join("dev")
      .join(exe("root"))
      .is_file()
  );
  assert!(
    dir
      .join("bin")
      .join("sib")
      .join("default")
      .join(exe("sib"))
      .is_file()
  );
}

#[test]
fn no_siblings_builds_only_root() {
  if !have_cc() {
    return;
  }
  let dir = tmp("no_sibs");
  write(
    &dir.join("conjure.kdl"),
    r#"project {
  name root
  language c
  type binary
  link dynamic
  compile { standard c11 }
  siblings { sib "sib" }
}
"#,
  );
  write(
    &dir.join("src").join("main.c"),
    "int main(void){return 0;}\n",
  );
  write(
    &dir.join("sib/conjure.kdl"),
    r#"project {
  name sib
  language c
  type binary
  link dynamic
  compile { standard c11 }
}
"#,
  );
  write(
    &dir.join("sib").join("src").join("main.c"),
    "int main(void){return 0;}\n",
  );

  conjure(&dir, &["build", "--no-siblings"]);
  assert!(
    dir
      .join("bin")
      .join("root")
      .join("default")
      .join(exe("root"))
      .is_file()
  );
  assert!(
    !dir
      .join("bin")
      .join("sib")
      .join("default")
      .join(exe("sib"))
      .is_file()
  );
}

#[test]
fn compile_commands_include_siblings() {
  if !have_cc() {
    return;
  }
  let dir = tmp("ccjson_sibs");
  write(
    &dir.join("conjure.kdl"),
    r#"project {
  name root
  language c
  type binary
  link dynamic
  compile { standard c11 }
  siblings { sib "sib" }
}
"#,
  );
  write(&dir.join("src/main.c"), MAIN_C);
  write(
    &dir.join("sib/conjure.kdl"),
    r#"project {
  name sib
  language c
  type binary
  link dynamic
  compile { standard c11 }
}
"#,
  );
  write(&dir.join("sib/src/main.c"), MAIN_C);

  let norm = |s: &str| s.replace("\\\\", "/").replace('\\', "/");
  let sib_src = norm(
    &Path::new("sib")
      .join("src")
      .join("main.c")
      .display()
      .to_string(),
  );

  conjure(&dir, &["compile-commands"]);
  let json =
    norm(&fs::read_to_string(dir.join("compile_commands.json")).unwrap());
  assert!(json.contains("main.c"));
  assert!(json.contains(&sib_src), "Sibling sources missing: {json}");

  conjure(&dir, &["compile-commands", "--no-siblings"]);
  let json =
    norm(&fs::read_to_string(dir.join("compile_commands.json")).unwrap());
  assert!(
    !json.contains(&sib_src),
    "Unexpected sibling entries: {json}"
  );
}

#[test]
fn compile_commands_are_structured_and_cover_tests() {
  if !have_cc() {
    return;
  }
  let dir = tmp("ccjson_struct");
  write(
    &dir.join("conjure.kdl"),
    r#"project {
  name core
  language c
  type library
  link dynamic
  compile { standard c11 }
  tests {
    unit { src "src/test/unit.c" }
  }
}
"#,
  );
  write(&dir.join("src/core.c"), "int core(void) { return 42; }\n");
  write(&dir.join("src/core.h"), "int core(void);\n");
  write(
    &dir.join("src/test/unit.c"),
    "#include \"../core.h\"\nint main(void) { return core() == 42 ? 0 : 1; }\n",
  );

  conjure(&dir, &["compile-commands"]);
  let text = fs::read_to_string(dir.join("compile_commands.json")).unwrap();
  let entries: Vec<serde_json::Value> = serde_json::from_str(&text).unwrap();
  assert_eq!(entries.len(), 2, "{text}");

  let canon = |p: &str| fs::canonicalize(p).unwrap();
  let root = fs::canonicalize(&dir).unwrap();
  let core = fs::canonicalize(dir.join("src").join("core.c")).unwrap();
  let unit =
    fs::canonicalize(dir.join("src").join("test").join("unit.c")).unwrap();

  for entry in &entries {
    assert_eq!(canon(entry["directory"].as_str().unwrap()), root, "{entry}");
  }

  let files: Vec<PathBuf> = entries
    .iter()
    .map(|e| canon(e["file"].as_str().unwrap()))
    .collect();
  assert_eq!(files.iter().filter(|f| **f == core).count(), 1, "{text}");
  assert_eq!(files.iter().filter(|f| **f == unit).count(), 1, "{text}");

  let compiles = |entry: &serde_json::Value, want: &Path| {
    entry["arguments"]
      .as_array()
      .unwrap()
      .iter()
      .any(|a| fs::canonicalize(a.as_str().unwrap()).is_ok_and(|p| p == want))
  };
  let entry_for = |file: &Path| {
    entries
      .iter()
      .find(|e| canon(e["file"].as_str().unwrap()) == *file)
      .unwrap()
  };

  // The project's own entry compiles core.c, not the test source.
  assert!(compiles(entry_for(&core), &core));
  assert!(!compiles(entry_for(&core), &unit));
  // The test target compiles the test source, not the project's.
  assert!(compiles(entry_for(&unit), &unit));
  assert!(!compiles(entry_for(&unit), &core));
}

/// A non-native `--arch x86` must resolve the matching `vcvarsall.bat x86`
/// environment, not the host x64 one, and actually emit a 32-bit PE.
/// Windows-msvc only; needs VS's x86 tools installed.
#[cfg(all(windows, target_env = "msvc"))]
#[test]
fn msvc_arch_uses_matching_vcvars() {
  let dir = tmp("msvc_arch");
  conjure(&dir, &["new", "app", "-l", "c", "-a", "x86"]);
  let app = dir.join("app");
  conjure(&app, &["build"]);
  let exe_path = app.join("bin").join("default").join(exe("app"));
  assert_eq!(pe_machine(&exe_path), 0x014c, "expected IR386 PE, not x64");
}

/// COFF `Machine` field (`IMAGE_FILE_MACHINE_*`) from a PE image.
#[cfg(all(windows, target_env = "msvc"))]
fn pe_machine(path: &Path) -> u16 {
  let bytes = fs::read(path).unwrap();
  let pe = u32::from_le_bytes(bytes[0x3c..0x40].try_into().unwrap()) as usize;
  assert_eq!(&bytes[pe..pe + 4], b"PE\0\0");
  u16::from_le_bytes(bytes[pe + 4..pe + 6].try_into().unwrap())
}

#[test]
fn test_targets_link_the_parent_library() {
  if !have_cc() {
    return;
  }
  let dir = tmp("tests_field");

  let manifest = r#"project {
  name core
  language c
  type library
  link dynamic
  compile { standard c11 }
  tests {
    unit { src "src/test/unit.c" }
  }
}
"#;
  write(&dir.join("conjure.kdl"), manifest);
  write(
    &dir.join("src").join("core.c"),
    r#"
#if defined(_MSC_VER)
#define EXPORT __declspec(dllexport)
#else
#define EXPORT
#endif
EXPORT int core(void) { return 42; }
"#,
  );
  write(&dir.join("src").join("core.h"), "int core(void);\n");
  write(
    &dir.join("src").join("test").join("unit.c"),
    "#include \"../core.h\"\nint main(void) { return core() == 42 ? 0 : 1; }\n",
  );

  conjure(&dir, &["test"]);
  assert!(
    dir
      .join("bin")
      .join("unit")
      .join("default")
      .join(exe("unit"))
      .is_file()
  );
}

#[test]
fn test_ui_resolves_one_row_per_target() {
  if !have_cc() {
    return;
  }
  let dir = tmp("test_ui_rows");

  let manifest = r#"project {
  name core
  language c
  type library
  link dynamic
  compile { standard c11 }
  tests {
    alpha { src "src/test/alpha.c" }
    beta { src "src/test/beta.c" }
  }
}
"#;
  write(&dir.join("conjure.kdl"), manifest);
  write(
    &dir.join("src").join("core.c"),
    r#"
#if defined(_MSC_VER)
#define EXPORT __declspec(dllexport)
#else
#define EXPORT
#endif
EXPORT int core(void) { return 42; }
"#,
  );
  write(&dir.join("src").join("core.h"), "int core(void);\n");
  for name in ["alpha", "beta"] {
    write(
      &dir.join("src").join("test").join(format!("{name}.c")),
      "#include \"../core.h\"\nint main(void) { return core() == 42 ? 0 : 1; }\n",
    );
  }

  let out = conjure(&dir, &["test"]);
  let err = String::from_utf8_lossy(&out.stderr);

  let position = |needle: &str| {
    err
      .lines()
      .position(|line| {
        line.split(" (").next().unwrap_or(line).ends_with(needle)
      })
      .unwrap_or_else(|| panic!("no line ending with `{needle}`:\n{err}"))
  };
  let build_header = position("Building tests");
  let run_header = position("Running tests");
  let summary = position("test result: ok. 2 passed");

  assert!(build_header < run_header, "build header before run:\n{err}");
  assert!(run_header < summary, "summary after the run header:\n{err}");
  for name in ["alpha", "beta"] {
    // Phase rows are live-only: plain mode has the headers and summary, not
    // copies of each row.
    assert_eq!(row_lines(&err, name), 0, "stderr:\n{err}");
  }

  // Plain mode logs one line per compile step, so each source is compiled and
  // named once; the target header may name it as well.
  for src in ["core.c", "alpha.c", "beta.c"] {
    let compiled = err
      .lines()
      .filter(|line| line.contains(" Compiling "))
      .filter(|line| line.split(" (").next().unwrap_or(line).ends_with(src))
      .count();
    assert_eq!(compiled, 1, "stderr:\n{err}");
  }
  assert!(!err.contains("\x1b[?25"), "stderr:\n{err}");
}

#[test]
fn test_ui_marks_only_the_broken_target() {
  if !have_cc() {
    return;
  }
  let dir = tmp("test_ui_failure");
  let manifest = r#"project {
  name core
  language c
  type library
  link dynamic
  compile { standard c11 }
  tests {
    alpha { src "src/test/alpha.c" }
    beta { src "src/test/beta.c" }
  }
}
"#;
  write(&dir.join("conjure.kdl"), manifest);
  write(
    &dir.join("src").join("core.c"),
    "int core(void) { return 42; }\n",
  );
  write(&dir.join("src").join("core.h"), "int core(void);\n");
  write(
    &dir.join("src").join("test").join("alpha.c"),
    "#include \"../core.h\"\nint main(void) { return core() == 42 ? 0 : 1; }\n",
  );
  write(
    &dir.join("src").join("test").join("beta.c"),
    "#error broken target\n",
  );

  let out = run(&dir, &["test"]);
  assert!(!out.status.success());
  let err = String::from_utf8_lossy(&out.stderr);

  assert!(
    err.lines().any(|line| {
      let line = line.split(" (").next().unwrap_or(line);
      line.contains('✗') && line.ends_with(" beta")
    }),
    "broken target must have a failed row:\n{err}"
  );
  assert!(
    err.lines().any(|line| {
      let line = line.split(" (").next().unwrap_or(line);
      line.contains('✗') && line.ends_with(" Building tests")
    }),
    "header must fail with the batch:\n{err}"
  );
}

#[test]
fn profile_tests_only_build_under_their_profile() {
  if !have_cc() {
    return;
  }
  let dir = tmp("profile_tests");
  let manifest = r#"project {
  name app
  language c
  type binary
  link dynamic
  compile { standard c11 }
  profiles {
    lib {
      type library
      link dynamic 
      tests { unit { src "src/test/unit.c" } }
    }
  }
}
"#;
  write(&dir.join("conjure.kdl"), manifest);
  write(&dir.join("src/main.c"), "int main(void) { return 0; }\n");
  write(
    &dir.join("src/lib.c"),
    r#"
#if defined(_MSC_VER)
#define EXPORT __declspec(dllexport)
#else
#define EXPORT
#endif
EXPORT int core(void) { return 42; }
"#,
  );
  write(&dir.join("src/core.h"), "int core(void);\n");
  write(
    &dir.join("src").join("test").join("unit.c"),
    "#include \"../core.h\"\nint main(void) { return core() == 42 ? 0 : 1; }\n",
  );

  // Base is a binary with no tests, so plain `test` has nothing to build.
  assert!(!run(&dir, &["test"]).status.success());

  // Under `lib` the project is a library and the profile's tests apply.
  conjure(&dir, &["test", "-p", "lib"]);
  assert!(
    dir
      .join("bin")
      .join("unit")
      .join("lib")
      .join(exe("unit"))
      .is_file()
  );
}

#[test]
fn output_map_controls_binary_layout() {
  if !have_cc() {
    return;
  }
  let dir = tmp("output_bin");
  write(
    &dir.join("conjure.kdl"),
    r#"project {
  name out
  language c
  type binary
  link dynamic
  compile { standard c11 }
  output {
    bin "artifacts"
  }
}
"#,
  );
  write(
    &dir.join("src").join("main.c"),
    "int main(void) { return 0; }\n",
  );

  conjure(&dir, &["build"]);
  assert!(
    dir
      .join("artifacts")
      .join("default")
      .join(exe("out"))
      .is_file()
  );
}

#[test]
fn output_map_controls_library_layout() {
  if !have_cc() {
    return;
  }
  let dir = tmp("output_lib");
  write(
    &dir.join("conjure.kdl"),
    r#"project {
  name outlib
  language c
  type library
  link static
  compile { standard c11 }
  output {
    lib "artifacts-lib"
  }
}
"#,
  );
  write(
    &dir.join("src").join("outlib.c"),
    "int outlib(void) { return 1; }\n",
  );

  conjure(&dir, &["build"]);
  let archive = if cfg!(target_env = "msvc") {
    "outlib.lib"
  } else {
    "liboutlib.a"
  };
  assert!(
    dir
      .join("artifacts-lib")
      .join("default")
      .join(archive)
      .is_file()
  );
}

#[cfg(unix)]
#[test]
fn symlink_binaries_survives_rebuilds() {
  if !have_cc() {
    return;
  }
  let dir = tmp("symlink_rebuild");
  write(
    &dir.join("conjure.kdl"),
    r#"project {
  name linkme
  language c
  type binary
  link dynamic
  compile { standard c11 }
  output {
    symlink_binaries #true
  }
}
"#,
  );
  write(
    &dir.join("src").join("main.c"),
    "int main(void) { return 0; }\n",
  );

  conjure(&dir, &["build"]);
  let link = dir.join(exe("linkme"));
  assert!(
    link.symlink_metadata().is_ok(),
    "no symlink at {}",
    link.display()
  );
  assert_eq!(
    fs::canonicalize(&link).unwrap(),
    fs::canonicalize(dir.join("bin").join("default").join(exe("linkme")))
      .unwrap()
  );

  // A forced relink must replace the existing link, not fail on it.
  conjure(&dir, &["build", "--force"]);
  assert!(link.symlink_metadata().is_ok());
}

#[cfg(unix)]
#[test]
fn test_targets_inherit_symlink_binaries() {
  if !have_cc() {
    return;
  }
  let dir = tmp("test_symlink");
  write(
    &dir.join("conjure.kdl"),
    r#"project {
  name core
  language c
  type library
  link static
  compile { standard c11 }
  output {
    symlink_binaries "true"
  }
  tests {
    unit { src "src/test_unit.c" }
  }
}
"#,
  );
  write(
    &dir.join("src").join("core.c"),
    "int core(void) { return 42; }\n",
  );
  write(&dir.join("src").join("core.h"), "int core(void);\n");
  write(
    &dir.join("src").join("test_unit.c"),
    "#include \"core.h\"\nint main(void) { return core() == 42 ? 0 : 1; }\n",
  );

  conjure(&dir, &["test"]);
  let link = dir.join(exe("unit"));
  assert!(
    link.symlink_metadata().is_ok(),
    "no symlink at {}",
    link.display()
  );

  // Test binaries always rebuild, so the link must be replaced on re-runs.
  conjure(&dir, &["test"]);
  assert!(link.symlink_metadata().is_ok());
}

#[test]
fn profile_artifact_name_changes_the_library_file() {
  if !have_cc() {
    return;
  }
  let dir = tmp("artifact_name");
  write(
    &dir.join("conjure.kdl"),
    r#"project {
  name greet
  language c
  type library
  link static
  compile { standard c11 }
  profiles {
    debug {
      artifact "greet-debug"
    }
  }
}
"#,
  );
  write(
    &dir.join("src").join("greet.c"),
    "int greet(void) { return 42; }\n",
  );

  conjure(&dir, &["build", "-p", "debug"]);
  let archive = if cfg!(target_env = "msvc") {
    "greet-debug.lib"
  } else {
    "libgreet-debug.a"
  };
  assert!(dir.join("lib").join("debug").join(archive).is_file());
}

#[test]
fn only_changed_sources_recompile() {
  if !have_cc() {
    return;
  }
  let dir = tmp("incremental");
  write(
    &dir.join("conjure.kdl"),
    r#"project {
  name inc
  language c
  type binary
  link dynamic
  compile { standard c11 }
}
"#,
  );
  write(
    &dir.join("src").join("a.c"),
    "int a(void) { return 1; }\nint main(void) { return a() - 1; }\n",
  );
  write(&dir.join("src").join("b.c"), "int b(void) { return 2; }\n");

  conjure(&dir, &["build"]);

  let ext = if cfg!(target_env = "msvc") {
    "obj"
  } else {
    "o"
  };
  let obj_dir = dir
    .join(".conjure")
    .join("build")
    .join("obj")
    .join("default");
  let a_obj = obj_dir.join(format!("src_a.{ext}"));
  let b_obj = obj_dir.join(format!("src_b.{ext}"));
  assert!(a_obj.is_file() && b_obj.is_file());

  let a_before = fs::metadata(&a_obj).unwrap().modified().unwrap();
  let b_before = fs::metadata(&b_obj).unwrap().modified().unwrap();

  std::thread::sleep(std::time::Duration::from_millis(1100));
  write(
    &dir.join("src").join("a.c"),
    "int a(void) { return 7; }\nint main(void) { return a() - 7; }\n",
  );
  conjure(&dir, &["build"]);

  assert_eq!(
    fs::metadata(&b_obj).unwrap().modified().unwrap(),
    b_before,
    "unchanged source was recompiled"
  );
  assert!(
    fs::metadata(&a_obj).unwrap().modified().unwrap() > a_before,
    "changed source was not recompiled"
  );
}

#[test]
fn test_targets_merge_their_own_flags() {
  if !have_cc() {
    return;
  }
  let dir = tmp("test_flags");
  write(
    &dir.join("conjure.kdl"),
    r#"project {
  name core
  language c
  type library
  link static
  compile { standard c11 }
  tests {
    unit {
      src "src/test_unit.c"
      c_flags -DTEST_ONLY
      include "tests_include"
    }
  }
}
"#,
  );
  write(
    &dir.join("src").join("core.c"),
    "#ifdef TEST_ONLY\n#error library leaked test flags\n#endif\nint core(void) { return 42; }\n",
  );
  write(&dir.join("src").join("core.h"), "int core(void);\n");
  write(
    &dir.join("tests_include").join("helper.h"),
    "#pragma once\n",
  );
  write(
    &dir.join("src").join("test_unit.c"),
    "#include \"core.h\"\n#include \"helper.h\"\n#ifndef TEST_ONLY\n#error test missing its flags\n#endif\nint main(void) { return core() == 42 ? 0 : 1; }\n",
  );

  conjure(&dir, &["test"]);
  assert!(
    dir
      .join("bin")
      .join("unit")
      .join("default")
      .join(exe("unit"))
      .is_file()
  );
}

#[test]
fn build_records_object_dependencies() {
  if !have_cc() {
    return;
  }
  let dir = tmp("objdeps");
  write(
    &dir.join("conjure.kdl"),
    r#"project {
  name dep
  language c
  type binary
  link dynamic
  compile { standard c11 }
}
"#,
  );
  write(&dir.join("src").join("local.h"), "#pragma once\n");
  write(
    &dir.join("src").join("main.c"),
    "#include \"local.h\"\nint main(void) { return 0; }\n",
  );

  conjure(&dir, &["build"]);

  let graph = dir
    .join(".conjure")
    .join("build")
    .join("objdeps")
    .join("default.kdl");
  let text = fs::read_to_string(&graph).unwrap();
  assert!(text.contains("main.c"), "graph missing source: {text}");
  assert!(text.contains("local.h"), "graph missing header: {text}");
}

#[test]
fn header_change_recompiles_only_dependents() {
  if !have_cc() {
    return;
  }
  let dir = tmp("header_incremental");
  write(
    &dir.join("conjure.kdl"),
    r#"project {
  name hdr
  language c
  type binary
  link dynamic
  compile { standard c11 }
}
"#,
  );
  write(
    &dir.join("src").join("a.c"),
    "#include \"h.h\"\nint main(void) { return VALUE - 1; }\n",
  );
  write(&dir.join("src").join("b.c"), "int b(void) { return 2; }\n");
  write(&dir.join("src").join("h.h"), "#define VALUE 1\n");

  conjure(&dir, &["build"]);

  let ext = if cfg!(target_env = "msvc") {
    "obj"
  } else {
    "o"
  };
  let obj_dir = dir
    .join(".conjure")
    .join("build")
    .join("obj")
    .join("default");
  let a_obj = obj_dir.join(format!("src_a.{ext}"));
  let b_obj = obj_dir.join(format!("src_b.{ext}"));
  assert!(a_obj.is_file() && b_obj.is_file());

  let a_before = fs::metadata(&a_obj).unwrap().modified().unwrap();
  let b_before = fs::metadata(&b_obj).unwrap().modified().unwrap();

  std::thread::sleep(std::time::Duration::from_millis(1100));
  write(&dir.join("src").join("h.h"), "#define VALUE 2\n");
  conjure(&dir, &["build"]);

  assert!(
    fs::metadata(&a_obj).unwrap().modified().unwrap() > a_before,
    "dependent source was not recompiled after a header change"
  );
  assert_eq!(
    fs::metadata(&b_obj).unwrap().modified().unwrap(),
    b_before,
    "unrelated source recompiled after a header change"
  );
}

#[test]
fn library_generates_pkg_config_file() {
  if !have_cc() {
    return;
  }
  let dir = tmp("pc_generation");
  write(
    &dir.join("conjure.kdl"),
    r#"project {
  name greet
  language c
  type library
  link static
  version "1.2.3"
  description "Greeting helpers"
  compile {
    standard c11
    include "include"
  }
}
"#,
  );
  write(
    &dir.join("src").join("greet.c"),
    "int greet(void) { return 42; }\n",
  );
  write(&dir.join("include").join("greet.h"), "int greet(void);\n");

  conjure(&dir, &["build"]);

  let pc = dir
    .join("lib")
    .join("default")
    .join("pkgconfig")
    .join("greet.pc");
  let text = fs::read_to_string(&pc).unwrap();
  assert_eq!(
    text,
    "prefix=${pcfiledir}/../../..\n\
     libdir=${prefix}/lib/default\n\
     Name: greet\n\
     Description: Greeting helpers\n\
     Version: 1.2.3\n\
     Cflags: -I${prefix}/include\n\
     Libs: -L${libdir} -lgreet\n"
  );
}

#[test]
fn pkg_config_false_skips_generation() {
  if !have_cc() {
    return;
  }
  let dir = tmp("pkgconfig_off");
  write(
    &dir.join("conjure.kdl"),
    r#"project {
  name greet
  language c
  type library
  link static
  compile { standard c11 }
  generate_pc #false
}
"#,
  );
  write(
    &dir.join("src").join("greet.c"),
    "int greet(void) { return 42; }\n",
  );

  conjure(&dir, &["build"]);
  assert!(
    !dir
      .join("lib")
      .join("default")
      .join("pkgconfig")
      .join("greet.pc")
      .exists()
  );
}

#[test]
fn explicit_pkg_config_on_binary_warns() {
  if !have_cc() {
    return;
  }
  let dir = tmp("pkgconfig_bin");
  write(
    &dir.join("conjure.kdl"),
    r#"project {
  name app
  language c
  type binary
  link dynamic
  compile { standard c11 }
  generate_pc #true
}
"#,
  );
  write(
    &dir.join("src").join("main.c"),
    "int main(void) { return 0; }\n",
  );

  let out = conjure(&dir, &["build"]);
  assert!(
    combined(&out).contains("skipping .pc generation"),
    "{}",
    combined(&out)
  );
}

#[test]
fn as_forwards_subcommand_help() {
  let dir = tmp("as_help");
  write(
    &dir.join("conjure.kdl"),
    r#"project {
  name app
  language c
  type binary
  link dynamic
  compile { standard c11 }
  profiles {
    release {
      c_flags -O2
    }
  }
}
"#,
  );

  let out = run(&dir, &["as", "release", "build", "--help"]);
  assert!(out.status.success());
  let text = String::from_utf8_lossy(&out.stdout);
  assert!(text.contains("--force"), "{text}");
}

#[test]
fn pkg_config_private_lists_link_deps_only() {
  if !have_cc() {
    return;
  }
  let dir = tmp("pc_private");
  write(
    &dir.join("conjure.kdl"),
    r#"project {
  name greet
  language c
  type library
  link static
  compile { 
    standard c11  
    ld_flags -lfoo -lm -O2
  }
}
"#,
  );
  write(
    &dir.join("src").join("greet.c"),
    "int greet(void) { return 42; }\n",
  );

  conjure(&dir, &["build"]);
  let pc = dir
    .join("lib")
    .join("default")
    .join("pkgconfig")
    .join("greet.pc");
  let text = fs::read_to_string(&pc).unwrap();
  assert!(text.contains("Libs.private: -lfoo -lm"), "{text}");
  assert!(!text.contains("-O2"), "{text}");
}

#[test]
fn pc_prefix_pins_an_install_location() {
  if !have_cc() {
    return;
  }
  let dir = tmp("pc_prefix");
  write(
    &dir.join("conjure.kdl"),
    r#"project {
  name greet
  language c
  type library
  link static
  compile { standard c11 }
  generate_pc {
    prefix "/opt/greet"
  }
}
"#,
  );
  write(
    &dir.join("src").join("greet.c"),
    "int greet(void) { return 42; }\n",
  );

  conjure(&dir, &["build"]);
  let pc = dir
    .join("lib")
    .join("default")
    .join("pkgconfig")
    .join("greet.pc");
  let text = fs::read_to_string(&pc).unwrap();
  assert!(text.contains("prefix=/opt/greet"), "{text}");
  assert!(text.contains("libdir=${prefix}/lib"), "{text}");
}

#[test]
fn pkg_config_requires_private_lists_declared_packages() {
  if !have_cc() || !pkg_config_has("zlib") {
    return;
  }
  let base = tmp("pc_requires");
  write(
    &base.join("dep").join("conjure.kdl"),
    r#"project {
  name dep
  language c
  type library
  link static
  compile { standard c11 }
}
"#,
  );
  write(
    &base.join("dep").join("src").join("dep.c"),
    "int dep(void) { return 1; }\n",
  );
  write(
    &base.join("dep").join("src").join("dep.c"),
    "int dep(void) { return 1; }\n",
  );

  let app = base.join("app");
  write(
    &app.join("conjure.kdl"),
    r#"project {
  name app
  language c
  type library
  link static
  compile { standard c11 }
  dependencies {
    dep {
      local "../dep"
      pkg_config "zlib"
    }
  }
}
"#,
  );
  // Static library: never links, so an unresolved dep() is fine.
  write(
    &app.join("src").join("app.c"),
    "int dep(void);\nint app(void) { return dep(); }\n",
  );

  conjure(&app, &["build"]);
  let pc = app
    .join("lib")
    .join("default")
    .join("pkgconfig")
    .join("app.pc");
  let text = fs::read_to_string(&pc).unwrap();
  assert!(text.contains("Requires.private: zlib"), "{text}");
  assert!(!text.contains("-lz"), "{text}");
}

#[test]
fn pkg_config_metadata_and_flags_have_dedicated_fields() {
  if !have_cc() {
    return;
  }
  let dir = tmp("pc_fields");
  write(
    &dir.join("conjure.kdl"),
    r#"project {
  name greet
  language c
  type library
  link static
  version "1.2.3"
  description "Greeting helpers"
  compile {
    standard c11
    include "include"
  }
  generate_pc {
    url "https://example.invalid/greet"
    cflags "-DHTILS_THREAD_SAFE"
    requires "dep >= 1.0"
    requires_private "zlib" "dep"
    conflicts "olddep < 2"
    libs "-pthread"
    libs_private "-lm"
  }
}
"#,
  );
  write(
    &dir.join("src").join("greet.c"),
    "int greet(void) { return 42; }\n",
  );
  write(&dir.join("include").join("greet.h"), "int greet(void);\n");

  conjure(&dir, &["build"]);

  let pc = dir
    .join("lib")
    .join("default")
    .join("pkgconfig")
    .join("greet.pc");
  let text = fs::read_to_string(&pc).unwrap();
  assert!(
    text.contains("URL: https://example.invalid/greet\n"),
    "{text}"
  );
  assert!(
    text.contains("Cflags: -I${prefix}/include -DHTILS_THREAD_SAFE\n"),
    "{text}"
  );
  assert!(
    text.contains("Libs: -L${libdir} -lgreet -pthread\n"),
    "{text}"
  );
  assert!(text.contains("Requires: dep >= 1.0\n"), "{text}");
  assert!(text.contains("Requires.private: zlib\n"), "{text}");
  assert!(!text.contains("Requires.private: zlib dep"), "{text}");
  assert!(text.contains("Conflicts: olddep < 2\n"), "{text}");
  assert!(text.contains("Libs.private: -lm\n"), "{text}");
}

#[test]
fn pkg_config_cflags_only_emits_cflags() {
  if !have_cc() {
    return;
  }
  let dir = tmp("pc_cflags_only");
  write(
    &dir.join("conjure.kdl"),
    r#"project {
  name greet
  language c
  type library
  link static
  compile { standard c11 }
  generate_pc { cflags "-DHTILS_THREAD_SAFE" }
}
"#,
  );
  write(
    &dir.join("src").join("greet.c"),
    "int greet(void) { return 42; }\n",
  );

  conjure(&dir, &["build"]);

  let pc = dir
    .join("lib")
    .join("default")
    .join("pkgconfig")
    .join("greet.pc");
  let text = fs::read_to_string(&pc).unwrap();
  assert!(text.contains("Cflags: -DHTILS_THREAD_SAFE\n"), "{text}");
}

#[test]
fn pkg_config_false_profile_skips_base_options() {
  if !have_cc() {
    return;
  }
  let dir = tmp("pc_profile_off");
  write(
    &dir.join("conjure.kdl"),
    r#"project {
  name greet
  language c
  type library
  link static
  compile { standard c11 }
  generate_pc {
    cflags "-DBASE"
    url "https://example.invalid/greet"
  }
  profiles {
    prod {
      generate_pc #false
    }
  }
}
"#,
  );
  write(
    &dir.join("src").join("greet.c"),
    "int greet(void) { return 42; }\n",
  );

  conjure(&dir, &["as", "prod", "build"]);
  assert!(
    !dir
      .join("lib")
      .join("prod")
      .join("pkgconfig")
      .join("greet.pc")
      .exists()
  );
}

#[test]
fn pkg_config_mixed_private_inputs_are_retained() {
  if !have_cc() || !pkg_config_has("zlib") {
    return;
  }
  let base = tmp("pc_mixed");
  write(
    &base.join("plain").join("conjure.kdl"),
    r#"project {
  name plain
  language c
  type library
  link dynamic
  compile { standard c11 }
}
"#,
  );
  write(
    &base.join("plain").join("src").join("plain.c"),
    "int plain(void) { return 1; }\n",
  );
  write(
    &base.join("zdep").join("conjure.kdl"),
    r#"project {
  name zdep
  language c
  type library
  link dynamic
  compile { standard c11 }
}
"#,
  );
  write(
    &base.join("zdep").join("src").join("zdep.c"),
    "int zdep(void) { return 2; }\n",
  );

  let app = base.join("app");
  write(
    &app.join("conjure.kdl"),
    r#"project {
  name mixed
  language c
  type library
  link dynamic
  compile {
    standard c11
    ld_flags -lm
  }
  generate_pc { libs_private "-ldl" }
  dependencies {
    plain { local "../plain" }
    zdep {
      local "../zdep"
      pkg_config "zlib"
    }
  }
}
"#,
  );
  write(
    &app.join("src").join("mixed.c"),
    "int plain(void);\nint mixed(void) { return plain(); }\n",
  );

  conjure(&app, &["build"]);
  let pc = app
    .join("lib")
    .join("default")
    .join("pkgconfig")
    .join("mixed.pc");
  let text = fs::read_to_string(&pc).unwrap();
  assert!(text.contains("Requires.private: zlib\n"), "{text}");
  let private = text
    .lines()
    .find(|line| line.starts_with("Libs.private: "))
    .unwrap_or_else(|| panic!("missing Libs.private:\n{text}"));
  assert!(private.starts_with("Libs.private: -lm "), "{text}");
  assert!(private.contains("plain"), "{text}");
  assert!(private.contains("zdep"), "{text}");
  assert!(private.ends_with(" -ldl"), "{text}");
  assert!(!text.contains("-lz"), "{text}");
}

#[test]
fn finds_manifest_in_ancestor() {
  if !have_cc() {
    return;
  }
  let dir = tmp("ancestor");
  write(&dir.join("conjure.kdl"), BIN_MANIFEST);
  write(&dir.join("src").join("main.c"), MAIN_C);
  let sub = dir.join("nested").join("deeper");
  fs::create_dir_all(&sub).unwrap();

  let out = run(&sub, &["build"]);
  assert!(out.status.success(), "{}", combined(&out));
  assert!(dir.join("bin").join("default").join(exe("hello")).is_file());
}

#[test]
fn test_reports_pass_fail_and_failing_output() {
  if !have_cc() {
    return;
  }
  let dir = test_fixture(
    "test_reports",
    r#"    pass { src "src/test/pass.c" }
    fail { src "src/test/fail.c" }"#,
  );
  write(
    &dir.join("src/test/pass.c"),
    "#include \"../core.h\"\n#include <stdio.h>\nint main(void) {\n  printf(\"passing output\\n\");\n  return core() == 42 ? 0 : 1;\n}\n",
  );
  write(
    &dir.join("src/test/fail.c"),
    "#include \"../core.h\"\n#include <stdio.h>\nint main(void) {\n  printf(\"failing output\\n\");\n  return 3;\n}\n",
  );

  let out = run(&dir, &["test"]);
  let stderr = String::from_utf8_lossy(&out.stderr);

  assert!(!out.status.success());
  assert!(
    stderr.contains("test result: FAILED. 1 passed; 1 failed"),
    "{stderr}"
  );
  assert!(stderr.contains("failed: fail"), "{stderr}");
  assert!(stderr.contains("failing output"), "{stderr}");
  assert!(stderr.contains("passing output"), "{stderr}");
  // Phase rows are live-only, so plain mode carries no row lines.
  assert_eq!(row_lines(&stderr, "pass"), 0);
  assert_eq!(row_lines(&stderr, "fail"), 0);
}

#[test]
fn no_run_builds_without_running() {
  if !have_cc() {
    return;
  }
  let dir =
    test_fixture("test_no_run", r#"    unit { src "src/test/unit.c" }"#);
  write(
    &dir.join("src/test/unit.c"),
    "#include \"../core.h\"\n#include <stdio.h>\nint main(void) {\n  printf(\"executed\\n\");\n  return 0;\n}\n",
  );

  let out = conjure(&dir, &["test", "--no-run"]);
  let text = combined(&out);

  assert!(!text.contains("executed"), "{text}");
  assert!(!text.contains("test result:"), "{text}");
  assert!(!text.contains("Running tests"), "{text}");
  assert!(dir.join("bin/unit/default").join(exe("unit")).is_file());
}

#[test]
fn expected_status_and_skip_decide_the_outcome() {
  if !have_cc() {
    return;
  }
  let dir = test_fixture(
    "test_expected",
    r#"    three {
      src "src/test/three.c"
      expected_status 3
    }
    broken { src "src/test/broken.c" }"#,
  );
  write(
    &dir.join("src/test/three.c"),
    "#include \"../core.h\"\nint main(void) { return 3; }\n",
  );
  write(
    &dir.join("src/test/broken.c"),
    "#include \"../core.h\"\nint main(void) { return 1; }\n",
  );

  assert!(!run(&dir, &["test"]).status.success());

  let out = conjure(&dir, &["test", "three", "--skip", "broken"]);
  assert!(
    combined(&out).contains("test result: ok. 1 passed"),
    "{}",
    combined(&out)
  );
}

#[test]
#[cfg(unix)]
fn timeout_kills_a_slow_test() {
  if !have_cc() {
    return;
  }
  let dir = test_fixture(
    "test_timeout",
    r#"    slow {
      src "src/test/slow.c"
      timeout 1
    }"#,
  );
  write(
    &dir.join("src/test/slow.c"),
    "#include \"../core.h\"\n#include <unistd.h>\nint main(void) { sleep(30); return 0; }\n",
  );

  let out = run(&dir, &["test"]);
  let stderr = String::from_utf8_lossy(&out.stderr);

  assert!(!out.status.success());
  assert!(stderr.contains("timed out"), "{stderr}");
}

#[test]
#[cfg(unix)]
fn runner_argv_gets_the_binary_then_the_args() {
  if !have_cc() {
    return;
  }

  let dir = test_fixture(
    "test_runner",
    r#"    unit {
      src "src/test/unit.c"
      runner "sh" "run.sh"
      args "--fast"
    }"#,
  );

  write(
    &dir.join("src/test/unit.c"),
    "int main(void) { return 1; }\n",
  );

  // The runner never mentions {bin}, so the binary must be appended after it.
  write(&dir.join("run.sh"), "printf '%s\\n' \"$@\" > args.txt\n");
  conjure(&dir, &["test"]);

  let args = std::fs::read_to_string(dir.join("args.txt")).unwrap();
  let args: Vec<&str> = args.lines().collect();
  // `$@` excludes `$0`, so `run.sh` itself is not in the list.
  assert_eq!(args.len(), 2, "{args:?}");
  assert!(
    args[0].ends_with(&format!("bin/unit/default/{}", exe("unit"))),
    "{args:?}"
  );
  assert_eq!(args[1], "--fast");
}

#[test]
#[cfg(unix)]
fn a_crashing_test_is_reported_as_a_signal() {
  if !have_cc() {
    return;
  }
  let dir = test_fixture(
    "test_signal",
    r#"    crash {
      src "src/test/crash.c"
    }"#,
  );
  write(
    &dir.join("src/test/crash.c"),
    "#include <signal.h>\nint main(void) {\n  raise(SIGSEGV);\n  return 0;\n}\n",
  );

  let out = run(&dir, &["test"]);
  let stderr = String::from_utf8_lossy(&out.stderr);

  assert!(!out.status.success());
  assert!(stderr.contains("killed by signal 11"), "{stderr}");
  assert!(
    stderr.contains("test result: FAILED. 0 passed; 1 failed"),
    "{stderr}"
  );
}

#[test]
#[cfg(target_os = "linux")]
fn target_scopes_artifacts_and_driver_flags() {
  if !have_clang() {
    return;
  }

  let dir = tmp("cross_scope");
  write(
    &dir.join("conjure.kdl"),
    &r#"project {
  name core
  language c
  type library
  link dynamic
  compile {
    standard c11
    cc clang
    target "x86_64-unknown-linux-gnu"
  }
}
"#
    .replace("x86_64-unknown-linux-gnu", gnu_triple()),
  );
  write(&dir.join("src/core.c"), "int core(void) { return 42; }\n");

  conjure(&dir, &["build"]);

  let lib = dir.join(format!("lib/default/{}", gnu_triple()));
  assert!(
    lib.join(shared("core")).is_file(),
    "artifact is target scoped"
  );
  assert!(
    !dir.join("lib/default").join(shared("core")).exists(),
    "no unscoped artifact"
  );
  assert!(
    dir
      .join(format!(
        ".conjure/build/obj/default/{}/src_core.o",
        gnu_triple()
      ))
      .is_file(),
    "objects are target scoped"
  );
  assert!(
    dir
      .join(format!(".conjure/build/{}/state.kdl", gnu_triple()))
      .is_file(),
    "state is target scoped"
  );

  conjure(&dir, &["compile-commands"]);
  let commands = fs::read_to_string(dir.join("compile_commands.json")).unwrap();
  assert!(commands.contains(&format!("--target={}", gnu_triple())));
}

#[test]
#[cfg(target_os = "linux")]
fn two_targets_keep_separate_artifacts() {
  if !have_clang() {
    return;
  }

  let dir = tmp("cross_two_targets");
  write(
    &dir.join("conjure.kdl"),
    &r#"project {
  name core
  language c
  type library
  link dynamic
  compile {
    standard c11
    cc clang
    target "x86_64-unknown-linux-gnu"
  }
  profiles {
    alt {
      target "x86_64-pc-linux-gnu"
    }
  }
}
"#
    .replace("x86_64-unknown-linux-gnu", gnu_triple())
    .replace("x86_64-pc-linux-gnu", gnu_triple_alt()),
  );
  write(&dir.join("src/core.c"), "int core(void) { return 42; }\n");

  conjure(&dir, &["build"]);
  conjure(&dir, &["as", "alt", "build"]);

  for (profile, target) in
    [("default", gnu_triple()), ("alt", gnu_triple_alt())]
  {
    let lib = dir.join(format!("lib/{profile}/{target}"));
    assert!(lib.join(shared("core")).is_file(), "{profile} artifact");
    assert!(
      dir
        .join(format!(".conjure/build/{target}/state.kdl"))
        .is_file(),
      "{profile} state"
    );
  }
}

#[test]
#[cfg(target_os = "linux")]
fn a_cross_test_needs_a_runner_or_no_run() {
  if !have_clang() {
    return;
  }

  let dir = tmp("cross_test_guard");
  write(
    &dir.join("conjure.kdl"),
    &r#"project {
  name core
  language c
  type library
  link dynamic
  compile {
    standard c11
    cc clang
    target "x86_64-unknown-linux-gnu"
  }
  tests {
    unit {
      src "src/test/unit.c"
    }
  }
}
"#
    .replace("x86_64-unknown-linux-gnu", gnu_triple()),
  );
  write(&dir.join("src/core.c"), "int core(void) { return 42; }\n");
  write(
    &dir.join("src/test/unit.c"),
    "int main(void) { return 0; }\n",
  );

  let out = run(&dir, &["test"]);
  assert!(
    !out.status.success(),
    "a cross test must not run on the host"
  );
  let text = combined(&out);
  assert!(text.contains("cannot run on the host"), "{text}");
  assert!(text.contains("--no-run"), "{text}");

  conjure(&dir, &["test", "--no-run"]);
}

#[test]
fn target_needs_an_explicit_cc() {
  let dir = tmp("cross_needs_cc");
  write(
    &dir.join("conjure.kdl"),
    r#"project {
  name core
  language c
  type library
  compile {
    target "aarch64-linux-gnu"
  }
}
"#,
  );
  write(&dir.join("src/core.c"), "int core(void) { return 42; }\n");

  let out = run(&dir, &["build"]);
  assert!(!out.status.success());
  assert!(combined(&out).contains("needs an explicit `cc`"));
}

#[test]
fn cc_target_must_agree_with_the_manifest() {
  let dir = tmp("cross_cc_mismatch");
  write(
    &dir.join("conjure.kdl"),
    r#"project {
  name core
  language c
  type library
  compile {
    cc "clang --target=aarch64-linux-gnu"
    target "x86_64-unknown-linux-gnu"
  }
}
"#,
  );
  write(&dir.join("src/core.c"), "int core(void) { return 42; }\n");

  let out = run(&dir, &["build"]);
  assert!(!out.status.success());
  assert!(combined(&out).contains("but `compile.target` is"));
}

#[test]
fn tests_src_discovers_one_test_per_file() {
  if !have_cc() {
    return;
  }

  let dir = tmp("discover_tests");
  write(
    &dir.join("conjure.kdl"),
    r#"project {
  name core
  language c
  type library
  link dynamic
  compile {
    standard c11
  }
  tests {
    tests_src "src/tests"
  }
}
"#,
  );
  write(&dir.join("src/core.c"), exported_core());
  write(
    &dir.join("src/tests/alpha.c"),
    "#include <stdio.h>\nint main(void) { puts(\"alpha ran\"); return 0; }\n",
  );
  write(
    &dir.join("src/tests/beta.c"),
    "#include <stdio.h>\nint main(void) { puts(\"beta ran\"); return 0; }\n",
  );

  let out = conjure(&dir, &["test"]);
  let text = combined(&out);
  assert!(text.contains("test result: ok. 2 passed"), "{text}");

  let stderr = String::from_utf8_lossy(&out.stderr);
  // Phase rows are live-only, so plain mode carries no row lines.
  assert_eq!(row_lines(&stderr, "alpha"), 0);
  assert_eq!(row_lines(&stderr, "beta"), 0);
}

#[test]
fn tests_util_is_compiled_into_every_test() {
  if !have_cc() {
    return;
  }

  let dir = tmp("tests_util");
  write(
    &dir.join("conjure.kdl"),
    r#"project {
  name core
  language c
  type library
  link dynamic
  compile {
    standard c11
  }
  tests {
    tests_src "src/tests"
    tests_util "src/test_utils"
  }
}
"#,
  );
  write(&dir.join("src/core.c"), exported_core());
  write(
    &dir.join("src/test_utils/helper.c"),
    "int helper(void) { return 42; }\n",
  );
  // No header and no include path: linking only succeeds if the util object is
  // part of each test binary.
  for name in ["alpha", "beta"] {
    write(
      &dir.join(format!("src/tests/{name}.c")),
      "int helper(void);\nint main(void) { return helper() == 42 ? 0 : 1; }\n",
    );
  }

  let out = conjure(&dir, &["test"]);
  assert!(
    combined(&out).contains("test result: ok. 2 passed"),
    "{}",
    combined(&out)
  );
}

#[test]
fn profile_tests_src_is_discovered() {
  if !have_cc() {
    return;
  }

  let dir = tmp("profile_tests_src");
  write(
    &dir.join("conjure.kdl"),
    r#"project {
  name core
  language c
  type library
  link dynamic
  compile {
    standard c11
  }
  profiles {
    dev {
      tests {
        tests_src "src/tests"
      }
    }
  }
}
"#,
  );
  write(&dir.join("src/core.c"), exported_core());
  write(
    &dir.join("src/tests/alpha.c"),
    "int main(void) { return 0; }\n",
  );

  let out = conjure(&dir, &["test", "-p", "dev"]);
  assert!(
    combined(&out).contains("test result: ok. 1 passed"),
    "{}",
    combined(&out)
  );
  assert!(
    dir
      .join("bin")
      .join("alpha")
      .join("dev")
      .join(exe("alpha"))
      .is_file()
  );
}

#[test]
fn explicit_test_entries_beat_discovery() {
  if !have_cc() {
    return;
  }

  let dir = tmp("tests_override");
  write(
    &dir.join("conjure.kdl"),
    r#"project {
  name core
  language c
  type library
  link dynamic
  compile {
    standard c11
  }
  tests {
    tests_src "src/tests"
    alpha {
      src "src/alt/other.c"
      expected_status 5
    }
  }
}
"#,
  );
  write(&dir.join("src/core.c"), exported_core());
  write(
    &dir.join("src/tests/beta.c"),
    "int main(void) { return 0; }\n",
  );
  // `alpha` keeps its explicit source; a discovered `src/tests/alpha.c`
  // returning 0 would fail the expected status of 5.
  write(
    &dir.join("src/tests/alpha.c"),
    "int main(void) { return 0; }\n",
  );
  write(
    &dir.join("src/alt/other.c"),
    "int main(void) { return 5; }\n",
  );

  let out = conjure(&dir, &["test"]);
  assert!(
    combined(&out).contains("test result: ok. 2 passed"),
    "{}",
    combined(&out)
  );
}

#[test]
fn tests_src_discovers_directories_as_tests() {
  if !have_cc() {
    return;
  }

  let dir = tmp("tests_dirs");
  write(
    &dir.join("conjure.kdl"),
    r#"project {
  name core
  language c
  type library
  link dynamic
  compile {
    standard c11
  }
  tests {
    tests_src "src/tests"
  }
}
"#,
  );
  write(&dir.join("src/core.c"), exported_core());
  // Each directory is one test, and `part.c` is not a test of its own.
  for name in ["01", "02"] {
    write(
      &dir.join(format!("src/tests/{name}/part.c")),
      "int part(void) { return 42; }\n",
    );
    write(
      &dir.join(format!("src/tests/{name}/main.c")),
      "int part(void);\nint main(void) { return part() == 42 ? 0 : 1; }\n",
    );
  }

  let out = conjure(&dir, &["test"]);
  assert!(
    combined(&out).contains("test result: ok. 2 passed"),
    "{}",
    combined(&out)
  );
}

#[test]
fn tests_ignore_skips_discovered_paths() {
  if !have_cc() {
    return;
  }

  let dir = tmp("tests_ignore");
  write(
    &dir.join("conjure.kdl"),
    r#"project {
  name core
  language c
  type library
  link dynamic
  compile {
    standard c11
  }
  tests {
    tests_src "src/tests"
    tests_ignore "src/tests/failing.c" "src/tests/support"
  }
}
"#,
  );
  write(&dir.join("src/core.c"), exported_core());
  write(
    &dir.join("src/tests/keep.c"),
    "int main(void) { return 0; }\n",
  );
  // Discovered, either of these would fail the run.
  write(
    &dir.join("src/tests/failing.c"),
    "int main(void) { return 1; }\n",
  );
  write(
    &dir.join("src/tests/support/main.c"),
    "int main(void) { return 1; }\n",
  );

  let out = conjure(&dir, &["test"]);
  assert!(
    combined(&out).contains("test result: ok. 1 passed"),
    "{}",
    combined(&out)
  );
}

#[test]
fn binary_project_tests_need_no_library() {
  if !have_cc() {
    return;
  }

  let dir = tmp("tests_binary");
  write(
    &dir.join("conjure.kdl"),
    r#"project {
  name app
  language c
  type binary
  compile {
    standard c11
  }
  tests {
    tests_src "src/tests"
  }
}
"#,
  );
  write(&dir.join("src/main.c"), "int main(void) { return 0; }\n");
  write(
    &dir.join("src/tests/one.c"),
    "int main(void) { return 0; }\n",
  );

  let out = conjure(&dir, &["test"]);
  assert!(
    combined(&out).contains("test result: ok. 1 passed"),
    "{}",
    combined(&out)
  );
}

#[test]
fn profiles_lists_inheritance_and_overviews_effective_profile() {
  let dir = tmp("profiles_show");
  write(
    &dir.join("conjure.kdl"),
    r#"project {
  name core
  language c
  type library
  link dynamic
  compile {
    standard c11
    c_flags -DBASE
  }
  tests {
    tests_src "src/tests"
  }
  profiles {
    release {
      c_flags "-O2"
    }
    debug {
      extends "release"
      c_flags -g
    }
  }
}
"#,
  );
  write(
    &dir.join("src/tests/unit.c"),
    "int main(void) { return 0; }\n",
  );

  let out = conjure(&dir, &["profiles"]);
  let text = String::from_utf8_lossy(&out.stdout);
  assert!(text.contains("debug  extends release"), "{text}");
  assert!(text.lines().any(|line| line == "release"), "{text}");

  let out = conjure(&dir, &["profiles", "debug"]);
  let text = String::from_utf8_lossy(&out.stdout);
  assert!(text.contains("profile: debug"), "{text}");
  assert!(text.contains("inherits: release"), "{text}");
  assert!(
    text.contains("project: core (c, library, dynamic)"),
    "{text}"
  );
  assert!(text.contains("c_flags: -DBASE -O2 -g"), "{text}");
  assert!(text.contains("tests: unit"), "{text}");

  for args in [
    vec!["profiles", "relase"],
    vec!["build", "-p", "relase"],
    vec!["test", "-p", "relase"],
    vec!["compile-commands", "-p", "relase"],
    vec!["as", "relase", "build"],
  ] {
    let out = run(&dir, &args);
    assert!(!out.status.success(), "{args:?} should fail");
    let text = combined(&out);
    assert!(text.contains("did you mean `release`?"), "{args:?}: {text}");
  }
}

#[test]
fn tests_lists_effective_tests_and_works_through_as() {
  let dir = tmp("tests_show");
  write(
    &dir.join("conjure.kdl"),
    r#"project {
  name core
  language c
  type library
  link dynamic
  compile {
    standard c11
  }
 tests {
    alpha {
      src "tests/alpha.c"
    }
  }
  profiles {
    dev {
      tests {
        tests_src "src/dev_tests"
      }
    }
  }
}
"#,
  );
  write(
    &dir.join("src/dev_tests/dev.c"),
    "int main(void) { return 0; }\n",
  );
  write(&dir.join("tests/alpha.c"), "int main(void) { return 0; }\n");

  let out = conjure(&dir, &["tests"]);
  let text = String::from_utf8_lossy(&out.stdout);
  assert!(text.lines().any(|line| line == "tests:"), "{text}");
  assert!(text.contains("  alpha:"), "{text}");
  assert!(text.contains("tests/alpha.c"), "{text}");
  assert!(!text.contains("  dev:"), "{text}");

  let out = conjure(&dir, &["tests", "-p", "dev"]);
  let text = String::from_utf8_lossy(&out.stdout);
  assert!(text.contains("tests (profile dev):"), "{text}");
  assert!(text.contains("tests_src: src/dev_tests"), "{text}");
  assert!(text.contains("  dev:"), "{text}");
  assert!(text.contains("  alpha:"), "{text}");
  assert!(!text.contains("  base:"), "{text}");

  let as_out = conjure(&dir, &["as", "dev", "tests"]);
  let as_text = String::from_utf8_lossy(&as_out.stdout);
  assert_eq!(as_text, text);
}

#[test]
fn compile_commands_include_pkg_config_and_profile_tests() {
  if !have_cc() || !have_pkg_config() {
    return;
  }

  let dir = tmp("ccjson_pkg_profile_tests");
  write(
    &dir.join("conjure.kdl"),
    r#"project {
  name core
  language c
  type library
  link dynamic
  compile {
    standard c11
    pkg_config hamtest
  }
  profiles {
    debug {
      tests {
        tests_src "src/tests"
      }
    }
  }
}
"#,
  );
  write(&dir.join("src/core.c"), "int core(void) { return 42; }\n");
  write(
    &dir.join("src/tests/unit.c"),
    "int main(void) { return 0; }\n",
  );

  // A fake package keeps the test independent of host include paths.
  let pc = dir.join("pcfiles");
  write(
    &pc.join("hamtest.pc"),
    "Name: hamtest\nDescription: test\nVersion: 1.0\nCflags: -DHAMTEST_PC=1\n",
  );

  let out = Command::new(CONJURE)
    .current_dir(&dir)
    .args(["compile-commands", "-p", "debug"])
    .env("PKG_CONFIG_PATH", &pc)
    .env("PKG_CONFIG_PATH_FOR_TARGET", &pc)
    .output()
    .unwrap();
  assert!(
    out.status.success(),
    "compile-commands failed\n--- stdout ---\n{}\n--- stderr ---\n{}",
    String::from_utf8_lossy(&out.stdout),
    String::from_utf8_lossy(&out.stderr),
  );

  let text = fs::read_to_string(dir.join("compile_commands.json")).unwrap();
  let entries: Vec<serde_json::Value> = serde_json::from_str(&text).unwrap();
  assert_eq!(entries.len(), 2, "{text}");

  let files: Vec<String> = entries
    .iter()
    .map(|e| e["file"].as_str().unwrap().to_string())
    .collect();
  assert!(files.iter().any(|f| f.ends_with("core.c")), "{files:?}");
  assert!(files.iter().any(|f| f.ends_with("unit.c")), "{files:?}");
  for entry in &entries {
    let args: Vec<&str> = entry["arguments"]
      .as_array()
      .unwrap()
      .iter()
      .map(|a| a.as_str().unwrap())
      .collect();
    assert!(
      args.contains(&"-DHAMTEST_PC=1"),
      "missing pkg-config cflag in {entry}"
    );
  }
}
