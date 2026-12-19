//! Small `Diagnostic` error types for I/O failures. They name the path and carry
//! a hint while keeping the io error as `#[source]`, so miette renders the
//! `╰─▶` cause chain and the `help` line together (an ad-hoc `miette!` can only
//! do one or the other).
//!
//! kdl hides the location of a parse error in `related` diagnostics, which
//! miette does not print, so [`parse_kdl`]/[`deserialize_kdl`] lift it into a
//! report of their own.

use kdl::{KdlDiagnostic, KdlDocument};
use miette::{Diagnostic, LabeledSpan, Report, Result};
use serde::de::DeserializeOwned;
use std::path::PathBuf;

/// `read_dir` failed - usually a mistyped `src`/`include` root.
#[derive(Debug, thiserror::Error, Diagnostic)]
#[error("Failed to read `{}`", .path.display())]
#[diagnostic(help("Did you mistype the directory?"))]
pub struct ReadDir {
  pub path: PathBuf,
  #[source]
  pub source: std::io::Error,
}

/// `fs::read`/`fs::metadata` failed on a known file.
#[derive(Debug, thiserror::Error, Diagnostic)]
#[error("Failed to read `{}`", .path.display())]
#[diagnostic(help("Likely a permissions issue"))]
pub struct ReadPath {
  pub path: PathBuf,
  #[source]
  pub source: std::io::Error,
}

#[derive(Debug, thiserror::Error, Diagnostic)]
#[error("Failed to write `{}`", .path.display())]
#[diagnostic(help("Likely a permissions issue"))]
pub struct WritePath {
  pub path: PathBuf,
  #[source]
  pub source: std::io::Error,
}

/// Parse a KDL document, keeping the location kdl reports.
///
/// `KdlError`'s own message is only "Failed to parse KDL document"; the span and
/// label sit in its `related` diagnostics, so take the first one explicitly.
pub fn parse_kdl(text: &str, what: &str) -> Result<KdlDocument> {
  text
    .parse::<KdlDocument>()
    .map_err(|e| match e.diagnostics.first() {
      Some(d) => located(what, text, d),
      None => Report::new(e),
    })
}

/// [`kdl::de::from_str`] with the same located error; a deserialization error
/// exposes its diagnostic through `diagnostic()`, whether it came from a syntax
/// error or from serde.
pub fn deserialize_kdl<T: DeserializeOwned>(
  text: &str,
  what: &str,
) -> Result<T> {
  kdl::de::from_str(text).map_err(|e| match e.diagnostic() {
    Some(d) => located(what, text, &d),
    None => Report::new(e),
  })
}

fn located(what: &str, text: &str, d: &KdlDiagnostic) -> Report {
  let message = d.message.clone().unwrap_or_else(|| "invalid syntax".into());
  let label = d.label.clone().unwrap_or_else(|| "here".into());
  let labels = vec![LabeledSpan::new_with_span(Some(label), d.span)];
  let report = match &d.help {
    Some(help) => miette::miette!(
      labels = labels,
      help = help.clone(),
      "Failed to parse {what}: {message}"
    ),

    None => {
      miette::miette!(labels = labels, "Failed to parse {what}: {message}")
    }
  };

  report.with_source_code(text.to_string())
}

#[cfg(test)]
mod tests {
  use super::*;

  #[derive(serde::Deserialize, Debug)]
  struct Doc {
    #[allow(dead_code)]
    name: String,
  }

  #[test]
  fn kdl_errors_name_the_input_and_keep_the_message() {
    let e =
      parse_kdl("project {\n  c_flags a ==\n}\n", "conjure.kdl").unwrap_err();
    assert!(
      e.to_string().starts_with("Failed to parse conjure.kdl: "),
      "{e}"
    );

    let e = deserialize_kdl::<Doc>("a ==", "conjure.lock").unwrap_err();
    assert!(
      e.to_string().starts_with("Failed to parse conjure.lock: "),
      "{e}"
    );
  }
}
