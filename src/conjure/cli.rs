//! Command-line interface: argument parsing and the `handle_*` implementations
//! for every subcommand.
//!
//! The clap types at the top are the sole source of the CLI surface; each
//! subcommand's `handle_*` below does the work. Most subcommands operate on the
//! manifest in the current directory (`conjure.kdl`), while `conjure add`/`rm`
//! rewrite it through `edit`, and `conjure as` re-enters the CLI under an
//! active profile.

/***********************************************************************/

use super::{
  build, compile, git, lock, proj,
  proj_parse::{self, Project, slugify},
  show,
  ui::{self, StepStatus, Style, Ui},
};

use clap::{
  Args, CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum,
  builder::{Styles, styling::AnsiColor},
};

use miette::{IntoDiagnostic, Result};
use std::{env, fs, path::Path};
mod edit;
use self::edit::{
  build_project, created_summary, dependency_exists, edit_dependencies,
  remove_dependency,
};

/***********************************************************************/

const LONG_ABOUT: &str = r#"
Conjure, the modern build-tool for C and C++.
Made by h4rl, for everyone.
"#;

const HELP_TEMPLATE: &str = "{about}\n{usage-heading} {usage}\n\n{all-args}";

#[derive(Clone, ValueEnum, Default)]
enum Language {
  #[value(alias = "c")]
  #[default]
  C,
  #[value(alias = "c++")]
  Cpp,
}

impl std::fmt::Display for Language {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    match self {
      Language::C => write!(f, "C"),
      Language::Cpp => write!(f, "C++"),
    }
  }
}

#[derive(Clone, ValueEnum, Default)]
enum TypeType {
  #[value(alias = "binary")]
  #[default]
  Binary,
  #[value(alias = "library")]
  Library,
}

impl std::fmt::Display for TypeType {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    match self {
      TypeType::Binary => write!(f, "binary"),
      TypeType::Library => write!(f, "library"),
    }
  }
}

#[derive(Clone, ValueEnum, Default)]
enum LinkType {
  #[value(alias = "static")]
  Static,
  #[value(alias = "dynamic")]
  #[default]
  Dynamic,
}

impl std::fmt::Display for LinkType {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    match self {
      LinkType::Static => write!(f, "static"),
      LinkType::Dynamic => write!(f, "dynamic"),
    }
  }
}

#[derive(Clone, ValueEnum, Default)]
enum ArchType {
  #[value(alias = "native")]
  #[default]
  Native,
  #[value(alias = "x86")]
  X86,
  #[value(alias = "x64")]
  X64,
  #[value(alias = "arm64")]
  Arm64,
}

impl std::fmt::Display for ArchType {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    match self {
      ArchType::Native => write!(f, "native"),
      ArchType::X86 => write!(f, "x86"),
      ArchType::X64 => write!(f, "x64"),
      ArchType::Arm64 => write!(f, "arm64"),
    }
  }
}

#[derive(Clone, ValueEnum, Debug)]
enum Transport {
  #[value(alias = "ssh")]
  Ssh,
  #[value(alias = "https")]
  Https,
}

impl Transport {
  fn name(&self) -> &'static str {
    match self {
      Transport::Ssh => "ssh",
      Transport::Https => "https",
    }
  }
}

#[derive(Clone, ValueEnum)]
enum BuildSystem {
  #[value(alias = "make")]
  Make,
  #[value(alias = "cmake")]
  Cmake,
  #[value(alias = "autotools")]
  Autotools,
  #[value(alias = "meson")]
  Meson,
  #[value(alias = "ninja")]
  Ninja,
  #[value(alias = "xmake")]
  Xmake,
  #[value(alias = "just")]
  Just,
}

impl BuildSystem {
  fn name(&self) -> &'static str {
    match self {
      BuildSystem::Make => "make",
      BuildSystem::Cmake => "cmake",
      BuildSystem::Autotools => "autotools",
      BuildSystem::Meson => "meson",
      BuildSystem::Ninja => "ninja",
      BuildSystem::Xmake => "xmake",
      BuildSystem::Just => "just",
    }
  }
}

#[derive(Clone, ValueEnum)]
enum LocalOrRemote {
  #[value(alias = "local")]
  Local,
  #[value(alias = "codeberg")]
  Codeberg,
  #[value(alias = "github")]
  Github,
  #[value(alias = "bitbucket")]
  Bitbucket,
  #[value(alias = "git")]
  Git,
}

impl LocalOrRemote {
  fn name(&self) -> &'static str {
    match self {
      LocalOrRemote::Local => "local",
      LocalOrRemote::Codeberg => "codeberg",
      LocalOrRemote::Github => "github",
      LocalOrRemote::Bitbucket => "bitbucket",
      LocalOrRemote::Git => "git",
    }
  }
}

#[derive(Args)]
struct NewArgs {
  /// Name of the project
  name: String,

  /// Language of the project
  #[arg(long, short = 'l', value_enum)]
  language: Option<Language>,

  /// Which C/C++ standard to use
  #[arg(long, short = 's')]
  standard: Option<String>,

  /// Compile type of the project
  #[arg(long = "type", value_enum)]
  ty: Option<TypeType>,

  /// Link type of the project
  #[arg(long, value_enum)]
  link: Option<LinkType>,

  /// Force the creation of the project
  #[arg(long)]
  force: bool,

  /// Target architecture
  #[arg(long, short = 'a', value_enum)]
  arch: Option<ArchType>,
}

#[derive(Args)]
struct InitArgs {
  /// Name of the project, if not provided, the current directory's name will be used
  #[arg(long, short = 'n')]
  name: Option<String>,

  /// Language of the project
  #[arg(long, short = 'l', value_enum)]
  language: Option<Language>,

  /// Which C/C++ standard to use
  #[arg(long, short = 's')]
  standard: Option<String>,

  /// Compile type of the project
  #[arg(long = "type", value_enum)]
  ty: Option<TypeType>,

  /// Link type of the project
  #[arg(long, value_enum)]
  link: Option<LinkType>,

  /// Force the creation of the project
  #[arg(long)]
  force: bool,

  /// Target architecture
  #[arg(long, short = 'a', value_enum)]
  arch: Option<ArchType>,
}

#[derive(Args)]
struct AddArgs {
  /// The type of dependency
  local_or_remote: LocalOrRemote,

  /// Path or URL of the dependency
  path_or_url: String,

  /// Build system to use for the dependency
  build: Option<BuildSystem>,

  /// Transport to use for getting the dependency
  #[arg(long, value_enum)]
  transport: Option<Transport>,

  /// Tag, branch, or commit to pin
  #[arg(long, short = 'r')]
  r#ref: Option<String>,

  /// Force the addition of the dependency
  #[arg(long)]
  force: bool,
}

#[derive(Args)]
struct RemoveArgs {
  /// Dependency to remove
  name: String,
}

#[derive(Args)]
struct UpdateArgs {
  /// Dependency to update
  name: Option<String>,
}

#[derive(Args)]
struct BuildArgs {
  /// Build profile to use
  #[arg(long, short = 'p')]
  profile: Option<String>,

  /// Force a build even if nothing has changed
  #[arg(long, short = 'f')]
  force: bool,

  #[arg(long, short = 's')]
  no_siblings: bool,

  #[arg(long, short = 'j', alias = "jobs")]
  threads: Option<usize>,
}

#[derive(Args)]
struct CompileCommandsArgs {
  /// Profile to use for making the compile_commands.json
  #[arg(long, short = 'p')]
  profile: Option<String>,

  /// Don't build siblings
  #[arg(long, short = 's')]
  no_siblings: bool,
}

#[derive(Args)]
struct AsArgs {
  /// Profile to use for the subcommand
  profile: String,
  #[command(subcommand)]
  subcommand: AsCommands,
}

#[derive(Args)]
struct TestArgs {
  /// Names of the tests to build and run (If empty, all tests)
  names: Vec<String>,

  /// Profile to use for building the tests
  #[arg(long, short = 'p')]
  profile: Option<String>,

  /// Threads to use for building the tests
  #[arg(long, short = 'j', alias = "jobs")]
  threads: Option<usize>,

  /// Build the tests without running them
  #[arg(long, alias = "build-only")]
  no_run: bool,

  /// Names of the tests to skip
  #[arg(long)]
  skip: Vec<String>,

  /// Threads to use for running the tests
  #[arg(long, default_value_t = 1)]
  test_threads: usize,
}

/// Subcommands `conjure as` forwards to. Mirrors [`Commands`] minus `As`:
/// nesting `As` would recurse clap's help tree forever.
#[derive(Subcommand)]
enum AsCommands {
  /// Create a new Conjure project
  New(NewArgs),

  /// Initialize a Conjure project in the current directory
  Init(InitArgs),

  /// Add a dependency to the project
  Add(AddArgs),

  /// Remove a dependency from the project
  #[command(alias = "remove")]
  Rm(RemoveArgs),

  /// Lock the project's dependencies
  Lock,

  /// Update the project's dependencies, and recache them.
  Update(UpdateArgs),

  /// Build the project
  Build(BuildArgs),

  /// Generate a compile_commands.json for clangd
  #[command(name = "compile-commands")]
  Compile(CompileCommandsArgs),

  /// List available tests after applying the active profile and discovery
  Tests,

  /// Build the project's tests and run them
  Test(TestArgs),
}

#[derive(Subcommand)]
enum Commands {
  /// Create a new Conjure project
  New(NewArgs),

  /// Initialize a Conjure project in the current directory
  Init(InitArgs),

  /// Add a dependency to the project
  Add(AddArgs),

  /// Remove a dependency from the project
  #[command(alias = "remove")]
  Rm(RemoveArgs),

  /// Lock the project's dependencies
  Lock,

  /// Update the project's dependencies, and recache them.
  Update(UpdateArgs),

  /// Build the project
  Build(BuildArgs),

  /// Generate a compile_commands.json for clangd
  #[command(name = "compile-commands")]
  Compile(CompileCommandsArgs),

  /// List profiles, or show the effective project for one
  #[command(alias = "profile")]
  Profiles {
    /// Profile to inspect; omit to list profiles
    name: Option<String>,
  },

  /// List available tests after applying a profile and discovery
  Tests {
    /// Profile to use when listing tests
    #[arg(long, short = 'p')]
    profile: Option<String>,
  },

  /// Run a subcommand as a specific profile
  As(AsArgs),

  /// Build the project's tests and run them
  Test(TestArgs),
}

impl From<AsCommands> for Commands {
  fn from(cmd: AsCommands) -> Self {
    match cmd {
      AsCommands::New(args) => Commands::New(args),
      AsCommands::Init(args) => Commands::Init(args),
      AsCommands::Add(args) => Commands::Add(args),
      AsCommands::Rm(args) => Commands::Rm(args),
      AsCommands::Lock => Commands::Lock,
      AsCommands::Update(args) => Commands::Update(args),
      AsCommands::Build(args) => Commands::Build(args),
      AsCommands::Compile(args) => Commands::Compile(args),
      AsCommands::Tests => Commands::Tests { profile: None },
      AsCommands::Test(args) => Commands::Test(args),
    }
  }
}

fn styles() -> Styles {
  Styles::styled()
    .header(AnsiColor::Green.on_default().bold())
    .usage(AnsiColor::Green.on_default().bold())
    .literal(AnsiColor::BrightBlue.on_default())
    .placeholder(AnsiColor::BrightCyan.on_default())
}

#[derive(Parser)]
#[command(version, about, long_about = Some(LONG_ABOUT), help_template = HELP_TEMPLATE)]
#[command(propagate_version = true)]
#[command(styles = styles())]
struct Cli {
  #[command(subcommand)]
  command: Commands,

  /// Increase verbosity (-v: echo commands, -vv: also their environment)
  #[arg(long, short = 'v', action = clap::ArgAction::Count, global = true)]
  verbose: u8,

  /// Print one line per step instead of a live progress display
  #[arg(long, global = true)]
  no_progress: bool,
}

/// Best-effort build-system detection for an added dependency, by marker file.
fn guess_build_system(dir: &Path) -> Option<BuildSystem> {
  for (marker, system) in [
    ("CMakeLists.txt", BuildSystem::Cmake),
    ("meson.build", BuildSystem::Meson),
    ("configure.ac", BuildSystem::Autotools),
    ("configure", BuildSystem::Autotools),
    ("GNUmakefile", BuildSystem::Make),
    ("makefile", BuildSystem::Make),
    ("justfile", BuildSystem::Just),
    ("Justfile", BuildSystem::Just),
    ("Makefile", BuildSystem::Make),
    ("xmake.lua", BuildSystem::Xmake),
    ("build.ninja", BuildSystem::Ninja),
  ] {
    if dir.join(marker).exists() {
      return Some(system);
    }
  }

  None
}

/// Clone (or reuse) a remote dependency and record its resolved commit in the
/// lockfile. `fetch` selects `conjure update`'s always-refetch behavior.
fn lock_remote(
  ui: &Ui,
  lock: &mut lock::LockFile,
  name: &str,
  dep: &proj_parse::Dependency,
  fetch: bool,
) -> Result<()> {
  let remote = dep.remote.as_ref().ok_or_else(|| {
    miette::miette!("Dependency `{name}` is local; nothing to lock")
  })?;

  let (host, path) = match remote {
    proj_parse::Remote::Codeberg(p) => ("codeberg", p),
    proj_parse::Remote::GitHub(p) => ("github", p),
    proj_parse::Remote::BitBucket(p) => ("bitbucket", p),
    proj_parse::Remote::Git(p) => ("git", p),
  };

  let t = match dep.transport {
    Some(proj_parse::Transport::Ssh) | None => "ssh",
    Some(proj_parse::Transport::Https) => "https",
  };

  let dir = if fetch {
    git::clone_remote(Some(ui), host, path, t, name)?
  } else {
    git::ensure_cloned(Some(ui), &git::remote_url(host, path, t), name)?
  };

  if let Some(r) = &dep.r#ref {
    git::checkout(&dir, r)?;
  }

  let commit = git::resolve_head(&dir)?;
  let r#ref = git::head_ref(&dir)?;
  git::checkout(&dir, &commit)?;

  lock.lock(name, Some(remote.clone()), dep.transport, r#ref, commit);
  Ok(())
}

/// Whether the current manifest declares any profiles (used to hide the `as`
/// subcommand when it would be useless).
fn has_profiles() -> bool {
  Project::find_root()
    .and_then(|root| Project::from_file(root.join("conjure.kdl")).ok())
    .and_then(|p| p.profiles)
    .is_some_and(|p| !p.is_empty())
}

fn handle_new(args: &NewArgs, style: Style) -> Result<()> {
  let proj_path = Path::new(".").join(slugify(&args.name));
  let ui = Ui::new(style);
  if proj_path.is_dir() {
    miette::ensure!(
      args.force,
      miette::miette!(
        help = "Use --force to overwrite the project",
        "Project `{}` already exists",
        args.name
      )
    );
  }

  let format = created_summary(
    &args.name,
    args.language.clone(),
    args.standard.clone(),
    args.ty.clone(),
    args.link.clone(),
    args.arch.clone(),
  );

  proj::make_proj(
    proj_path,
    build_project(
      args.name.clone(),
      args.language.clone(),
      args.standard.clone(),
      args.ty.clone(),
      args.link.clone(),
      args.arch.clone(),
    ),
  )?;

  ui.println(Some(&StepStatus::Success), format)?;
  Ok(())
}

fn handle_init(args: &InitArgs, style: Style) -> Result<()> {
  let proj_path = Path::new(".");
  let ui = Ui::new(style);
  let proj_name = args.name.clone().unwrap_or_else(|| {
    env::current_dir()
      .ok()
      .and_then(|p| p.file_name().map(|s| s.to_string_lossy().to_string()))
      .unwrap_or_default()
  });

  if proj_path.join("conjure.kdl").exists() {
    miette::ensure!(
      args.force,
      miette::miette!(
        help = "Use --force to overwrite the project",
        "Project `{proj_name}` already exists"
      )
    );
  }

  let format = created_summary(
    &proj_name,
    args.language.clone(),
    args.standard.clone(),
    args.ty.clone(),
    args.link.clone(),
    args.arch.clone(),
  );

  proj::make_proj(
    proj_path,
    build_project(
      proj_name,
      args.language.clone(),
      args.standard.clone(),
      args.ty.clone(),
      args.link.clone(),
      args.arch.clone(),
    ),
  )?;

  ui.println(Some(&StepStatus::Success), format)?;
  Ok(())
}

fn handle_add(args: &AddArgs, style: Style) -> Result<()> {
  let name = args
    .path_or_url
    .rsplit('/')
    .next()
    .unwrap_or(&args.path_or_url)
    .to_string();

  miette::ensure!(
    args.force || !dependency_exists(&name)?,
    miette::miette!(
      help = "Use --force to replace the dependency",
      "Dependency `{name}` already exists"
    )
  );

  let transport = args.transport.clone().unwrap_or(Transport::Ssh);
  let ui = Ui::new(style);

  let (dir, build, transport_name) = match &args.local_or_remote {
    LocalOrRemote::Local => (None, None, None),
    host => {
      let host_name = host.name();
      let t = transport.name().to_string();
      let dir =
        git::clone_remote(Some(&ui), host_name, &args.path_or_url, &t, &name)?;

      let build = args
        .build
        .as_ref()
        .map(|b| b.name().to_string())
        .or_else(|| guess_build_system(&dir).map(|b| b.name().to_string()));

      (Some(dir), build, Some(t))
    }
  };

  edit_dependencies(args, &name, build, transport_name.clone())?;

  if let Some(dir) = dir {
    if let Some(r) = &args.r#ref {
      git::checkout(&dir, r)?;
    }

    let commit = git::resolve_head(&dir)?;
    let r#ref = git::head_ref(&dir)?.or_else(|| args.r#ref.clone());
    let remote = Some(match &args.local_or_remote {
      LocalOrRemote::Codeberg => {
        proj_parse::Remote::Codeberg(args.path_or_url.clone())
      }

      LocalOrRemote::Github => {
        proj_parse::Remote::GitHub(args.path_or_url.clone())
      }

      LocalOrRemote::Bitbucket => {
        proj_parse::Remote::BitBucket(args.path_or_url.clone())
      }

      LocalOrRemote::Git => proj_parse::Remote::Git(args.path_or_url.clone()),
      LocalOrRemote::Local => unreachable!(),
    });

    let transport = transport_name
      .map(|s| {
        proj_parse::Transport::try_from(s).map_err(|e| miette::miette!(e))
      })
      .transpose()?;

    let mut lock = lock::LockFile::load("conjure.lock")?;
    lock.lock(&name, remote, transport, r#ref, commit);
    lock.save("conjure.lock")?;
  }

  ui.println(
    Some(&StepStatus::Success),
    format!("Added dependency `{name}`"),
  )?;

  Ok(())
}

fn handle_remove(args: &RemoveArgs, style: Style) -> Result<()> {
  remove_dependency(&args.name)?;

  if Path::new("conjure.lock").exists() {
    let mut lock = lock::LockFile::load("conjure.lock")?;
    lock.unlock(&args.name);
    lock.save("conjure.lock")?;
  }

  let dir = git::cache_dir().join(&args.name);
  if dir.is_dir() {
    fs::remove_dir_all(dir).into_diagnostic()?;
  }

  Ui::new(style).println(
    Some(&StepStatus::Success),
    format!("Removed dependency `{}`", args.name),
  )
}

fn handle_lock(style: Style) -> Result<()> {
  let project = proj_parse::Project::from_file("conjure.kdl")?;
  let mut lock = lock::LockFile::load("conjure.lock")?;
  let ui = Ui::new(style);
  let mut deps_list: Vec<String> = vec![];

  lock.retain(|name| {
    project
      .dependencies
      .as_ref()
      .is_some_and(|deps| deps.contains_key(name))
  });

  if let Some(deps) = &project.dependencies {
    for (name, dep) in deps.iter().filter(|(_, d)| d.remote.is_some()) {
      deps_list.push(name.clone());
      ui.wrap(format!("Locking {name}"), || {
        lock_remote(&ui, &mut lock, name, dep, false)
      })?;
    }
  } else {
    ui.println(Some(&StepStatus::Failure), "No dependencies to lock")?;
    return Ok(());
  }

  lock.save("conjure.lock")?;
  ui.println(
    Some(&StepStatus::Success),
    format!("Locked dependencies {}", deps_list.join(", ")),
  )?;

  Ok(())
}

fn handle_update(args: &UpdateArgs, style: Style) -> Result<()> {
  let project = proj_parse::Project::from_file("conjure.kdl")?;
  let mut lock = lock::LockFile::load("conjure.lock")?;
  let ui = Ui::new(style);

  let names: Vec<String> = lock
    .entries()
    .keys()
    .filter(|name| args.name.as_ref().is_none_or(|want| want == *name))
    .cloned()
    .collect();

  miette::ensure!(
    !names.is_empty(),
    miette::miette!(
      help = "Try to run `conjure lock` to lock the dependencies",
      "Dependencies are not locked"
    )
  );

  for name in names {
    let dep = project
      .dependencies
      .as_ref()
      .and_then(|d| d.get(&name))
      .ok_or_else(|| {
        miette::miette!("dependency `{name}` not found in conjure.kdl")
      })?;
    ui.wrap(format!("updating {name}"), || {
      lock_remote(&ui, &mut lock, &name, dep, true)
    })?;
  }

  lock.save("conjure.lock")?;
  ui.println(Some(&StepStatus::Success), "lockfile updated")?;
  Ok(())
}

fn handle_build(args: &BuildArgs, style: Style) -> Result<()> {
  let project = Project::from_file("conjure.kdl")?;
  let profile = args
    .profile
    .clone()
    .or_else(|| std::env::var("CONJURE_PROFILE").ok());

  if let Some(name) = profile.as_deref() {
    resolve_profile(&project, name)?;
  }

  build::build(
    &project,
    profile.as_deref(),
    args.force,
    !args.no_siblings,
    args.threads,
    style,
  )
}

fn handle_test(args: &TestArgs, style: Style) -> Result<()> {
  let project = Project::from_file("conjure.kdl")?;
  let profile = args
    .profile
    .clone()
    .or_else(|| std::env::var("CONJURE_PROFILE").ok());

  if let Some(name) = profile.as_deref() {
    resolve_profile(&project, name)?;
  }

  build::test(
    &project,
    &build::TestOpts {
      profile: profile.as_deref(),
      names: &args.names,
      skip: &args.skip,
      threads: args.threads,
      test_threads: args.test_threads,
      run: !args.no_run,
    },
    style,
  )
}

fn handle_compile_commands(
  args: &CompileCommandsArgs,
  style: Style,
) -> Result<()> {
  let project = Project::from_file("conjure.kdl")?;
  let ui = Ui::new(style);

  let profile = args
    .profile
    .clone()
    .or_else(|| std::env::var("CONJURE_PROFILE").ok());

  if let Some(name) = profile.as_deref() {
    resolve_profile(&project, name)?;
  }

  compile::compile_commands(&project, profile.as_deref(), !args.no_siblings)?;
  ui.println(
    Some(&StepStatus::Success),
    "Generated compile_commands.json",
  )?;

  Ok(())
}

/// Levenshtein distance, used for small typo suggestions. Callers pass
/// lowercase strings; candidate length is small, so the full table is fine.
fn edit_distance(a: &str, b: &str) -> usize {
  let b: Vec<char> = b.chars().collect();
  let mut prev: Vec<usize> = (0..=b.len()).collect();
  for (i, ca) in a.chars().enumerate() {
    let mut cur = vec![i + 1];
    for (j, cb) in b.iter().enumerate() {
      let cost = usize::from(ca != *cb);
      cur.push((prev[j + 1] + 1).min(cur[j] + 1).min(prev[j] + cost));
    }

    prev = cur;
  }

  prev[b.len()]
}

/// Closest candidate within a small edit distance, or `None` when no name is
/// plausibly a typo of the input.
fn closest<'a>(input: &str, candidates: &[&'a str]) -> Option<&'a str> {
  let lower = input.to_lowercase();
  candidates
    .iter()
    .map(|c| (edit_distance(&lower, &c.to_lowercase()), *c))
    .filter(|(d, c)| *d <= (c.chars().count() / 3).max(1))
    .min_by_key(|(d, _)| *d)
    .map(|(_, c)| c)
}

/// Validate a profile name against the manifest, suggesting a close match and
/// otherwise listing what is available.
fn resolve_profile<'a>(
  project: &'a Project,
  name: &str,
) -> Result<&'a proj_parse::Profile> {
  let Some(profiles) = project.profiles.as_ref().filter(|p| !p.is_empty())
  else {
    return Err(miette::miette!("no profiles in conjure.kdl"));
  };

  if let Some(p) = profiles.get(name) {
    return Ok(p);
  }

  let mut names: Vec<&str> = profiles.keys().map(String::as_str).collect();
  names.sort_unstable();
  Err(match closest(name, &names) {
    Some(hit) => {
      miette::miette!("profile `{name}` not found; did you mean `{hit}`?")
    }

    None => miette::miette!(
      "profile `{name}` not found; available: {}",
      names.join(", ")
    ),
  })
}

fn handle_profiles(name: Option<&str>) -> Result<()> {
  let project = Project::from_file("conjure.kdl")?;
  match name {
    None => show::list_profiles(&project),
    Some(name) => {
      let profile = resolve_profile(&project, name)?;
      show::profile_overview(&project, name, profile, Path::new(""))?;
    }
  }
  Ok(())
}

fn handle_tests(profile: Option<&str>) -> Result<()> {
  let project = Project::from_file("conjure.kdl")?;
  let env_profile = env::var("CONJURE_PROFILE").ok();
  let name = profile.or(env_profile.as_deref());
  let resolved = match name {
    Some(name) => Some((name, resolve_profile(&project, name)?)),
    None => None,
  };

  show::list_tests(&project, resolved, Path::new(""))
}

/// Re-enter the CLI with `CONJURE_PROFILE` set, so the wrapped subcommand runs
/// under `args.profile`. The profile must exist; `CONJURE_PROFILE` is how the
/// subcommand's `handle_*` will see it.
fn handle_as(args: AsArgs, style: Style) -> Result<()> {
  let project = Project::from_file("conjure.kdl")?;
  resolve_profile(&project, &args.profile)?;

  unsafe {
    std::env::set_var("CONJURE_PROFILE", &args.profile);
  }

  run_command(&args.subcommand.into(), style)
}

fn run_command(cmd: &Commands, style: Style) -> Result<()> {
  match cmd {
    Commands::New(args) => handle_new(args, style)?,
    Commands::Init(args) => handle_init(args, style)?,
    Commands::Add(args) => handle_add(args, style)?,
    Commands::Rm(args) => handle_remove(args, style)?,
    Commands::Lock => handle_lock(style)?,
    Commands::Update(args) => handle_update(args, style)?,
    Commands::Build(args) => handle_build(args, style)?,
    Commands::Compile(args) => handle_compile_commands(args, style)?,
    Commands::Profiles { name } => handle_profiles(name.as_deref())?,
    Commands::Tests { profile } => handle_tests(profile.as_deref())?,
    Commands::Test(args) => handle_test(args, style)?,
    Commands::As(_) => unreachable!(),
  }

  Ok(())
}

fn parse_cli() -> Cli {
  let mut cmd = Cli::command();
  if !has_profiles() {
    cmd = cmd.mut_subcommand("as", |c| c.hide(true));
  }

  let matches = cmd.get_matches();
  Cli::from_arg_matches(&matches).unwrap_or_else(|e| e.exit())
}

/// CLI entry point.
pub fn run() -> Result<(), miette::Error> {
  let cli = parse_cli();
  ui::set_verbose(cli.verbose);
  let style = Style::detect(!cli.no_progress);

  // Commands against an existing project run from its root, found in an
  // ancestor when invoked from a subdirectory. `new`/`init` create in the cwd.
  if !matches!(&cli.command, Commands::New(_) | Commands::Init(_))
    && let Some(root) = proj_parse::Project::find_root()
  {
    std::env::set_current_dir(&root).into_diagnostic()?;
  }

  match cli.command {
    Commands::As(args) => handle_as(args, style),
    cmd => run_command(&cmd, style),
  }
}
