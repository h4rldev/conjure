//! The `conjure.kdl` schema: parsing, validation, and profile resolution.
//!
//! [`Project`] mirrors the manifest. Parsing is serde-driven over KDL, with
//! custom deserializers for the enums written as bare tokens and for the project
//! name (slugified on read). [`Project::from_str`] parses and then validates
//! dependencies; failure modes are enumerated in [`Error`].
//!
//! Profiles are not applied at parse time. [`Project::with_profile`] produces the
//! effective project for a build by folding a [`Profile`] over the base, so the
//! compile/link/fingerprint/deps code all works against a plain [`Project`] and
//! never branches on profiles itself.

/***********************************************************************/

use miette::Result;
use serde::{Deserialize, Serialize};
use std::{
  collections::{HashMap, HashSet},
  fs,
  path::{Path, PathBuf},
  string::String,
};

mod input;

use self::input::{
  de_kdl_bool, de_string_list, normalize_bare_bools, reject_unquoted_eq_flags,
};

/***********************************************************************/

#[derive(Deserialize, Default, Clone, Debug, Eq, PartialEq)]
#[serde(try_from = "String")]
pub enum Language {
  #[default]
  C,
  Cpp,
}

impl TryFrom<String> for Language {
  type Error = String;
  fn try_from(s: String) -> Result<Self, Self::Error> {
    match s.to_ascii_lowercase().as_str() {
      "c" => Ok(Self::C),
      "c++" | "cpp" => Ok(Self::Cpp),
      other => Err(format!("unknown language: {other}")),
    }
  }
}

#[derive(Deserialize, Default, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(try_from = "String")]
pub enum ProjectType {
  #[default]
  Binary,
  Library,
}

impl TryFrom<String> for ProjectType {
  type Error = String;
  fn try_from(s: String) -> Result<Self, Self::Error> {
    match s.to_ascii_lowercase().as_str() {
      "binary" => Ok(Self::Binary),
      "library" => Ok(Self::Library),
      other => Err(format!("Unknown project type: {other:?}")),
    }
  }
}

/// Static versus dynamic linkage. Lives apart from [`ProjectType`] because it is
/// a build variant (profile-overridable), not part of what the project *is*.
#[derive(Deserialize, Default, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(try_from = "String")]
pub enum Linkage {
  #[default]
  Dynamic,
  Static,
}

impl TryFrom<String> for Linkage {
  type Error = String;
  fn try_from(s: String) -> Result<Self, Self::Error> {
    match s.to_ascii_lowercase().as_str() {
      "dynamic" => Ok(Self::Dynamic),
      "static" => Ok(Self::Static),
      other => Err(format!("Unknown linkage: {other:?}")),
    }
  }
}

#[derive(Deserialize, Default, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(try_from = "String")]
pub enum Arch {
  #[default]
  Native,
  X86,
  X86_64,
  Arm64,
}

impl TryFrom<String> for Arch {
  type Error = String;
  fn try_from(s: String) -> Result<Self, Self::Error> {
    match s.to_ascii_lowercase().as_str() {
      "native" => Ok(Self::Native),
      "x86" | "i686" | "i386" | "32" => Ok(Self::X86),
      "x64" | "x86_64" | "amd64" | "64" => Ok(Self::X86_64),
      "arm64" | "aarch64" => Ok(Self::Arm64),
      other => Err(format!("Unknown arch: {other:?}")),
    }
  }
}

#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(try_from = "String")]
pub enum Transport {
  Ssh,
  Https,
}

impl TryFrom<String> for Transport {
  type Error = String;
  fn try_from(s: String) -> Result<Self, Self::Error> {
    match s.to_ascii_lowercase().as_str() {
      "ssh" => Ok(Self::Ssh),
      "https" => Ok(Self::Https),
      other => Err(format!("unknown transport: {other}")),
    }
  }
}

#[derive(Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(try_from = "Vec<String>")]
pub enum Remote {
  Codeberg(String),
  GitHub(String),
  BitBucket(String),
  Git(String),
}

impl TryFrom<Vec<String>> for Remote {
  type Error = String;
  fn try_from(mut v: Vec<String>) -> Result<Self, Self::Error> {
    if v.len() < 2 {
      return Err(format!("remote must have at least 2 elements got: {v:?}"));
    }

    let path = v.remove(1);
    match v.remove(0).to_ascii_lowercase().as_str() {
      "codeberg" => Ok(Self::Codeberg(path)),
      "github" => Ok(Self::GitHub(path)),
      "bitbucket" => Ok(Self::BitBucket(path)),
      "git" => Ok(Self::Git(path)),
      other => Err(format!("unknown remote: {other}")),
    }
  }
}

#[derive(Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(try_from = "Vec<String>")]
pub enum BuildSystem {
  Conjure(Option<String>),
  Make(Option<String>),
  CMake(Option<String>),
  Autotools(Option<String>),
  Meson(Option<String>),
  Ninja(Option<String>),
  Xmake(Option<String>),
  Just(String),
  Custom(String),
}

impl std::fmt::Display for BuildSystem {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    match self {
      BuildSystem::Conjure(_target) => {
        write!(f, "conjure")
      }
      BuildSystem::Make(_target) => {
        write!(f, "make")
      }
      BuildSystem::CMake(_target) => {
        write!(f, "cmake")
      }
      BuildSystem::Autotools(_target) => {
        write!(f, "autotools")
      }
      BuildSystem::Meson(_target) => {
        write!(f, "meson")
      }
      BuildSystem::Ninja(_target) => {
        write!(f, "ninja")
      }
      BuildSystem::Xmake(_target) => {
        write!(f, "xmake")
      }
      BuildSystem::Just(_target) => write!(f, "just"),
      BuildSystem::Custom(cmd) => {
        let cmd_executable = cmd.split_whitespace().next().unwrap_or_default();
        write!(f, "custom ({})", cmd_executable)
      }
    }
  }
}

impl TryFrom<Vec<String>> for BuildSystem {
  type Error = String;
  fn try_from(v: Vec<String>) -> Result<Self, Self::Error> {
    let first = v.first().map(|s| s.to_ascii_lowercase());
    match first.as_deref() {
      Some("conjure") => Ok(Self::Conjure(v.get(1).cloned())),
      Some("make") => Ok(Self::Make(v.get(1).cloned())),
      Some("cmake") => Ok(Self::CMake(v.get(1).cloned())),
      Some("autotools") => Ok(Self::Autotools(v.get(1).cloned())),
      Some("meson") => Ok(Self::Meson(v.get(1).cloned())),
      Some("ninja") => Ok(Self::Ninja(v.get(1).cloned())),
      Some("xmake") => Ok(Self::Xmake(v.get(1).cloned())),
      Some("just") => Ok(Self::Just(
        v.get(1)
          .cloned()
          .filter(|f| !f.is_empty())
          .unwrap_or("build".to_string())
          .to_string(),
      )),
      _ => Ok(Self::Custom(v.join(" "))),
    }
  }
}
/// A list of flags with merge semantics: `Append` adds to the base list, while
/// `Replace` discards it. The distinction only matters for profile merges; a
/// bare `c_flags -O2` parses as `Append`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Flags {
  Append(Vec<String>),
  Replace(Vec<String>),
}

impl<'de> Deserialize<'de> for Flags {
  fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
    /// A one-token list is a scalar when it arrives through a buffered
    /// `#[serde(flatten)]` node, and a sequence on the direct path.
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Raw {
      One(String),
      Many(Vec<String>),
    }

    let list = match Raw::deserialize(d)? {
      Raw::One(s) => vec![s],
      Raw::Many(v) => v,
    };
    Self::try_from(list).map_err(serde::de::Error::custom)
  }
}

impl Default for Flags {
  fn default() -> Self {
    Self::Append(Vec::new())
  }
}

impl Flags {
  /// The contained flags, empty strings dropped (they appear when a list is
  /// written as `""` in KDL).
  pub fn list(&self) -> Vec<String> {
    let v = match self {
      Self::Append(v) => v,
      Self::Replace(v) => v,
    };

    v.iter().filter(|s| !s.is_empty()).cloned().collect()
  }
}

impl TryFrom<Vec<String>> for Flags {
  type Error = String;
  fn try_from(mut v: Vec<String>) -> Result<Self, Self::Error> {
    let first = v.first().map(|s| s.to_ascii_lowercase());

    match first.as_deref() {
      Some("append") | Some("add") | Some("+") => {
        v.remove(0);
        Ok(Self::Append(v))
      }
      Some("replace") | Some("set") | Some("=") => {
        v.remove(0);
        Ok(Self::Replace(v))
      }
      _ => Ok(Self::Append(v)),
    }
  }
}

/// Fold a profile's flags over a base set: `Replace` overrides, otherwise the
/// lists concatenate.
pub fn merge_flags(
  base: Option<&Flags>,
  over: Option<&Flags>,
) -> Option<Flags> {
  match over {
    None => base.cloned(),
    Some(Flags::Replace(v)) => Some(Flags::Replace(v.clone())),
    Some(Flags::Append(v)) => {
      let mut out = base.map(Flags::list).unwrap_or_default();
      out.extend(v.iter().filter(|s| !s.is_empty()).cloned());
      Some(Flags::Append(out))
    }
  }
}

#[derive(Deserialize, Default, Serialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Compile {
  pub cc: Option<String>,
  pub linker: Option<String>,
  pub standard: Option<String>,
  pub include: Option<Flags>,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub src: Option<Flags>,
  #[serde(default)]
  pub c_flags: Option<Flags>,
  #[serde(default)]
  pub ld_flags: Option<Flags>,
  #[serde(default)]
  pub pkg_config: Option<Vec<String>>,
  #[serde(default)]
  pub threads: Option<usize>,
  #[serde(default)]
  pub arch: Option<Arch>,
  /// Target triple for a cross build; absent builds for the host. `arch` only
  /// covers bitness, so it cannot stand in for this: the driver, artifacts, dep
  /// cache and fingerprint are all scoped by the triple.
  #[serde(default)]
  pub target: Option<String>,
  /// Sysroot for `target`, passed to the driver and to dep builds.
  #[serde(default)]
  pub sysroot: Option<String>,
  /// MSVC shared libraries only export `__declspec(dllexport)` symbols. When
  /// set, every external object symbol gets a generated `.def`, matching the
  /// default-visible API a library has on ELF/Mach-O. Ignored elsewhere.
  #[serde(default, deserialize_with = "de_kdl_bool")]
  pub export_all: Option<bool>,
}

impl Compile {
  /// Source roots to recurse for compilation, falling back to `["src"]` when
  /// unset or empty.
  pub fn src_roots(&self) -> Vec<String> {
    self
      .src
      .as_ref()
      .map(Flags::list)
      .filter(|v| !v.is_empty())
      .unwrap_or_else(|| vec!["src".to_string()])
  }

  /// Fold a profile's compile settings over these: scalar fields override when
  /// set, flag/src/include lists merge via [`merge_flags`].
  pub fn with_profile(&self, p: &Profile) -> Compile {
    Compile {
      cc: p.cc.clone().or_else(|| self.cc.clone()),
      linker: p.linker.clone().or_else(|| self.linker.clone()),
      standard: p.standard.clone().or_else(|| self.standard.clone()),
      include: merge_flags(self.include.as_ref(), p.include.as_ref()),
      src: merge_flags(self.src.as_ref(), p.src.as_ref()),
      c_flags: merge_flags(self.c_flags.as_ref(), p.c_flags.as_ref()),
      ld_flags: merge_flags(self.ld_flags.as_ref(), p.ld_flags.as_ref()),
      pkg_config: p.pkg_config.clone().or_else(|| self.pkg_config.clone()),
      threads: p.threads.or(self.threads),
      arch: p.arch.or(self.arch),
      target: p.target.clone().or_else(|| self.target.clone()),
      sysroot: p.sysroot.clone().or_else(|| self.sysroot.clone()),
      export_all: p.export_all.or(self.export_all),
    }
  }
}

#[derive(Deserialize, Clone, Serialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Sibling {
  #[serde(rename = "#0")]
  pub path: String,
}

#[derive(Deserialize, Clone, Default, Serialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Test {
  #[serde(default)]
  pub src: Option<Flags>,
  #[serde(default)]
  pub include: Option<Flags>,
  #[serde(default)]
  pub c_flags: Option<Flags>,
  #[serde(default)]
  pub ld_flags: Option<Flags>,
  /// How to start the binary; `{bin}` and `{dir}` are substituted, and the
  /// binary is appended when `{bin}` is absent. Unset runs it directly.
  #[serde(default)]
  pub runner: Option<Flags>,
  /// Arguments for the test binary, after the binary or the runner's `{bin}`.
  #[serde(default)]
  pub args: Option<Flags>,
  /// Environment for this test only, layered over the inherited one.
  #[serde(default)]
  pub env: Option<HashMap<String, String>>,
  /// Seconds before the child is killed. Unset waits forever.
  #[serde(default)]
  pub timeout: Option<u64>,
  /// Exit status that counts as a pass. Unset means 0.
  #[serde(default)]
  pub expected_status: Option<i32>,
}

/// The `tests` node: settings shared by every test, plus named entries.
///
/// The settings live here rather than on `Project` so a profile can override
/// them with the same block it uses to add a test.
#[derive(Deserialize, Clone, Default, Serialize, Debug)]
pub struct Tests {
  /// Directories (or files) whose entries become tests: a file by its stem, a
  /// directory by its name with every source below it.
  #[serde(default, rename = "tests_src")]
  pub src: Option<Flags>,
  /// Sources compiled into every test but never tests themselves.
  #[serde(default, rename = "tests_util")]
  pub util: Option<Flags>,
  /// Paths under `tests_src` that discovery skips.
  #[serde(default, rename = "tests_ignore")]
  pub ignore: Option<Flags>,
  #[serde(flatten)]
  pub named: HashMap<String, Test>,
}

impl Tests {
  /// Overlay `over` on `base` the way profiles fold: settings replace, named
  /// tests merge by name.
  fn merged(base: Option<&Tests>, over: Option<&Tests>) -> Option<Tests> {
    match (base, over) {
      (base, None) => base.cloned(),
      (None, over) => over.cloned(),
      (Some(base), Some(over)) => {
        let mut named = base.named.clone();
        named.extend(over.named.iter().map(|(k, v)| (k.clone(), v.clone())));
        Some(Tests {
          src: over.src.clone().or_else(|| base.src.clone()),
          util: over.util.clone().or_else(|| base.util.clone()),
          ignore: over.ignore.clone().or_else(|| base.ignore.clone()),
          named,
        })
      }
    }
  }

  /// The named tests: explicit entries plus any discovered ones.
  pub fn iter(&self) -> impl Iterator<Item = (&String, &Test)> {
    self.named.iter()
  }

  pub fn is_empty(&self) -> bool {
    self.named.is_empty()
  }

  pub fn contains_key(&self, name: &str) -> bool {
    self.named.contains_key(name)
  }
}

#[derive(Deserialize, Default, Clone, Serialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Output {
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub bin: Option<String>,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub lib: Option<String>,
  /// Literal artifact filename written straight into `bin`/`lib`, bypassing the
  /// platform prefix and the `<project>/<profile>` scoping. For plugin artifacts
  /// loaded by exact name (Erlang NIFs, extension modules).
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub name: Option<String>,
  #[serde(default, deserialize_with = "de_kdl_bool")]
  pub symlink_binaries: Option<bool>,
}

impl Output {
  /// Fold `over` over these: each field set in `over` wins.
  fn merged(self, over: &Output) -> Output {
    Output {
      bin: over.bin.clone().or(self.bin),
      lib: over.lib.clone().or(self.lib),
      name: over.name.clone().or(self.name),
      symlink_binaries: over.symlink_binaries.or(self.symlink_binaries),
    }
  }
}

#[derive(Deserialize, Clone, Default, Serialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Dependency {
  #[serde(default)]
  pub remote: Option<Remote>,
  #[serde(default)]
  pub local: Option<String>,
  #[serde(default)]
  pub transport: Option<Transport>,
  #[serde(default)]
  pub build: Option<BuildSystem>,
  #[serde(default)]
  pub include: Option<Vec<String>>,
  #[serde(default)]
  pub src: Option<Vec<String>>,
  #[serde(default)]
  pub pkg_config: Option<Vec<String>>,
  #[serde(default)]
  pub r#ref: Option<String>,
  /// Environment for this dependency's build, layered over the inherited one.
  /// Cross builds also get target defaults here unless this overrides them.
  #[serde(default)]
  pub env: Option<HashMap<String, String>>,
  /// Extra arguments appended to every command the build system runs.
  #[serde(default)]
  pub args: Option<Flags>,
}

impl Dependency {
  /// Reject the incompatible combinations: exactly one of `remote`/`local`, and
  /// no `transport` on a local dependency.
  pub fn validate(&self) -> Result<(), String> {
    match (&self.remote, &self.local) {
      (Some(_), Some(_)) => {
        Err("Remote and local cannot be used at the same time".into())
      }
      (None, None) => Err("Remote or local must be used".into()),
      (None, Some(_)) if self.transport.is_some() => {
        Err("Transport cannot be used with local".into())
      }
      _ => Ok(()),
    }
  }
}

#[derive(Deserialize, Clone, Serialize, Debug)]
#[serde(untagged)]
pub enum GeneratePc {
  /// Shorthand: `generate_pc #false` / `#true`.
  Enabled(bool),
  /// `generate_pc { ... }`
  Options(Box<PcOptions>),
}

impl GeneratePc {
  /// Whether generation is on (an options block defaults to on).
  pub fn enabled(&self) -> bool {
    match self {
      Self::Enabled(on) => *on,
      Self::Options(o) => o.enabled.unwrap_or(true),
    }
  }

  /// The options block, when this is the block form.
  pub fn options(&self) -> Option<&PcOptions> {
    match self {
      Self::Options(o) => Some(o.as_ref()),
      Self::Enabled(_) => None,
    }
  }

  pub fn merged(self, over: &GeneratePc) -> GeneratePc {
    GeneratePc::Options(Box::new(self.into_options().merge(over.to_options())))
  }

  fn into_options(self) -> PcOptions {
    match self {
      GeneratePc::Enabled(on) => PcOptions {
        enabled: Some(on),
        ..Default::default()
      },
      GeneratePc::Options(o) => *o,
    }
  }

  fn to_options(&self) -> PcOptions {
    match self {
      GeneratePc::Enabled(on) => PcOptions {
        enabled: Some(*on),
        ..Default::default()
      },
      GeneratePc::Options(o) => (**o).clone(),
    }
  }
}

#[derive(Deserialize, Clone, Default, Serialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct PcOptions {
  #[serde(default, deserialize_with = "de_kdl_bool")]
  pub enabled: Option<bool>,
  /// Install prefix; unset keeps the relocatable `${pcfiledir}` form.
  pub prefix: Option<String>,
  /// Defaults to `Project.version`.
  pub version: Option<String>,
  /// Defaults to `Project.description`.
  pub description: Option<String>,
  /// Public `URL` metadata.
  pub url: Option<String>,
  /// Public `Cflags` entries, appended after the include directories.
  #[serde(default, deserialize_with = "de_string_list")]
  pub cflags: Option<Vec<String>>,
  /// Public `Requires` entries.
  #[serde(default, deserialize_with = "de_string_list")]
  pub requires: Option<Vec<String>>,
  /// Additional private `Requires.private` entries; inferred dependency and
  /// `compile.pkg_config` requirements are added automatically.
  #[serde(default, deserialize_with = "de_string_list")]
  pub requires_private: Option<Vec<String>>,
  /// Public `Conflicts` entries.
  #[serde(default, deserialize_with = "de_string_list")]
  pub conflicts: Option<Vec<String>>,
  /// Public `Libs` entries, appended after the search and artifact flags.
  #[serde(default, deserialize_with = "de_string_list")]
  pub libs: Option<Vec<String>>,
  /// Private `Libs.private` entries, appended after the inferred inputs.
  #[serde(default, deserialize_with = "de_string_list")]
  pub libs_private: Option<Vec<String>>,
}

/// Concatenate two manifest lists in declaration order, dropping exact repeats.
fn merge_pc_list(
  base: Option<Vec<String>>,
  over: Option<Vec<String>>,
) -> Option<Vec<String>> {
  if base.is_none() && over.is_none() {
    return None;
  }
  let mut out = Vec::new();
  for item in base
    .unwrap_or_default()
    .into_iter()
    .chain(over.unwrap_or_default())
  {
    if !out.contains(&item) {
      out.push(item);
    }
  }
  Some(out)
}

impl PcOptions {
  /// `over` wins on scalars; list fields accumulate in order.
  fn merge(self, over: PcOptions) -> PcOptions {
    PcOptions {
      enabled: over.enabled.or(self.enabled),
      prefix: over.prefix.or(self.prefix),
      version: over.version.or(self.version),
      description: over.description.or(self.description),
      url: over.url.or(self.url),
      cflags: merge_pc_list(self.cflags, over.cflags),
      requires: merge_pc_list(self.requires, over.requires),
      requires_private: merge_pc_list(
        self.requires_private,
        over.requires_private,
      ),
      conflicts: merge_pc_list(self.conflicts, over.conflicts),
      libs: merge_pc_list(self.libs, over.libs),
      libs_private: merge_pc_list(self.libs_private, over.libs_private),
    }
  }
}

/// Fold an optional `generate_pc` override over a base, field-wise.
fn merge_generate_pc(
  base: Option<GeneratePc>,
  over: Option<&GeneratePc>,
) -> Option<GeneratePc> {
  match (base, over) {
    (base, None) => base,
    (None, Some(over)) => Some(over.clone()),
    (Some(base), Some(over)) => Some(base.merged(over)),
  }
}

#[derive(Deserialize, Clone, Default, Serialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Profile {
  #[serde(default, rename = "type")]
  pub ty: Option<ProjectType>,
  #[serde(default)]
  pub link: Option<Linkage>,
  #[serde(default)]
  pub artifact: Option<String>,
  #[serde(default)]
  pub generate_pc: Option<GeneratePc>,
  #[serde(default)]
  pub output: Option<Output>,
  #[serde(default)]
  pub cc: Option<String>,
  #[serde(default)]
  pub linker: Option<String>,
  #[serde(default)]
  pub standard: Option<String>,
  #[serde(default)]
  pub include: Option<Flags>,
  #[serde(default)]
  pub src: Option<Flags>,
  #[serde(default)]
  pub c_flags: Option<Flags>,
  #[serde(default)]
  pub ld_flags: Option<Flags>,
  #[serde(default)]
  pub pkg_config: Option<Vec<String>>,
  #[serde(default)]
  pub threads: Option<usize>,
  #[serde(default)]
  pub arch: Option<Arch>,
  #[serde(default)]
  pub target: Option<String>,
  #[serde(default)]
  pub sysroot: Option<String>,
  #[serde(default, deserialize_with = "de_kdl_bool")]
  pub export_all: Option<bool>,
  #[serde(default)]
  pub tests: Option<Tests>,
  #[serde(default)]
  pub dependencies: Option<HashMap<String, Dependency>>,

  /// Named profiles to inherit from, applied in listed order before this
  /// profile's own overrides.
  #[serde(default)]
  pub extends: Option<Vec<String>>,
}

impl Profile {
  fn merge(mut self, other: &Self) -> Profile {
    self.ty = other.ty.or(self.ty);
    self.link = other.link.or(self.link);
    self.cc = other.cc.clone().or(self.cc);
    self.linker = other.linker.clone().or(self.linker);
    self.standard = other.standard.clone().or(self.standard);
    self.arch = other.arch.or(self.arch);
    self.target = other.target.clone().or(self.target);
    self.sysroot = other.sysroot.clone().or(self.sysroot);
    self.export_all = other.export_all.or(self.export_all);
    self.threads = other.threads.or(self.threads);
    self.artifact = other.artifact.clone().or(self.artifact);
    self.generate_pc =
      merge_generate_pc(self.generate_pc, other.generate_pc.as_ref());
    self.output = merge_output(self.output, other.output.as_ref());
    self.include = merge_flags(self.include.as_ref(), other.include.as_ref());
    self.src = merge_flags(self.src.as_ref(), other.src.as_ref());
    self.c_flags = merge_flags(self.c_flags.as_ref(), other.c_flags.as_ref());
    self.ld_flags =
      merge_flags(self.ld_flags.as_ref(), other.ld_flags.as_ref());
    self.pkg_config = other.pkg_config.clone().or(self.pkg_config);
    self.tests = Tests::merged(self.tests.as_ref(), other.tests.as_ref());
    self.dependencies =
      merge_map(self.dependencies.as_ref(), other.dependencies.as_ref());
    self.extends = None;
    self
  }
}

/// Fold an `output` block over a base one, field by field.
fn merge_output(base: Option<Output>, over: Option<&Output>) -> Option<Output> {
  match (base, over) {
    (Some(base), Some(over)) => Some(base.merged(over)),
    (base, over) => base.or_else(|| over.cloned()),
  }
}

/// Merge two optional maps, `over` winning on key clashes.
fn merge_map<V: Clone>(
  base: Option<&HashMap<String, V>>,
  over: Option<&HashMap<String, V>>,
) -> Option<HashMap<String, V>> {
  if base.is_none() && over.is_none() {
    return None;
  }
  let mut out = base.cloned().unwrap_or_default();
  if let Some(over) = over {
    for (k, v) in over {
      out.insert(k.clone(), v.clone());
    }
  }
  Some(out)
}

fn collect_profile(
  name: &str,
  profiles: &HashMap<String, Profile>,
  in_progress: &mut HashSet<String>,
  done: &mut HashSet<String>,
  order: &mut Vec<Profile>,
) -> Result<(), Error> {
  if done.contains(name) {
    return Ok(());
  }
  if !in_progress.insert(name.to_string()) {
    return Err(Error::Validate(miette::miette!(
      "profile `{name}` has a cyclic `extends`"
    )));
  }
  let profile = profiles.get(name).ok_or_else(|| {
    Error::Validate(miette::miette!("profile `{name}` is not defined"))
  })?;
  for parent in profile.extends.iter().flatten() {
    collect_profile(parent, profiles, in_progress, done, order)?;
  }
  in_progress.remove(name);
  done.insert(name.to_string());
  order.push(profile.clone());
  Ok(())
}

/// Lowercase, keep alphanumerics, collapse every other run into a single `-`.
pub fn slugify(input: &str) -> String {
  input
    .to_lowercase()
    .chars()
    .map(|c| if c.is_alphanumeric() { c } else { '-' })
    .collect::<String>()
    .split('-')
    .filter(|p| !p.is_empty())
    .collect::<Vec<_>>()
    .join("-")
}

/// A field the manifest has to spell out. kdl offers an absent child node to
/// the field's deserializer as `false`, which reads as a type error on a
/// string; `deserialize_option` sees the same omission as `None`, so take that
/// path and name the field instead.
fn de_required<'de, D, T>(d: D, field: &'static str) -> Result<T, D::Error>
where
  D: serde::Deserializer<'de>,
  T: Deserialize<'de>,
{
  use serde::de::Error;
  Option::<T>::deserialize(d)?.ok_or_else(|| {
    D::Error::custom(format!("missing required field `{field}`"))
  })
}

/// Serde adapter applying [`slugify`] to the project name on read.
fn de_slugify<'de, D>(d: D) -> Result<String, D::Error>
where
  D: serde::Deserializer<'de>,
{
  let name: String = de_required(d, "name")?;
  Ok(slugify(&name))
}

fn de_language<'de, D>(d: D) -> Result<Language, D::Error>
where
  D: serde::Deserializer<'de>,
{
  de_required(d, "language")
}

fn de_project_type<'de, D>(d: D) -> Result<ProjectType, D::Error>
where
  D: serde::Deserializer<'de>,
{
  de_required(d, "type")
}

/// Serde adapter defaulting an absent `link` field to [`Linkage::Dynamic`].
fn de_linkage<'de, D>(d: D) -> Result<Linkage, D::Error>
where
  D: serde::Deserializer<'de>,
{
  use serde::de::Error;
  match Option::<Linkage>::deserialize(d) {
    Ok(Some(l)) => Ok(l),
    Ok(None) => Ok(Linkage::Dynamic),
    Err(_) => Err(D::Error::custom("invalid linkage")),
  }
}

/// The project file format.
///
/// # Schema
///
/// ```
/// project {
///   name: string (slugifies in deserialization),
///   language: string (matches any known form of C or C++ such as C, C++, Cpp, etc.)
///   type: string (binary | library)
///   link: string (dynamic | static; default dynamic)
///   artifact: string (name of the artifact; defaults to name)
///   version: string (default for the generated `.pc`; optional)
///   license: string
///   authors: [string]
///   description: string
///   generate_pc: bool | object (write a `.pc` for a library; default true).
///     `#false` disables it. A block sets `enabled`, `prefix` (install prefix;
///     default stays relocatable), `version`/`description` (default the
///     project's), `url`, `cflags` (appended after include flags), `libs`
///     (appended to `Libs`), `libs_private` (appended to `Libs.private`),
///     `conflicts`, and `requires`/`requires_private` (inferred dependency
///     and `compile.pkg_config` packages stay private and are omitted from
///     `Requires.private` when named in `requires`). List fields merge across
///     profiles in declaration order with exact duplicates removed; scalar
///     fields override.
///
///   compile {
///     src: [string] (source roots: directories to recurse or exact files; defaults to ["src"])
///     cc: string (path to the compiler, defaults to cc; required with target)
///     linker: string (path to the linker, defaults to the compiler)
///     standard: string (e.g. "c11", "gnu17", "c++20")
///     include: [string] (include dirs, each becomes -I<dir>)
///     c_flags: [string] (preface with replace to drop the base flags)
///     ld_flags: [string]
///     pkg_config: [string] (system packages resolved via pkg-config for cflags/libs)
///     threads: int (parallelism for compiling and dep builds)
///     arch: string (native | x86 | x64 | arm64; default native)
///     target: string (cross triple; scopes artifacts, state, and dep checkouts)
///     sysroot: string (passed to the driver and to dep builds)
///     export_all: bool (MSVC only: export every external symbol from a shared
///       library via a generated `.def`; default false)
///   }
///
///   siblings {
///     name path: string (a sibling conjure project with its own conjure.kdl, built
///     alongside this one in the same `conjure build`)
///   }
///
///   tests {
///     tests_src: [string] (one test per direct source file, or per directory
///       with every source below it; named by the file stem or directory name)
///     tests_util: [string] (sources compiled into every test, never run themselves)
///     tests_ignore: [string] (paths under tests_src that discovery skips)
///     name {
///       src: [string] (source roots for this test binary; a `type library`
///       project links it, a binary project compiles the test on its own)
///       include: [string] (extra include dirs for this test, each becomes -I<dir>)
///       c_flags: [string] (c_flags to apply to the test binary)
///       ld_flags: [string] (ld_flags to apply to the test binary)
///       runner: [string] (how to start the binary; {bin} {dir} {target} {sysroot}
///       are substituted, and the binary is appended when {bin} is absent)
///       args: [string] (arguments for the binary)
///       env: {string: string} (layered over the inherited environment)
///       timeout: int (seconds before the child is killed; unset waits forever)
///       expected_status: int (exit status that counts as a pass; default 0)
///     }
///   }
///
///   profiles {
///     name: string {
///       extends: [string] (profiles inherited first, in listed order)
///       type, link, cc, linker, standard, arch, artifact, threads, target,
///       sysroot, export_all, pkg_config: scalar overrides
///       c_flags, ld_flags, src, include: [string] (preface with replace to replace the base)
///       generate_pc, output: blocks merged field by field
///       tests: tests_src/tests_util/tests_ignore replace, named entries merge
///       dependencies: same shape as the top-level dependencies, merged by name
///     }
///   }
///
///   dependencies {
///     name: string {
///       (remote | local): string
///       remote: (codeberg | github | bitbucket | git): string (host + "owner/repo")
///       local: string (filesystem path to the dependency)
///       transport: string (ssh | https)
///       build: string (make | cmake | autotools | meson | ninja | xmake | just | conjure,
///                      or a free-form command; conjure = build with conjure)
///       include: [string] (dirs relative to the dep root, each becomes -I<dep>/<dir>)
///       src: [string] (dir-or-file source roots, for manifestless `build: conjure` deps)
///       pkg_config: [string] (packages resolved via pkg-config for cflags/libs)
///       ref: string (branch, tag, or commit to pin; default tracks the default branch)
///       env: {string: string} (layered over the inherited environment for the build)
///       args: [string] (appended to every command the build system runs)
///     }
///   }
///
///   output {
///     bin: string (directory for binaries; default "bin")
///     lib: string (directory for libraries; default "lib")
///     name: string (literal artifact filename; no platform prefix, profile, or target)
///     symlink_binaries: bool (symlink the built binary into the project root; default false)
///   }
/// }
/// ```
#[derive(Deserialize, Clone, Debug, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Project {
  #[serde(deserialize_with = "de_slugify")]
  pub name: String,

  #[serde(deserialize_with = "de_language")]
  pub language: Language,

  #[serde(rename = "type", deserialize_with = "de_project_type")]
  pub ty: ProjectType,

  #[serde(default, deserialize_with = "de_linkage")]
  pub link: Linkage,

  #[serde(default)]
  pub artifact: Option<String>,

  #[serde(default)]
  pub generate_pc: Option<GeneratePc>,

  #[serde(default)]
  pub version: Option<String>,

  #[serde(default)]
  pub license: Option<String>,

  #[serde(default)]
  pub authors: Option<Vec<String>>,

  #[serde(default)]
  pub description: Option<String>,

  #[serde(default)]
  pub compile: Option<Compile>,

  #[serde(default)]
  pub siblings: Option<HashMap<String, Sibling>>,

  #[serde(default)]
  pub tests: Option<Tests>,

  #[serde(default)]
  pub profiles: Option<HashMap<String, Profile>>,

  #[serde(default)]
  pub dependencies: Option<HashMap<String, Dependency>>,

  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub output: Option<Output>,
}

impl Default for Project {
  fn default() -> Self {
    Project {
      name: String::new(),
      language: Language::C,
      ty: ProjectType::Binary,
      link: Linkage::Dynamic,
      artifact: None,
      generate_pc: None,
      version: None,
      license: None,
      authors: None,
      description: None,
      compile: None,
      siblings: None,
      tests: None,
      profiles: None,
      dependencies: None,
      output: None,
    }
  }
}

/// How many parent levels [`Project::find_root`] looks through before giving up.
const ROOT_SEARCH_DEPTH: usize = 10;

impl Project {
  /// Whether this project links statically, i.e. `link static`.
  pub fn want_static(&self) -> bool {
    matches!(self.link, Linkage::Static)
  }

  /// Whether this project produces a library rather than a binary.
  pub fn is_library(&self) -> bool {
    matches!(self.ty, ProjectType::Library)
  }

  /// The nearest directory, starting at the current one, that holds a
  /// `conjure.kdl`, searching up to [`ROOT_SEARCH_DEPTH`] levels up.
  pub fn find_root() -> Option<PathBuf> {
    let mut dir = std::env::current_dir().ok()?;
    for _ in 0..=ROOT_SEARCH_DEPTH {
      if dir.join("conjure.kdl").is_file() {
        return Some(dir);
      }
      if !dir.pop() {
        break;
      }
    }
    None
  }

  /// `name` resolved against this project's own profiles, or `None` when it
  /// doesn't define one (the build falls back to default).
  pub fn profile<'a>(
    &'a self,
    name: &'a str,
  ) -> Option<(&'a str, &'a Profile)> {
    self
      .profiles
      .as_ref()
      .and_then(|m| m.get(name))
      .map(|p| (name, p))
  }

  /// The effective project for a build: `Some(profile)` folds its overrides over
  /// the base; `None` returns a clone unchanged.
  pub fn with_profile(&self, profile: Option<&Profile>) -> Project {
    let Some(p) = profile else {
      return self.clone();
    };
    let mut out = self.clone();
    if let Some(ty) = p.ty {
      out.ty = ty;
    }
    if let Some(link) = p.link {
      out.link = link;
    }

    if let Some(artifact) = &p.artifact {
      out.artifact = Some(artifact.clone());
    }

    out.generate_pc =
      merge_generate_pc(out.generate_pc, p.generate_pc.as_ref());
    out.output = merge_output(out.output, p.output.as_ref());

    out.compile = Some(out.compile.clone().unwrap_or_default().with_profile(p));
    if let Some(deps) = &p.dependencies {
      let merged = out.dependencies.get_or_insert_with(Default::default);
      for (k, v) in deps {
        merged.insert(k.clone(), v.clone());
      }
    }

    if let Some(tests) = &p.tests {
      out.tests = Tests::merged(out.tests.as_ref(), Some(tests));
    }

    out
  }

  /// The artifact base name: `artifact` if set, else the project `name`.
  pub fn artifact_name(&self) -> &str {
    self
      .artifact
      .as_deref()
      .filter(|s| !s.is_empty())
      .unwrap_or(&self.name)
  }

  fn fold_profiles(&mut self) -> Result<(), Error> {
    let Some(profiles) = self.profiles.clone() else {
      return Ok(());
    };

    let mut folded = HashMap::with_capacity(profiles.len());
    for name in profiles.keys() {
      let mut order = Vec::new();
      collect_profile(
        name,
        &profiles,
        &mut HashSet::new(),
        &mut HashSet::new(),
        &mut order,
      )?;

      let mut profile = Profile::default();
      for parent in &order {
        profile = profile.merge(parent);
      }

      profile.extends = profiles.get(name).and_then(|p| p.extends.clone());
      folded.insert(name.clone(), profile);
    }

    self.profiles = Some(folded);
    Ok(())
  }

  /// Parse and validate a manifest.      ld_flags -lxkbcommon -lxkbcommon-x11 -lxcb -lxcb-cursor -lxcb-icccm -lxcb-randr -lbread-x11-release -lhtils -lvulkan -ldl
  pub fn from_str(input: &str) -> Result<Self, Error> {
    let input = normalize_bare_bools(input);
    reject_unquoted_eq_flags(&input)?;

    let mut project: Project = kdl::de::from_str::<ProjectKDL>(&input)?.project;
    if let Some(deps) = &project.dependencies {
      for (name, dep) in deps {
        dep.validate().map_err(|e| {
          Error::Validate(miette::miette!("dependency `{name}`: {e}"))
        })?;
      }
    }

    if let Some(a) = &project.artifact
      && (a.is_empty() || a.contains(['/', '\\']))
    {
      return Err(Error::Validate(miette::miette!(
        "invalid artifact name `{a}`: must be a plain file name"
      )));
    }

    for (name, profile) in project.profiles.iter().flatten() {
      if let Some(a) = &profile.artifact
        && (a.is_empty() || a.contains(['/', '\\']))
      {
        return Err(Error::Validate(miette::miette!(
          "invalid artifact name `{a}` in profile `{name}`: must be a plain file name"
        )));
      }
    }

    project.fold_profiles()?;
    Ok(project)
  }

  /// Read and parse a manifest from disk.
  pub fn from_file(path: impl AsRef<Path>) -> Result<Self, Error> {
    let path = path.as_ref();
    let mut project = Self::from_str(&fs::read_to_string(path)?)?;
    let dir = path.parent().unwrap_or(Path::new(""));
    super::compile::discover_tests(&mut project, dir)?;
    Ok(project)
  }
}

/// KDL wrapper: the document's single `project` node.
#[derive(Deserialize, Serialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct ProjectKDL {
  pub project: Project,
}

/// Errors from reading, parsing, or validating a project file.
#[derive(Debug, miette::Diagnostic)]
pub enum Error {
  #[diagnostic_source]
  Io(std::io::Error),
  #[diagnostic(transparent)]
  Parse(kdl::de::Error),
  #[diagnostic(transparent)]
  Validate(miette::Report),
}

impl std::fmt::Display for Error {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    match self {
      Self::Io(e) => write!(f, "Failed to read project file: {e}"),
      Self::Parse(e) => write!(f, "Failed to parse project file: {e}"),
      Self::Validate(e) => write!(f, "Invalid project file: {e}"),
    }
  }
}

impl std::error::Error for Error {
  fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
    match self {
      Self::Io(e) => Some(e),
      Self::Parse(e) => Some(e),
      Self::Validate(_) => None,
    }
  }
}

impl From<std::io::Error> for Error {
  fn from(e: std::io::Error) -> Self {
    Self::Io(e)
  }
}

impl From<kdl::de::Error> for Error {
  fn from(e: kdl::de::Error) -> Self {
    Self::Parse(e)
  }
}

impl From<miette::Report> for Error {
  fn from(e: miette::Report) -> Self {
    Self::Validate(e)
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use std::str;

  fn parse(src: &str) -> Project {
    Project::from_str(src).expect("should parse")
  }

  #[test]
  fn compile_pkg_config_is_profile_mergeable() {
    let project = parse(
      "project {\n  name t\n  language c\n  type library\n  compile {\n    pkg_config \"base\"\n  }\n  profiles {\n    prod {\n      pkg_config \"zstd\"\n    }\n  }\n}\n",
    );

    let p = project.profiles.as_ref().unwrap().get("prod").unwrap();
    let compile = project.with_profile(Some(p)).compile.unwrap();
    assert_eq!(compile.pkg_config, Some(vec!["zstd".to_string()]));
  }

  #[test]
  fn with_profile_merges_output() {
    let project = parse(
      "project {\n  name t\n  language c\n  type library\n  output {\n    lib \"priv\"\n  }\n  profiles {\n    prod {\n      output {\n        name \"t.so\"\n      }\n    }\n  }\n}\n",
    );

    let p = project.profiles.as_ref().unwrap().get("prod").unwrap();
    let out = project.with_profile(Some(p)).output.unwrap();
    assert_eq!(out.lib.as_deref(), Some("priv"));
    assert_eq!(out.name.as_deref(), Some("t.so"));
  }

  #[test]
  fn slugify_collapses_separators() {
    assert_eq!(slugify("My Cool_Project!!"), "my-cool-project");
    assert_eq!(slugify("--a--b--"), "a-b");
    assert_eq!(slugify(""), "");
  }

  #[test]
  fn language_aliases() {
    assert!(matches!(
      Language::try_from("C".to_string()),
      Ok(Language::C)
    ));

    assert!(matches!(
      Language::try_from("c++".to_string()),
      Ok(Language::Cpp)
    ));

    assert!(matches!(
      Language::try_from("CPP".to_string()),
      Ok(Language::Cpp)
    ));

    assert!(Language::try_from("rust".to_string()).is_err());
  }

  #[test]
  fn test_runner_fields_parse() {
    let project = parse(
      "project {\n  name t\n  language c\n  type library\n  tests {\n    unit {\n      src \"tests/unit.c\"\n      runner \"qemu-aarch64\" \"-L\" \"{dir}\"\n      args \"--fast\"\n      env { FOO bar }\n      timeout 30\n      expected_status 3\n    }\n  }\n}\n",
    );

    let test = project.tests.as_ref().unwrap().named.get("unit").unwrap();
    assert_eq!(test.timeout, Some(30));
    assert_eq!(test.expected_status, Some(3));
    assert_eq!(
      test.env.as_ref().unwrap().get("FOO").map(String::as_str),
      Some("bar")
    );
  }

  #[test]
  fn project_type_and_linkage_parse() {
    assert_eq!(
      ProjectType::try_from("binary".to_string()).unwrap(),
      ProjectType::Binary
    );

    assert_eq!(
      ProjectType::try_from("Library".to_string()).unwrap(),
      ProjectType::Library
    );

    assert!(ProjectType::try_from("dynamic".to_string()).is_err());

    assert_eq!(
      Linkage::try_from("static".to_string()).unwrap(),
      Linkage::Static
    );

    assert_eq!(
      Linkage::try_from("Dynamic".to_string()).unwrap(),
      Linkage::Dynamic
    );

    assert!(Linkage::try_from("both".to_string()).is_err());
  }

  #[test]
  fn missing_link_defaults_to_dynamic() {
    let p = parse("project {\n  name t\n  language c\n  type binary\n}\n");
    assert_eq!(p.link, Linkage::Dynamic);
    assert!(!p.want_static());
  }

  #[test]
  fn missing_required_field_is_named() {
    for (src, field) in [
      ("project {\n  name t\n  language c\n}\n", "type"),
      ("project {\n  name t\n  type binary\n}\n", "language"),
      ("project {\n  language c\n  type binary\n}\n", "name"),
    ] {
      let err = Project::from_str(src).unwrap_err().to_string();
      assert!(
        err.contains(&format!("missing required field `{field}`")),
        "{err}"
      );
    }
  }

  #[test]
  fn old_two_token_type_errors() {
    let err = Project::from_str(
      "project {\n  name t\n  language c\n  type binary dynamic\n}\n",
    );

    assert!(err.is_err());
  }

  #[test]
  fn flags_list_filters_empty_and_parses_prefix() {
    assert_eq!(
      Flags::try_from(vec!["replace".into(), "-O2".into(), "".into()]).unwrap(),
      Flags::Replace(vec!["-O2".into(), "".into()])
    );

    assert_eq!(
      Flags::Append(vec!["-g".into(), "".into()]).list(),
      vec!["-g".to_string()]
    );

    assert_eq!(Flags::Append(vec![]).list(), Vec::<String>::new());
  }

  #[test]
  fn src_roots_default_and_custom() {
    assert_eq!(Compile::default().src_roots(), vec!["src".to_string()]);
    let c = Compile {
      src: Some(Flags::Append(vec!["lib".into(), "extra".into()])),
      ..Default::default()
    };

    assert_eq!(c.src_roots(), vec!["lib".to_string(), "extra".to_string()]);
  }

  #[test]
  fn with_profile_merges_and_overrides() {
    let project = parse(
      "project {\n  name t\n  language c\n  type library\n  compile {\n    standard c11\n    c_flags -Wall\n    src \"src\"\n  }\n  profiles {\n    test {\n      type binary\n      link static\n      c_flags replace \"-O2\"\n      src append \"extra\"\n    }\n  }\n}\n",
    );

    let p = project.profiles.as_ref().unwrap().get("test").unwrap();
    let eff = project.with_profile(Some(p));

    assert_eq!(eff.ty, ProjectType::Binary); // flipped
    assert!(eff.want_static()); // link overridden

    let compile = eff.compile.as_ref().unwrap();
    // replace wins
    assert_eq!(compile.c_flags, Some(Flags::Replace(vec!["-O2".into()])));
    // append merges onto base
    assert_eq!(
      compile.src_roots(),
      vec!["src".to_string(), "extra".to_string()]
    );

    // untouched base survives
    assert_eq!(compile.standard.as_deref(), Some("c11"));
  }

  #[test]
  fn export_all_is_profile_mergeable() {
    let project = parse(
      "project {\n  name t\n  language c\n  type library\n  compile {\n    export_all false\n  }\n  profiles {\n    prod {\n      export_all true\n    }\n  }\n}\n",
    );

    let p = project.profiles.as_ref().unwrap().get("prod").unwrap();
    let compile = project.with_profile(Some(p)).compile.unwrap();
    assert_eq!(compile.export_all, Some(true));
  }

  #[test]
  fn target_and_sysroot_are_profile_mergeable() {
    let project = parse(
      "project {\n  name t\n  language c\n  type library\n  compile {\n    target \"x86_64-linux-gnu\"\n  }\n  profiles {\n    arm {\n      target \"aarch64-linux-gnu\"\n      sysroot \"/opt/sysroot\"\n    }\n  }\n}\n",
    );

    let p = project.profiles.as_ref().unwrap().get("arm").unwrap();
    let compile = project.with_profile(Some(p)).compile.unwrap();
    assert_eq!(compile.target.as_deref(), Some("aarch64-linux-gnu"));
    assert_eq!(compile.sysroot.as_deref(), Some("/opt/sysroot"));
  }

  #[test]
  fn with_profile_none_is_identity() {
    let project =
      parse("project {\n  name t\n  language c\n  type library\n}\n");
    let eff = project.with_profile(None);
    assert_eq!(eff.ty, ProjectType::Library);
    assert_eq!(eff.name, "t");
  }

  #[test]
  fn project_flags_and_dependencies_merge() {
    let project = parse(
      "project {\n  name t\n  language c\n  type binary\n  dependencies {\n    a {\n      local \"../a\"\n    }\n  }\n  profiles {\n    x {\n      dependencies {\n        b {\n          local \"../b\"\n        }\n      }\n    }\n  }\n}\n",
    );

    let p = project.profiles.as_ref().unwrap().get("x").unwrap();
    let eff = project.with_profile(Some(p));
    let deps = eff.dependencies.as_ref().unwrap();
    assert!(deps.contains_key("a"));
    assert!(deps.contains_key("b"));
  }

  #[test]
  fn dependency_validate_rules() {
    let remote_only = Dependency {
      remote: Some(Remote::GitHub("o/r".into())),
      ..Default::default()
    };

    assert!(remote_only.validate().is_ok());
    let both = Dependency {
      remote: Some(Remote::GitHub("o/r".into())),
      local: Some("../x".into()),
      ..Default::default()
    };

    assert!(both.validate().is_err());

    let neither = Dependency::default();
    assert!(neither.validate().is_err());
    let local_transport = Dependency {
      local: Some("../x".into()),
      transport: Some(Transport::Ssh),
      ..Default::default()
    };

    assert!(local_transport.validate().is_err());
  }

  #[test]
  fn remote_transport_buildsystem_parse() {
    assert_eq!(
      Remote::try_from(vec!["github".into(), "o/r".into()]).unwrap(),
      Remote::GitHub("o/r".into())
    );

    assert!(Remote::try_from(vec!["github".into()]).is_err());
    assert!(Remote::try_from(vec!["gitlab".into(), "o/r".into()]).is_err());
    assert_eq!(
      Transport::try_from("HTTPS".to_string()).unwrap(),
      Transport::Https
    );

    assert!(Transport::try_from("ftp".to_string()).is_err());
    assert_eq!(
      BuildSystem::try_from(vec!["cmake".into(), "libx".into()]).unwrap(),
      BuildSystem::CMake(Some("libx".into()))
    );

    assert_eq!(
      BuildSystem::try_from(vec!["conjure".into()]).unwrap(),
      BuildSystem::Conjure(None)
    );

    assert_eq!(
      BuildSystem::try_from(vec!["just".into()]).unwrap(),
      BuildSystem::Just("build".into())
    );

    assert_eq!(
      BuildSystem::try_from(vec!["sh".into(), "-c".into(), "make".into()])
        .unwrap(),
      BuildSystem::Custom("sh -c make".into())
    );
  }

  #[test]
  fn arch_aliases() {
    assert_eq!(Arch::try_from("x86".to_string()).unwrap(), Arch::X86);
    assert_eq!(Arch::try_from("i686".to_string()).unwrap(), Arch::X86);
    assert_eq!(Arch::try_from("amd64".to_string()).unwrap(), Arch::X86_64);
    assert_eq!(Arch::try_from("AARCH64".to_string()).unwrap(), Arch::Arm64);
    assert!(Arch::try_from("mips".to_string()).is_err());
  }

  #[test]
  fn profile_arch_override() {
    let p = parse(
      "project {\n  name t\n  language c\n  type binary\n  compile {\n    arch x64\n  }\n  profiles {\n    x86 {\n      arch x86\n    }\n  }\n}\n",
    );

    let prof = p.profiles.as_ref().unwrap().get("x86").unwrap();
    assert_eq!(
      p.with_profile(Some(prof)).compile.unwrap().arch,
      Some(Arch::X86)
    );
  }

  #[test]
  fn output_symlink_bool_accepts_all_boolean_forms() {
    for (value, expected) in [
      ("#true", true),
      ("true", true),
      ("\"true\"", true),
      ("#false", false),
      ("false", false),
      ("\"false\"", false),
    ] {
      let src = format!(
        "project {{\n  name t\n  language c\n  type binary\n  output {{\n    symlink_binaries {value}\n  }}\n}}"
      );

      assert_eq!(
        parse(&src).output.unwrap().symlink_binaries,
        Some(expected),
        "{value}"
      );
    }

    let src = "project {\n  name t\n  language c\n  type binary\n  output {\n    bin \"out\"\n  }\n}";
    assert_eq!(parse(src).output.unwrap().symlink_binaries, None);
  }

  #[test]
  fn bare_bool_normalizer_skips_strings_and_comments() {
    let src = "a \"true\" b #\"false\"# c #true d .true e trueish f false";
    assert_eq!(
      normalize_bare_bools(src).as_ref(),
      "a \"true\" b #\"false\"# c #true d .true e trueish f #false"
    );

    let src = "project {\n  name t\n  language c\n  type binary\n  // true stays\n  /* false stays */\n  output {\n    bin \"true\"\n    symlink_binaries false\n  }\n}";
    let out = parse(src).output.unwrap();
    assert_eq!(out.bin.as_deref(), Some("true"));
    assert_eq!(out.symlink_binaries, Some(false));
  }

  #[test]
  fn unknown_fields_are_rejected() {
    for src in [
      "project {\n  name t\n  language c\n  type binary\n  mystery 1\n}",
      "project {\n  name t\n  language c\n  type binary\n  compile {\n    mystery 1\n  }\n}",
      "project {\n  name t\n  language c\n  type binary\n  profiles {\n    p {\n      mystery 1\n    }\n  }\n}",
      "project {\n  name t\n  language c\n  type binary\n  output {\n    symlink_binary #true\n  }\n}",
    ] {
      assert!(Project::from_str(src).is_err(), "should reject: {src}");
    }
  }

  #[test]
  fn profile_artifact_renames_the_artifact() {
    let p = parse(
      "project {\n  name t\n  language c\n  type library\n  link static\n  profiles {\n    debug {\n      artifact \"t-debug\"\n    }\n  }\n}",
    );

    let prof = p.profile("debug").unwrap().1;
    assert_eq!(p.with_profile(Some(prof)).artifact_name(), "t-debug");
    assert_eq!(p.artifact_name(), "t");
  }

  #[test]
  fn artifact_names_reject_path_separators() {
    let src = "project {\n  name t\n  language c\n  type binary\n  profiles {\n    debug {\n      artifact \"../oops\"\n    }\n  }\n}";
    assert!(Project::from_str(src).is_err());
  }

  #[test]
  fn profile_extends_folds_ancestors_in_order() {
    let p = parse(
      "project {\n  name t\n  language c\n  type binary\n  profiles {\n    base {\n      c_flags -DBASE\n    }\n    extra {\n      c_flags -DEXTRA\n    }\n    combo {\n      extends \"base\" \"extra\"\n      c_flags -DCOMBO\n    }\n  }\n}",
    );

    let combo = p.profile("combo").unwrap().1;
    assert_eq!(
      combo.c_flags.as_ref().unwrap().list(),
      vec!["-DBASE", "-DEXTRA", "-DCOMBO"]
    );
  }

  #[test]
  fn profile_extends_rejects_unknown_and_cycles() {
    let unknown = "project {\n  name t\n  language c\n  type binary\n  profiles {\n    a {\n      extends \"nope\"\n    }\n  }\n}";
    assert!(Project::from_str(unknown).is_err());

    let cycle = "project {\n  name t\n  language c\n  type binary\n  profiles {\n    a {\n      extends \"b\"\n    }\n    b {\n      extends \"a\"\n    }\n  }\n}";
    assert!(Project::from_str(cycle).is_err());
  }

  #[test]
  fn generate_pc_requires_private_accepts_one_or_many() {
    let one = parse(
      "project {\n  name t\n  language c\n  type library\n  link static\n  generate_pc {\n    requires_private \"zlib\"\n  }\n}",
    );

    assert_eq!(
      one
        .generate_pc
        .as_ref()
        .and_then(GeneratePc::options)
        .and_then(|o| o.requires_private.clone()),
      Some(vec!["zlib".to_string()])
    );

    let two = parse(
      "project {\n  name t\n  language c\n  type library\n  link static\n  generate_pc {\n    requires_private \"zlib\" \"harfbuzz\"\n  }\n}",
    );

    assert_eq!(
      two
        .generate_pc
        .as_ref()
        .and_then(GeneratePc::options)
        .and_then(|o| o.requires_private.clone()),
      Some(vec!["zlib".to_string(), "harfbuzz".to_string()])
    );
  }

  #[test]
  fn generate_pc_lists_merge_in_order_and_dedup() {
    let p = parse(
      "project {\n  name t\n  language c\n  type library\n  link static\n  generate_pc {\n    version \"1.0.0\"\n    cflags \"-DBASE\" \"-DDUP\"\n    requires_private \"zlib\"\n  }\n  profiles {\n    prod {\n      generate_pc {\n        version \"2.0.0\"\n        cflags \"-DDUP\" \"-DPROD\"\n        requires_private \"dep\" \"zlib\"\n      }\n    }\n  }\n}",
    );

    let (_, prof) = p.profile("prod").unwrap();
    let eff = p.with_profile(Some(prof));
    let o = eff
      .generate_pc
      .as_ref()
      .and_then(GeneratePc::options)
      .unwrap();

    assert_eq!(o.version.as_deref(), Some("2.0.0"));
    assert_eq!(
      o.cflags.clone(),
      Some(vec![
        "-DBASE".to_string(),
        "-DDUP".to_string(),
        "-DPROD".to_string()
      ])
    );

    assert_eq!(
      o.requires_private.clone(),
      Some(vec!["zlib".to_string(), "dep".to_string()])
    );
  }

  #[test]
  fn unquoted_eq_flags_are_rejected() {
    for src in [
      "project {\n  name t\n  language c\n  type binary\n  compile {\n    c_flags -DFOO=1\n  }\n}",
      "project {\n  name t\n  language c\n  type binary\n  profiles {\n    p {\n      ld_flags -fsanitize=address\n    }\n  }\n}",
      "project {\n  name t\n  language c\n  type binary\n  compile {\n    src a=b.c\n  }\n}",
    ] {
      assert!(Project::from_str(src).is_err(), "should reject: {src}");
    }
  }
}
