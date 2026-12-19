//! Staging a local dependency for a cross build.
//!
//! A local dep is built in place by default, which makes two targets share one
//! build tree and link each other's objects. A cross build copies the sources
//! into the target's cache scope instead, stripped of build output and VCS
//! state. The same predicates decide what a fingerprint may hash, so
//! [`is_generated`] is re-exported through [`super`] for the fingerprint code.

/***********************************************************************/

use super::build::dep_build_system;
use super::{cache_home, dep_dir, scope_dir};
use crate::conjure::proj_parse::{BuildSystem, Dependency, Project};
use miette::{IntoDiagnostic, Result};
use std::{
  fs,
  path::{Path, PathBuf},
};

/***********************************************************************/

pub(super) fn is_ignored_dir(dir: &Path) -> bool {
  dir
    .file_name()
    .and_then(|n| n.to_str())
    .is_some_and(|n| matches!(n, ".git" | ".hg" | ".svn" | ".conjure"))
}

fn is_build_dir(dir: &Path) -> bool {
  is_ignored_dir(dir)
    || dir
      .file_name()
      .and_then(|n| n.to_str())
      .is_some_and(|n| matches!(n, "build" | "obj" | "target"))
}

/// A copied object, archive, or shared library would let a stale host artefact
/// satisfy a cross build, so only sources travel.
fn is_build_artifact(path: &Path) -> bool {
  let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
  matches!(
    path.extension().and_then(|e| e.to_str()).unwrap_or(""),
    "o" | "obj" | "a" | "lib" | "so" | "dylib" | "dll" | "d" | "pdb"
  ) || name.contains(".so.")
}

/// Copy a dep's sources, leaving build trees and artefacts behind.
fn copy_sources(from: &Path, to: &Path) -> Result<()> {
  for entry in fs::read_dir(from).into_diagnostic()? {
    let entry = entry.into_diagnostic()?;
    let path = entry.path();
    let dest = to.join(entry.file_name());
    if path.is_dir() {
      if is_build_dir(&path) {
        continue;
      }

      fs::create_dir_all(&dest).into_diagnostic()?;
      copy_sources(&path, &dest)?;
    } else if !is_build_artifact(&path) {
      // shortcut: symlinked sources are copied by value; a symlink cycle would
      // recurse forever. Upgrade if a dep ever ships one.
      fs::copy(&path, &dest).into_diagnostic()?;
    }
  }

  Ok(())
}

/// Materialise a local dep's staged copy, refreshed when its fingerprint
/// changes. Returns the source dir when staging does not apply.
pub(super) fn stage_local_dep(
  source: &Path,
  dest: &Path,
  stage: bool,
  key: &str,
) -> Result<PathBuf> {
  if !stage {
    return Ok(source.to_path_buf());
  }

  let marker = dest.join(".conjure").join("source-key");
  if fs::read_to_string(&marker).ok().as_deref() == Some(key) {
    return Ok(dest.to_path_buf());
  }

  if dest.exists() {
    fs::remove_dir_all(dest).into_diagnostic()?;
  }

  fs::create_dir_all(dest).into_diagnostic()?;
  copy_sources(source, dest)?;

  fs::create_dir_all(dest.join(".conjure")).into_diagnostic()?;
  fs::write(&marker, key).into_diagnostic()?;
  Ok(dest.to_path_buf())
}

/// Where a dep is built: its source dir, or the staged copy once it exists.
/// Before the first build the copy is absent, and source-dir headers are the
/// same headers the copy will get.
pub(super) fn dep_build_dir(
  name: &str,
  dep: &Dependency,
  dir: &Path,
  root: &Path,
  scope: &str,
  project: &Project,
) -> PathBuf {
  let source = dep_dir(name, dep, dir, root, scope);
  let staged = scope_dir(&cache_home(root), scope).join(name);
  if stages_local(project, dep, &source) && staged.exists() {
    staged
  } else {
    source
  }
}

/// A local dep is built in place, so a cross build stages a copy under the
/// target scope: two targets must not share one build tree, or the second one
/// links the first one's objects. Conjure deps are exempt because their state,
/// objects and artifacts are already target-scoped.
pub(super) fn stages_local(
  project: &Project,
  dep: &Dependency,
  source: &Path,
) -> bool {
  project.compile.as_ref().is_some_and(|c| c.target.is_some())
    && dep.local.is_some()
    && !matches!(dep_build_system(dep, source), BuildSystem::Conjure(_))
}

/// Whether `path` is build output: an artefact by extension, or anything under
/// a build or VCS directory. Used to hash a dependency's inputs only.
pub fn is_generated(root: &Path, path: &Path) -> bool {
  let rel = path.strip_prefix(root).unwrap_or(path);
  is_build_artifact(rel)
    || rel
      .parent()
      .is_some_and(|parent| parent.ancestors().any(is_build_dir))
}
