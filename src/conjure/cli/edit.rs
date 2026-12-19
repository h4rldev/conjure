//! Writing `conjure.kdl`: the scaffold behind `new`/`init` and the in-place
//! edits behind `add`/`rm`.
//!
//! Creation fills the same defaults the CLI reports in [`created_summary`].
//! Editing rewrites the existing file, and since kdl does not preserve value
//! quoting, every rewrite round-trips through [`restore_quotes`] so a
//! deliberately quoted `"c"` stays quoted.

/***********************************************************************/

use super::{AddArgs, ArchType, Language, LinkType, LocalOrRemote, TypeType};
use crate::conjure::{
  diag::parse_kdl,
  proj_parse::{
    self, Arch, Compile, Flags, Linkage, Output, Profile, Project, ProjectType,
  },
  proj_write::fix_braces,
};
use kdl::{FormatConfigBuilder, KdlNode};
use miette::{IntoDiagnostic, Result};
use owo_colors::OwoColorize;
use std::collections::{HashMap, HashSet};

/***********************************************************************/

fn default_standard(language: Option<Language>) -> &'static str {
  match language {
    Some(Language::Cpp) => "c++17",
    _ => "c11",
  }
}

fn project_arch(arch: ArchType) -> Arch {
  match arch {
    ArchType::X86 => Arch::X86,
    ArchType::X64 => Arch::X86_64,
    ArchType::Arm64 => Arch::Arm64,
    ArchType::Native => Arch::Native,
  }
}

fn project_type(ty: Option<TypeType>) -> ProjectType {
  match ty {
    Some(TypeType::Binary) => ProjectType::Binary,
    Some(TypeType::Library) => ProjectType::Library,
    None => ProjectType::default(),
  }
}

fn project_link(link: Option<LinkType>) -> Linkage {
  match link {
    Some(LinkType::Static) => Linkage::Static,
    Some(LinkType::Dynamic) => Linkage::Dynamic,
    None => Linkage::default(),
  }
}

/// The one-line success message shared by `new` and `init`, showing the values
/// the project was actually created with (defaults filled in).
pub(super) fn created_summary(
  name: &str,
  language: Option<Language>,
  standard: Option<String>,
  ty: Option<TypeType>,
  link: Option<LinkType>,
  arch: Option<ArchType>,
) -> String {
  format!(
    "Created project {} with language {}, standard {}, type {}, link {}, and arch {}",
    name.bold().green(),
    language.clone().unwrap_or_default().bold().blue(),
    standard
      .unwrap_or_else(|| default_standard(language).to_string())
      .bold()
      .yellow(),
    ty.unwrap_or_default().bold().purple(),
    link.unwrap_or_default().bold().purple(),
    arch.unwrap_or_default().bold().cyan()
  )
}

/// Assemble the manifest for a freshly created project, including the default
/// `debug`/`release` profiles.
pub(super) fn build_project(
  name: String,
  language: Option<Language>,
  standard: Option<String>,
  ty: Option<TypeType>,
  link: Option<LinkType>,
  arch: Option<ArchType>,
) -> Project {
  Project {
    name,
    language: match language {
      Some(Language::Cpp) => proj_parse::Language::Cpp,
      _ => proj_parse::Language::C,
    },
    compile: Some(Compile {
      standard: Some(
        standard.unwrap_or_else(|| default_standard(language).to_string()),
      ),
      arch: arch.map(project_arch),
      ..Default::default()
    }),
    ty: project_type(ty),
    link: project_link(link),
    siblings: Some(HashMap::new()),
    profiles: Some(HashMap::from([
      (
        "debug".to_string(),
        Profile {
          c_flags: Some(Flags::Append(vec![
            "-g".to_string(),
            "-O0".to_string(),
          ])),
          ld_flags: Some(Flags::Append(vec![
            "-g".to_string(),
            "-O0".to_string(),
          ])),
          ..Default::default()
        },
      ),
      (
        "release".to_string(),
        Profile {
          c_flags: Some(Flags::Append(vec!["-O2".to_string()])),
          ld_flags: Some(Flags::Append(vec![
            "-O2".to_string(),
            "-flto".to_string(),
          ])),
          ..Default::default()
        },
      ),
    ])),
    dependencies: Some(HashMap::new()),
    tests: None,
    output: Some(Output::default()),
    ..Default::default()
  }
}

/// Re-apply the quoting KDL parsing discarded.
///
/// `kdl` does not preserve value quoting, so a rewritten manifest would turn a
/// deliberately-quoted `"c"` into bare `c`. `original` is the pre-edit text;
/// every word that was quoted there is re-quoted in `out`. Comment lines are
/// prose rather than values, so they pass through untouched.
fn restore_quotes(original: &str, out: &str) -> String {
  let quoted: HashSet<&str> = original.split('"').skip(1).step_by(2).collect();
  if quoted.is_empty() {
    return out.to_string();
  }

  let mut res = String::with_capacity(out.len() + 8);
  for line in out.lines() {
    let lead = line.len() - line.trim_start().len();
    res.push_str(&line[..lead]);
    let body = &line[lead..];
    if body.starts_with("//") {
      res.push_str(body);
      res.push('\n');
      continue;
    }

    let mut tokens: Vec<String> = Vec::new();
    for (i, seg) in body.split('"').enumerate() {
      if i % 2 == 1 {
        tokens.push(format!("\"{seg}\""));
      } else {
        for tok in seg.split_whitespace() {
          // The first word on a line is a node name, never a value.
          if !tokens.is_empty() && quoted.contains(tok) {
            tokens.push(format!("\"{tok}\""));
          } else {
            tokens.push(tok.to_string());
          }
        }
      }
    }

    res.push_str(&tokens.join(" "));
    res.push('\n');
  }

  res
}

/// Autoformat an edited `conjure.kdl`, restore its quoting, and write it back.
fn save_edit(text: &str, doc: &mut kdl::KdlDocument) -> Result<()> {
  let cfg = FormatConfigBuilder::new().indent("  ").build();
  doc.autoformat_config(&cfg);

  let out = fix_braces(&doc.to_string());
  std::fs::write("conjure.kdl", restore_quotes(text, &out))
    .into_diagnostic()?;

  Ok(())
}

pub(super) fn dependency_exists(name: &str) -> Result<bool> {
  let text = std::fs::read_to_string("conjure.kdl").into_diagnostic()?;
  let doc = parse_kdl(&text, "conjure.kdl")?;
  Ok(
    doc
      .get("project")
      .and_then(|p| p.children())
      .and_then(|c| c.get("dependencies"))
      .and_then(|d| d.children())
      .is_some_and(|deps| deps.get(name).is_some()),
  )
}

/// Insert or replace a dependency node in `conjure.kdl`, building the node from
/// the CLI args and round-tripping the file through [`save_edit`].
pub(super) fn edit_dependencies(
  args: &AddArgs,
  name: &str,
  build: Option<String>,
  transport: Option<String>,
) -> Result<()> {
  let text = std::fs::read_to_string("conjure.kdl").into_diagnostic()?;
  let mut doc = parse_kdl(&text, "conjure.kdl")?;

  let project = doc.get_mut("project").ok_or_else(|| {
    miette::miette!(
      help = "Generate a conjure.kdl using `conjure init`",
      "No project node in conjure.kdl"
    )
  })?;

  let project_children = project
    .children_mut()
    .get_or_insert_with(kdl::KdlDocument::new);
  if project_children.get_mut("dependencies").is_none() {
    let mut n = kdl::KdlNode::new("dependencies");
    n.set_children(kdl::KdlDocument::new());
    project_children.nodes_mut().push(n);
  }

  let deps = project_children
    .get_mut("dependencies")
    .ok_or_else(|| miette::miette!("Failed to create the dependencies node"))?;

  let children = deps
    .children_mut()
    .get_or_insert_with(kdl::KdlDocument::new);

  miette::ensure!(
    args.force || children.get(name).is_none(),
    miette::miette!(
      help = "Use --force to replace",
      "Dependency `{name}` already exists"
    )
  );

  if children.get(name).is_none() {
    children.nodes_mut().retain(|n| n.name().value() != name);
  }

  let mut frag = format!("{name} {{");
  match &args.local_or_remote {
    LocalOrRemote::Local => {
      frag.push_str(&format!("\n  local \"{}\"", args.path_or_url))
    }
    host => frag.push_str(&format!(
      "\n  remote {} \"{}\"",
      host.name(),
      args.path_or_url,
    )),
  }

  if let Some(r) = &args.r#ref {
    frag.push_str(&format!("\n  ref {r}"));
  }

  if let Some(t) = &transport {
    frag.push_str(&format!("\n  transport {t}"));
  }

  if let Some(b) = &build {
    frag.push_str(&format!("\n  build {b}"));
  }

  frag.push_str("\n}");
  let dep_node: KdlNode = frag.parse().into_diagnostic()?;
  children.nodes_mut().push(dep_node);

  save_edit(&text, &mut doc)?;
  Ok(())
}

/// Remove a dependency node from `conjure.kdl`, dropping the `dependencies`
/// node once the last dep is gone, then rewrite the file.
pub(super) fn remove_dependency(name: &str) -> Result<()> {
  let text = std::fs::read_to_string("conjure.kdl").into_diagnostic()?;
  let mut doc = parse_kdl(&text, "conjure.kdl")?;

  let project = doc.get_mut("project").ok_or_else(|| {
    miette::miette!(
      help = "Use `conjure init` to generate a new conjure.kdl",
      "No project node in conjure.kdl"
    )
  })?;

  let project_children = project.children_mut().as_mut().ok_or_else(|| {
    miette::miette!(
      help = "Verify the conjure.kdl to make sure nothing is wrong, try to generate a new one using `conjure init`",
      "No children in project node, is your project malformed?"
    )
  })?;

  let deps = project_children.get_mut("dependencies").ok_or_else(|| {
    miette::miette!("No dependency node in project, nothing to remove")
  })?;

  let deps_children = deps.children_mut().as_mut().ok_or_else(|| {
    miette::miette!("No children in dependencies node, nothing to remove")
  })?;

  miette::ensure!(
    deps_children.get(name).is_some(),
    miette::miette!(
      help = "Double check if the dependency exists, if not, use `conjure add` to add it",
      "Dependency `{name}` not found"
    )
  );

  deps_children
    .nodes_mut()
    .retain(|n| n.name().value() != name);
  if deps_children.nodes().is_empty() {
    project_children
      .nodes_mut()
      .retain(|n| n.name().value() != "dependencies");
  }

  save_edit(&text, &mut doc)
}

#[cfg(test)]
mod tests {
  use super::restore_quotes;

  #[test]
  fn restore_quotes_keeps_quoted_words_and_bare_ones() {
    let original = "project {\n  name \"meow2\"\n  language \"c\"\n  compile {\n    cc \"\"\n  }\n  dependencies {\n    cheese {\n      transport ssh\n    }\n  }\n}";
    let out = "project {\n  name meow2\n  language c\n  compile {\n    cc \"\"\n  }\n  dependencies {\n    cheese {\n      transport ssh\n    }\n  }\n}";
    let expected = "project {\n  name \"meow2\"\n  language \"c\"\n  compile {\n    cc \"\"\n  }\n  dependencies {\n    cheese {\n      transport ssh\n    }\n  }\n}\n";
    assert_eq!(restore_quotes(original, out), expected);
  }

  #[test]
  fn restore_quotes_separates_adjacent_quoted_words() {
    let original = "project {\n  compile {\n    c_flags \"-DFOO=1\" \"-fno-x\" -Wall\n  }\n}";
    let out =
      "project {\n  compile {\n    c_flags -DFOO=1 -fno-x -Wall\n  }\n}";
    let expected = "project {\n  compile {\n    c_flags \"-DFOO=1\" \"-fno-x\" -Wall\n  }\n}\n";
    assert_eq!(restore_quotes(original, out), expected);
  }

  #[test]
  fn restore_quotes_leaves_comments_alone() {
    let original = "//   cc \"ccache gcc\"   // prefix args\nproject {\n  name \"app\"\n  language \"c\"\n}";
    let out = "//   cc \"ccache gcc\"   // prefix args\nproject {\n  name app\n  language c\n}\n";
    let expected = "//   cc \"ccache gcc\"   // prefix args\nproject {\n  name \"app\"\n  language \"c\"\n}\n";
    assert_eq!(restore_quotes(original, out), expected);
  }
}
