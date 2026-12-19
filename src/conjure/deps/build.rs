//! Running a dependency's own build system.
//!
//! `build:` picks the system explicitly; otherwise a dep-root `conjure.kdl`
//! means conjure builds it in-process, and make is the fallback. Every command
//! inherits the parent's target defaults ([`target_env`]) with the dep's own
//! `env` and `args` layered on top.

/***********************************************************************/

use super::find_lib;
use crate::conjure::{
  proj_parse::{BuildSystem, Compile, Dependency, Flags, Language},
  toolchain,
  ui::{StepStatus, Ui},
};
use miette::Result;
use std::{
  ffi::OsString,
  path::{Path, PathBuf},
};

/***********************************************************************/

/// How to build a dep: an explicit `build:` wins; otherwise a dep-root
/// `conjure.kdl` means build it with conjure, else the make default.
pub(super) fn dep_build_system(
  dep: &Dependency,
  dep_dir: &Path,
) -> BuildSystem {
  match &dep.build {
    Some(b) => b.clone(),
    None if dep_dir.join("conjure.kdl").is_file() => BuildSystem::Conjure(None),
    None => BuildSystem::Make(None),
  }
}

/// Environment an external dependency build inherits so it follows the
/// parent's compiler and target instead of the host defaults.
///
/// Empty when no `target` is set: a host build must keep its old command
/// lines, and a dep's own `env` is layered over this afterwards.
pub(super) fn target_env(
  compile: &Compile,
  language: &Language,
) -> Result<Vec<(OsString, OsString)>> {
  if compile.target.is_none() {
    return Ok(Vec::new());
  }

  // Resolved, so `--target=`/`--sysroot=` are already part of the compiler
  // command the dep will invoke.
  let tc = toolchain::resolve(compile, language)?;
  let mut env: Vec<(OsString, OsString)> =
    vec![(("CC").into(), tc.cc.join(" ").into())];

  let (compiler, cflags) = match language {
    Language::Cpp => ("CXX", "CXXFLAGS"),
    _ => ("CC", "CFLAGS"),
  };

  env[0].0 = compiler.into();
  if let Some(flags) = compile.c_flags.as_ref().map(Flags::list) {
    env.push((cflags.into(), flags.join(" ").into()));
  }

  if let Some(flags) = compile.ld_flags.as_ref().map(Flags::list) {
    env.push(("LDFLAGS".into(), flags.join(" ").into()));
  }

  // A prefixed GNU compiler ships matching binutils under the same prefix;
  // clang cross builds keep the default `ar` unless the dep overrides it.
  let tool = tc.cc.first().map(String::as_str).unwrap_or_default();
  if let Some(prefix) = ["gcc", "g++"]
    .iter()
    .find_map(|suffix| tool.strip_suffix(suffix))
    .filter(|prefix| !prefix.is_empty())
  {
    env.push(("AR".into(), format!("{prefix}ar").into()));
    env.push(("RANLIB".into(), format!("{prefix}ranlib").into()));
  }

  if let Some(sysroot) = compile.sysroot.as_deref() {
    env.push(("PKG_CONFIG_SYSROOT_DIR".into(), sysroot.into()));
    // Without this a cross build silently picks up host `.pc` files.
    let dirs = [
      Path::new(sysroot).join("usr/lib/pkgconfig"),
      Path::new(sysroot).join("usr/share/pkgconfig"),
    ];

    if let Ok(libdir) = std::env::join_paths(dirs) {
      env.push(("PKG_CONFIG_LIBDIR".into(), libdir));
    }
  }

  Ok(env)
}

/// What one build system runs in `dir`, and the target its header names.
///
/// Data only: the header, the dep's extra `args`, and its `env` are applied by
/// [`build_dep`], so adding a build system means adding one arm here.
struct Recipe {
  /// Named target (`make check`), if the system has one.
  target: Option<String>,
  commands: Vec<(PathBuf, Vec<String>)>,
}

/// The commands `system` runs in `dir` with `threads` jobs.
fn recipe(system: &BuildSystem, dir: &Path, threads: usize) -> Result<Recipe> {
  let jobs = format!("-j{threads}");
  let (target, commands) = match system {
    BuildSystem::Make(t) => {
      let mut args = vec!["make".to_string(), jobs];
      args.extend(t.iter().cloned());
      (t.clone(), vec![(dir.to_path_buf(), args)])
    }

    BuildSystem::CMake(t) => {
      let mut args = vec![
        "cmake".to_string(),
        "--build".to_string(),
        ".".to_string(),
        "--parallel".to_string(),
        threads.to_string(),
      ];

      if let Some(t) = t {
        args.push("--target".to_string());
        args.push(t.clone());
      }

      (
        t.clone(),
        vec![
          (
            dir.to_path_buf(),
            vec![
              "cmake".to_string(),
              "-S".to_string(),
              ".".to_string(),
              "-B".to_string(),
              "build".to_string(),
            ],
          ),
          (dir.join("build"), args),
        ],
      )
    }

    BuildSystem::Autotools(t) => {
      let mut args = vec!["make".to_string(), jobs];
      args.extend(t.iter().cloned());
      (
        t.clone(),
        vec![
          (dir.to_path_buf(), vec!["./configure".to_string()]),
          (dir.to_path_buf(), args),
        ],
      )
    }

    BuildSystem::Meson(t) => {
      let mut args = vec![
        "meson".to_string(),
        "compile".to_string(),
        "-j".to_string(),
        threads.to_string(),
      ];

      args.extend(t.iter().cloned());
      (
        t.clone(),
        vec![
          (
            dir.to_path_buf(),
            vec![
              "meson".to_string(),
              "setup".to_string(),
              "build".to_string(),
              ".".to_string(),
            ],
          ),
          (dir.join("build"), args),
        ],
      )
    }

    BuildSystem::Ninja(t) => {
      let mut args = vec!["ninja".to_string(), jobs];
      args.extend(t.iter().cloned());
      (t.clone(), vec![(dir.to_path_buf(), args)])
    }

    BuildSystem::Xmake(t) => {
      let mut args = vec!["xmake".to_string(), jobs];
      args.extend(t.iter().cloned());
      (t.clone(), vec![(dir.to_path_buf(), args)])
    }

    BuildSystem::Just(t) => {
      let args = vec!["just".to_string(), t.clone()];
      (Some(t.clone()), vec![(dir.to_path_buf(), args)])
    }

    BuildSystem::Custom(cmd) => (
      None,
      vec![(
        dir.to_path_buf(),
        vec!["sh".to_string(), "-c".to_string(), cmd.clone()],
      )],
    ),

    BuildSystem::Conjure(_) => {
      return Err(miette::miette!(
        help = "This is a bug: conjure deps are dispatched before `build_dep`",
        "Conjure dependency reached the external build path in `{}`",
        dir.display()
      ));
    }
  };

  Ok(Recipe { target, commands })
}

/// Run an external build system for a dep, then return its produced library.
///
/// `env` carries the parent's target defaults; `dep.env` and `dep.args` are
/// applied on top for every command this build runs.
pub(super) fn build_dep(
  ui: &Ui,
  dir: &Path,
  dep: &Dependency,
  threads: usize,
  want_static: bool,
  env: &[(OsString, OsString)],
) -> Result<PathBuf> {
  let system = dep_build_system(dep, dir);

  // cmake takes CC and CFLAGS from the environment, but a toolchain file is
  // the only way to describe a sysroot and linker to it.
  if matches!(system, BuildSystem::CMake(_)) {
    let has_toolchain = dep
      .args
      .as_ref()
      .map(Flags::list)
      .unwrap_or_default()
      .iter()
      .any(|arg| arg.contains("CMAKE_TOOLCHAIN_FILE"))
      || dep
        .env
        .as_ref()
        .is_some_and(|env| env.contains_key("CMAKE_TOOLCHAIN_FILE"));

    if !env.is_empty() && !has_toolchain {
      ui.println(
        Some(&StepStatus::Info),
        format!(
          "{}: cross-building cmake without CMAKE_TOOLCHAIN_FILE",
          dir.display()
        ),
      )?;
    }
  }

  let mut recipe = recipe(&system, dir, threads)?;
  let header = match &system {
    BuildSystem::Just(t) => {
      format!("Building {t} [{system}] [{}]", dir.display())
    }

    BuildSystem::Custom(_) => format!("Building {} [{system}]", dir.display()),
    _ => match &recipe.target {
      Some(t) => format!(
        "Building {t} [{system}] [{}] using {threads} threads",
        dir.display()
      ),

      None => format!(
        "Building {} [{system}] using {threads} threads",
        dir.display()
      ),
    },
  };

  // Every command the build system runs gets the dep's extra arguments, and
  // its own env wins over the target defaults.
  let extra = dep.args.as_ref().map(Flags::list).unwrap_or_default();
  for (_, args) in &mut recipe.commands {
    args.extend(extra.iter().cloned());
  }

  let mut env = env.to_vec();
  env.extend(
    dep
      .env
      .iter()
      .flatten()
      .map(|(k, v)| (k.as_str().into(), v.as_str().into())),
  );

  let refs: Vec<(&Path, &[String])> = recipe
    .commands
    .iter()
    .map(|(d, a)| (d.as_path(), a.as_slice()))
    .collect();

  ui.run_dep(header, &refs, &env)?;
  find_lib(dir, want_static)
}
