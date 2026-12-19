//! The top-level build orchestration for one project.
//!
//! [`build_ctx`] runs the stages in order - fingerprint check, dependency build,
//! compile, link - then records the fingerprint so an unchanged tree short-
//! circuits next time. [`build`] adds the multi-project layer: it builds the
//! root project, then every sibling, all sharing one invocation root so their
//! dependency caches and artifact trees are scoped together.
//!
//! Sibling projects are separate `conjure.kdl` files built in the same
//! invocation; they are not the same as `build: conjure` dependencies, which are
//! built by `deps.rs`.

/***********************************************************************/

use super::{
  compile::{self, CompileEntry},
  deps, fingerprint, incremental, link, lock, proj_parse,
  proj_parse::{
    BuildSystem, Compile, Dependency, Flags, Linkage, Output, Profile, Project,
    ProjectType, Test, merge_flags,
  },
  toolchain,
  ui::{self, StepStatus, Style, TestRow, Ui},
};
use miette::{IntoDiagnostic, Result};
use rayon::prelude::*;
use std::{
  collections::{BTreeSet, HashSet},
  ffi::OsString,
  fs,
  path::{Path, PathBuf},
  sync::atomic::{AtomicUsize, Ordering},
  time::{Duration, Instant},
};

/***********************************************************************/

/// Everything one project build needs: the project, where it lives, the shared
/// invocation root, the active profile, and whether to ignore the state file.
pub struct BuildCtx<'a> {
  pub project: &'a Project,
  pub dir: PathBuf,
  pub root: PathBuf,
  /// Selected profile *name*; resolved against `project`'s own profiles. A name
  /// the project does not define falls back to default (see `build_ctx`).
  pub profile: Option<&'a str>,
  pub record_state: bool,
  /// Dependency libraries already built by the caller. Test targets set this
  /// after one shared `build_deps` call so their parallel builds do no
  /// dependency work and touch no cache.
  pub prebuilt_deps: Option<&'a [PathBuf]>,
  /// Extra path component under `.conjure/build/obj/<profile>[/<target>]/`.
  /// Test targets set their name so parallel tests compiling a shared source
  /// get distinct objects instead of racing on one file.
  pub obj_namespace: Option<&'a str>,
  pub force: bool,
  pub threads: Option<usize>,
}

impl<'a> BuildCtx<'a> {
  /// The named profile if this project defines it, else `None` (default build).
  fn resolve(&self) -> Option<(&'a str, &'a Profile)> {
    self.profile.and_then(|name| self.project.profile(name))
  }

  /// The profile actually built: the named one if defined, else `"default"`.
  pub fn profile_name(&self) -> &str {
    self.resolve().map_or("default", |(name, _)| name)
  }
}

/// What `conjure test` was asked to do.
pub struct TestOpts<'a> {
  pub profile: Option<&'a str>,
  /// Positional names; empty means every test.
  pub names: &'a [String],
  pub skip: &'a [String],
  /// Total build-thread budget.
  pub threads: Option<usize>,
  /// Run concurrency; 1 unless asked otherwise.
  pub test_threads: usize,
  /// Build only. Cross targets and CI take this path.
  pub run: bool,
}

/// The path a project's build produces, used to invalidate the "nothing to do"
/// shortcut when the artifact has been deleted.
fn built_artifact(
  project: &Project,
  dir: &Path,
  root: &Path,
  profile_name: &str,
) -> PathBuf {
  let scoped = link::output_scoped(project, dir, root);
  if project.is_library() {
    link::library_path(project, root, profile_name, scoped)
  } else {
    link::binary_path(project, root, profile_name, scoped)
  }
}

/// Which objects to recompile and whether to relink, from the previous
/// fingerprint.
struct Plan {
  compile: Vec<usize>,
  link: bool,
}

/// Without compiler depfiles a header's dependents are unknown, so any changed
/// file that is not a compiled source (an include) - and any change to the
/// non-file inputs (flags, profile, deps) - invalidates every object.
fn plan_compile(
  previous: &str,
  current: &str,
  entries: &[(PathBuf, CompileEntry)],
  graph: &incremental::DepGraph,
  force: bool,
  artifact: &Path,
) -> Plan {
  let all: Vec<usize> = (0..entries.len()).collect();
  if force || previous.is_empty() {
    return Plan {
      compile: all,
      link: true,
    };
  }

  let (old_base, old_files) = fingerprint::split(previous);
  let (new_base, new_files) = fingerprint::split(current);
  let base_changed = old_base != new_base;

  let mut changed: BTreeSet<PathBuf> = BTreeSet::new();
  for (path, hash) in &new_files {
    if old_files.get(path) != Some(hash) {
      changed.insert(path.clone());
    }
  }
  for path in old_files.keys() {
    if !new_files.contains_key(path) {
      changed.insert(path.clone());
    }
  }

  let compile = if base_changed {
    all
  } else {
    entries
      .iter()
      .enumerate()
      .filter_map(|(i, (obj, entry))| {
        // No dep record yet (a new target, or a pre-depfile object) => rebuild.
        let dep_changed = graph
          .objects
          .get(obj)
          .is_none_or(|deps| deps.iter().any(|d| changed.contains(d)));
        (!obj.exists()
          || changed.contains(Path::new(entry.source()))
          || dep_changed)
          .then_some(i)
      })
      .collect()
  };

  let prev_objects: BTreeSet<&PathBuf> = graph.objects.keys().collect();
  let curr_objects: BTreeSet<&PathBuf> =
    entries.iter().map(|(obj, _)| obj).collect();

  let link = !compile.is_empty()
    || base_changed
    || prev_objects != curr_objects
    || !artifact.exists();

  Plan { compile, link }
}

/// Where the up-to-date marker lives. State is scoped per target: switching
/// targets in one tree must not read another target's marker.
fn state_path(build_dir: &Path, target: Option<&str>) -> PathBuf {
  match target {
    Some(target) => build_dir.join(target).join("state.kdl"),
    None => build_dir.join("state.kdl"),
  }
}

/// The project as the build sees it: the named profile folded in, with an
/// explicit thread count applied on top.
fn effective_project(ctx: &BuildCtx) -> Project {
  let mut project = ctx.project.with_profile(ctx.resolve().map(|(_, p)| p));
  if let Some(threads) = ctx.threads
    && let Some(compile) = project.compile.as_mut()
  {
    compile.threads = Some(threads);
  }

  project
}

/// Whether the recorded fingerprint and the artifact agree that nothing is left
/// to do.
///
/// `pkg_resolved` is false when pkg-config could not be resolved yet (a cold
/// tree whose search dirs live under unbuilt dependencies); the stored
/// fingerprint then lacks those cflags and cannot be trusted.
fn is_current(
  record_state: bool,
  force: bool,
  pkg_resolved: bool,
  previous: &str,
  fp: &str,
  artifact: &Path,
) -> bool {
  record_state && pkg_resolved && !force && previous == fp && artifact.exists()
}

/// Everything resolved before compiling: the effective project, the profile
/// folded into it, the paths and state that decide whether to run, and the
/// pkg-config flags known so far.
struct Prepared {
  project: Project,
  profile: String,
  state_file: PathBuf,
  artifact: PathBuf,
  previous: String,
  fp: String,
  cache: fingerprint::FileCache,
  commits: Vec<String>,
  /// `None` on a cold tree, where the search dirs do not exist yet.
  pkg: Option<(Vec<String>, Vec<String>)>,
}

impl Prepared {
  fn target(&self) -> Option<&str> {
    self
      .project
      .compile
      .as_ref()
      .and_then(|c| c.target.as_deref())
  }
}

fn commit_refs(commits: &[String]) -> Vec<&str> {
  commits.iter().map(String::as_str).collect()
}

/// Resolve the lockfile, the fingerprint and the artifact path for a build.
///
/// pkg-config cflags are compile inputs, so they belong in the fingerprint.
/// Their search dirs live under the deps, which a cold tree has not built yet:
/// resolve early for the fast path, and again for real after the dep build.
fn prepare(ctx: &BuildCtx, project: Project) -> Result<Prepared> {
  let profile = ctx.profile_name().to_string();
  let lock = lock::LockFile::load(ctx.dir.join("conjure.lock"))?;
  let commits: Vec<String> =
    lock.entries().values().map(|e| e.commit.clone()).collect();
  let mut cache = fingerprint::FileCache::load(&ctx.dir);

  let pkg = deps::resolve_pkg_config(&project, &ctx.dir, &ctx.root).ok();
  let early_cflags = pkg
    .as_ref()
    .map(|(cflags, _)| cflags.as_slice())
    .unwrap_or(&[]);

  let fp = fingerprint::fingerprint(
    &project,
    &ctx.dir,
    &profile,
    &commit_refs(&commits),
    early_cflags,
    &mut cache,
  )?;

  let build_dir = ctx.dir.join(".conjure/build");
  let target = project.compile.as_ref().and_then(|c| c.target.as_deref());
  let state_file = state_path(&build_dir, target);
  let previous = fs::read_to_string(&state_file).unwrap_or_default();
  let artifact = built_artifact(&project, &ctx.dir, &ctx.root, &profile);

  Ok(Prepared {
    project,
    profile,
    state_file,
    artifact,
    previous,
    fp,
    cache,
    commits,
    pkg,
  })
}

/// What the compile stage leaves for linking.
struct Built {
  objects: Vec<PathBuf>,
  link: bool,
  dep_libs: Vec<PathBuf>,
  pkg_libs: Vec<String>,
}

/// Build dependencies, resolve pkg-config for real, then compile the objects
/// the plan selected and fold their depfiles back into the fingerprint.
fn compile_phase(ui: &Ui, ctx: &BuildCtx, p: &mut Prepared) -> Result<Built> {
  let dep_libs = match ctx.prebuilt_deps {
    Some(libs) => libs.to_vec(),
    None => deps::build_deps(
      ui,
      &p.project,
      &ctx.dir,
      &ctx.root,
      ctx.profile,
      &mut p.cache,
    )?,
  };

  let (pkg_cflags, pkg_libs) = match p.pkg.take() {
    Some(resolved) => resolved,
    None => {
      let (cflags, libs) =
        deps::resolve_pkg_config(&p.project, &ctx.dir, &ctx.root)?;
      p.fp = fingerprint::fingerprint(
        &p.project,
        &ctx.dir,
        &p.profile,
        &commit_refs(&p.commits),
        &cflags,
        &mut p.cache,
      )?;
      (cflags, libs)
    }
  };

  let entries = compile::compile_entries(
    &ctx.dir,
    &ctx.root,
    &p.project,
    &p.profile,
    ctx.obj_namespace,
    pkg_cflags.clone(),
    true,
  )?;

  // Depfiles are per target for the same reason the objects are.
  let dep_scope = match p.target() {
    Some(target) => format!("{}/{target}", p.profile),
    None => p.profile.clone(),
  };
  let mut graph = incremental::DepGraph::load(&ctx.dir, &dep_scope);

  let plan =
    plan_compile(&p.previous, &p.fp, &entries, &graph, ctx.force, &p.artifact);
  let objects: Vec<PathBuf> =
    entries.iter().map(|(obj, _)| obj.clone()).collect();

  let compile = p
    .project
    .compile
    .as_ref()
    .ok_or_else(|| miette::miette!("No compile section in conjure.kdl"))?;

  let threads = compile.threads.unwrap_or_else(|| {
    std::thread::available_parallelism().map_or(1, |n| n.get())
  });

  let tc = toolchain::resolve(compile, &p.project.language)?;

  // Only the objects compiled this run wrote a depfile.
  let compiled: Vec<PathBuf> =
    plan.compile.iter().map(|&i| entries[i].0.clone()).collect();

  if !plan.compile.is_empty() {
    let selected: Vec<CompileEntry> = entries
      .into_iter()
      .enumerate()
      // `plan.compile` is ascending: `all` or an enumerate filter.
      .filter_map(|(i, (_, entry))| {
        plan.compile.binary_search(&i).is_ok().then_some(entry)
      })
      .collect();
    compile::compile(ui, &ctx.dir, selected, threads, tc.env())?;
  }

  if ctx.record_state && !compiled.is_empty() {
    let old_dep_files = graph.files();
    for obj in &compiled {
      let (depfile, _) = tc.depfile(&obj.display().to_string());
      if let Ok(text) = fs::read_to_string(&depfile) {
        graph.objects.insert(obj.clone(), tc.parse_depfile(&text));
        let _ = fs::remove_file(&depfile);
      }
    }

    let current: HashSet<&PathBuf> = objects.iter().collect();
    graph.objects.retain(|obj, _| current.contains(obj));
    graph.save(&ctx.dir, &dep_scope);

    let new_dep_files = graph.files();
    // Only the depfile block changed during the compile. Replacing it keeps
    // the earlier source and local-dependency hashes; fall back to a full
    // fingerprint when the old block cannot be located.
    p.fp = match fingerprint::replace_depfiles(
      &p.fp,
      &old_dep_files,
      &new_dep_files,
      &mut p.cache,
    )? {
      Some(replaced) => replaced,
      None => fingerprint::fingerprint(
        &p.project,
        &ctx.dir,
        &p.profile,
        &commit_refs(&p.commits),
        &pkg_cflags,
        &mut p.cache,
      )?,
    };

    p.cache.save(&ctx.dir);
  }

  Ok(Built {
    objects,
    link: plan.link,
    dep_libs,
    pkg_libs,
  })
}

fn link_phase(
  ui: &Ui,
  ctx: &BuildCtx,
  p: &Prepared,
  built: &Built,
  started: Instant,
) -> Result<()> {
  if !built.link {
    return Ok(());
  }

  let compile = p
    .project
    .compile
    .as_ref()
    .ok_or_else(|| miette::miette!("No compile section in conjure.kdl"))?;
  let ld_flags = compile
    .ld_flags
    .as_ref()
    .map(Flags::list)
    .unwrap_or_default();
  let inputs = link::LinkInputs {
    objects: &built.objects,
    libs: &built.dep_libs,
    extra_libs: &built.pkg_libs,
    ld_flags: &ld_flags,
    compile,
  };

  link::produce(
    ui, &p.project, &ctx.dir, &ctx.root, &p.profile, &inputs, started,
  )
}

/// Build one project: skip if current, else build deps, compile, link, and
/// record the fingerprint.
pub fn build_ctx(ctx: &BuildCtx, ui: &Ui) -> Result<PathBuf> {
  let started = Instant::now();
  if let Some(name) = ctx.profile
    && ctx.resolve().is_none()
  {
    ui.println(
      Some(&StepStatus::Info),
      format!(
        "{}: no `{name}` profile; building default",
        ctx.project.name
      ),
    )?;
  }

  let mut p = prepare(ctx, effective_project(ctx))?;
  if is_current(
    ctx.record_state,
    ctx.force,
    p.pkg.is_some(),
    &p.previous,
    &p.fp,
    &p.artifact,
  ) {
    ui.println(Some(&StepStatus::Info), "Nothing to do")?;
    return Ok(p.artifact);
  }

  // Only persist when the build continues. An up-to-date run changed no cache
  // entry, so rewriting fingerprint.kdl is pure churn.
  if ctx.record_state {
    p.cache.save(&ctx.dir);
  }

  let built = compile_phase(ui, ctx, &mut p)?;
  link_phase(ui, ctx, &p, &built, started)?;

  if ctx.record_state {
    let _ = fs::create_dir_all(p.state_file.parent().unwrap());
    let _ = fs::write(&p.state_file, &p.fp);
  }

  Ok(p.artifact)
}

fn test_profile(p: Profile) -> Profile {
  Profile {
    ty: None,
    link: None,
    src: None,
    tests: None,
    artifact: None,
    generate_pc: None,
    ..p.clone()
  }
}

pub fn test_project(
  parent: &Project,
  name: &str,
  test: &Test,
  profile: Option<&str>,
  util: Option<&Flags>,
) -> Result<Project> {
  let mut src = test.src.clone().ok_or_else(|| {
    miette::miette!(
      help = "Test `{name}` must have a `src` specified",
      "Test `{name}` has no `src`"
    )
  })?;
  // Shared helpers compile into each test binary rather than being linked, so
  // a test target stays self-contained.
  if let Some(util) = util {
    let mut list = Flags::list(&src);
    list.extend(util.list());
    src = Flags::Replace(list);
  }

  let mut compile = parent.compile.clone().unwrap_or_default();
  compile.src = Some(src);
  compile.include =
    merge_flags(compile.include.as_ref(), test.include.as_ref());
  compile.c_flags =
    merge_flags(compile.c_flags.as_ref(), test.c_flags.as_ref());
  compile.ld_flags =
    merge_flags(compile.ld_flags.as_ref(), test.ld_flags.as_ref());

  let mut dependencies = parent.dependencies.clone().unwrap_or_default();

  // A test links a library parent; a binary parent has nothing to link, so the
  // test stands alone and the parent is not built for it.
  if parent.is_library() {
    dependencies.insert(
      parent.name.clone(),
      Dependency {
        local: Some(".".into()),
        build: Some(BuildSystem::Conjure(None)),
        ..Default::default()
      },
    );
  }

  let profiles = parent.profiles.as_ref().map(|profiles| {
    let mut profiles = profiles.clone();
    if let Some(active) = profile
      && let Some(p) = profiles.get(active).cloned()
    {
      profiles.insert(active.to_string(), test_profile(p));
    }
    profiles
  });

  let output = parent.output.as_ref();
  let bin = output
    .and_then(|o| o.bin.clone())
    .unwrap_or_else(|| "bin".into());

  let output_bin = PathBuf::from(bin).join(name).display().to_string();

  Ok(Project {
    name: name.to_string(),
    language: parent.language.clone(),
    ty: ProjectType::Binary,
    link: Linkage::Dynamic,
    compile: Some(compile),
    profiles,
    dependencies: Some(dependencies),
    output: Some(Output {
      bin: Some(output_bin),
      lib: None,
      name: None,
      symlink_binaries: output.and_then(|o| o.symlink_binaries),
    }),
    ..Default::default()
  })
}

/// Build a project and all of its siblings under the current directory.
pub fn build(
  project: &Project,
  profile: Option<&str>,
  force: bool,
  siblings: bool,
  threads: Option<usize>,
  style: Style,
) -> Result<()> {
  let started = std::time::Instant::now();
  let cwd = std::env::current_dir().into_diagnostic()?;
  let ui = Ui::new(style);
  build_ctx(
    &BuildCtx {
      project,
      dir: cwd.clone(),
      root: cwd.clone(),
      profile,
      force,
      threads,
      record_state: true,
      prebuilt_deps: None,
      obj_namespace: None,
    },
    &ui,
  )?;

  if !siblings {
    return Ok(());
  }

  let mut built = 1;
  let mut failed: Vec<String> = Vec::new();
  if let Some(map) = &project.siblings {
    // HashMap iteration is nondeterministic; sort so multi-sibling runs are.
    let mut sibs: Vec<_> = map.iter().collect();
    sibs.sort_by(|a, b| a.1.path.cmp(&b.1.path));
    for (_, sib) in sibs {
      let sib_dir = cwd.join(&sib.path);
      let sib_project =
        proj_parse::Project::from_file(sib_dir.join("conjure.kdl"))?;
      let result = build_ctx(
        &BuildCtx {
          project: &sib_project,
          dir: sib_dir,
          root: cwd.clone(),
          profile, // same *name*; build_ctx resolves it per sibling
          force,
          threads,
          record_state: true,
          prebuilt_deps: None,
          obj_namespace: None,
        },
        &ui,
      );
      match result {
        Ok(_) => built += 1,
        Err(e) => {
          // The sibling's own steps already printed; this adds the failing
          // command and its context, then the loop carries on.
          ui.println(None, format!("{e:?}"))?;
          failed.push(sib_project.name);
        }
      }
    }
  }

  if built + failed.len() > 1 {
    let secs = ui::elapsed(style, started.elapsed());
    ui.println(None, format!("built {built} projects in {secs}"))?;
  }

  if !failed.is_empty() {
    return Err(miette::miette!(
      "{} sibling project(s) failed: {}",
      failed.len(),
      failed.join(", ")
    ));
  }

  Ok(())
}

/// The argv for one test: the runner with `{bin}`, `{dir}`, `{target}` and
/// `{sysroot}` substituted, the binary appended when the runner does not
/// mention `{bin}`, then its args. A target/sysroot placeholder the project
/// does not define is left in place rather than emptied.
fn test_argv(
  test: &Test,
  bin: &Path,
  dir: &Path,
  compile: Option<&Compile>,
) -> Vec<String> {
  let bin = bin.display().to_string();
  let dir = dir.display().to_string();
  let target = compile.and_then(|c| c.target.as_deref());
  let sysroot = compile.and_then(|c| c.sysroot.as_deref());
  let substitute = |arg: &String| {
    let mut arg = arg.replace("{bin}", &bin).replace("{dir}", &dir);
    if let Some(target) = target {
      arg = arg.replace("{target}", target);
    }
    if let Some(sysroot) = sysroot {
      arg = arg.replace("{sysroot}", sysroot);
    }
    arg
  };

  let runner = test.runner.as_ref().map(Flags::list).unwrap_or_default();
  let mut argv: Vec<String> = runner.iter().map(&substitute).collect();
  if !runner.iter().any(|arg| arg.contains("{bin}")) {
    argv.push(bin.clone());
  }

  if let Some(args) = test.args.as_ref() {
    argv.extend(Flags::list(args).iter().map(&substitute));
  }

  argv
}

/// The inherited environment plus the test's own `env` block.
fn test_env(test: &Test, lib_dir: Option<&Path>) -> Vec<(OsString, OsString)> {
  let mut env: Vec<(OsString, OsString)> = test
    .env
    .iter()
    .flatten()
    .map(|(k, v)| (k.as_str().into(), v.as_str().into()))
    .collect();
  // A test binary links the project's shared library from the output tree, and
  // the Windows loader searches neither that directory nor the dependency
  // output. Unix binaries carry the path in their own ELF headers.
  if cfg!(windows)
    && let Some(dir) = lib_dir
    && !env.iter().any(|(k, _)| k.to_str() == Some("PATH"))
  {
    let mut path = dir.as_os_str().to_os_string();
    if let Some(old) = std::env::var_os("PATH") {
      path.push(";");
      path.push(old);
    }
    env.push(("PATH".into(), path));
  }
  env
}

/// One selected test and the build phase's row. The run phase creates its own
/// rows, so this one reports only compilation. The project is built from the
/// test's own view of the manifest, so its `src`/`flags`/`env` are the test's.
struct Target<'a> {
  name: &'a str,
  test: &'a Test,
  project: Project,
  row: TestRow,
}

/// The tests `opts` selects, sorted by name. Empty `names` means all; `skip`
/// always removes.
fn select_tests<'a>(
  effective: &'a Project,
  opts: &TestOpts,
) -> Result<Vec<(&'a String, &'a Test)>> {
  let tests = effective
    .tests
    .as_ref()
    .filter(|t| !t.is_empty())
    .ok_or_else(|| miette::miette!("No `tests` in conjure.kdl"))?;

  for want in opts.names {
    miette::ensure!(tests.contains_key(want), "test `{want}` not found");
  }

  let mut selected: Vec<(&String, &Test)> = tests
    .iter()
    .filter(|(name, _)| {
      let wanted =
        opts.names.is_empty() || opts.names.iter().any(|n| n == *name);
      wanted && !opts.skip.iter().any(|n| n == *name)
    })
    .collect();
  selected.sort_by(|a, b| a.0.cmp(b.0));
  Ok(selected)
}

/// Build every target in one pool and advance the header as they finish.
/// `deps` were resolved once by the caller, so no target does dependency work
/// or touches the cache.
fn build_targets(
  ui: &Ui,
  overall: &TestRow,
  targets: &[Target],
  deps: &[PathBuf],
  opts: &TestOpts,
  cwd: &Path,
) -> Result<Vec<PathBuf>> {
  // `threads` is a total budget, not a per-target one: the outer loop and each
  // target's inner compile pool would otherwise multiply into `tests x cores`.
  let total = opts.threads.unwrap_or_else(|| {
    std::thread::available_parallelism().map_or(1, |n| n.get())
  });
  let count = targets.len().max(1);
  let pool = rayon::ThreadPoolBuilder::new()
    .num_threads(total.min(count))
    .build()
    .into_diagnostic()?;
  let per_test = (total / count).max(1);

  let done = AtomicUsize::new(0);
  pool.install(|| {
    targets
      .par_iter()
      .map(|target| {
        target.row.state("building");
        let result = build_ctx(
          &BuildCtx {
            project: &target.project,
            dir: cwd.to_path_buf(),
            root: cwd.to_path_buf(),
            profile: opts.profile,
            force: false,
            threads: Some(per_test),
            record_state: false,
            prebuilt_deps: Some(deps),
            obj_namespace: Some(target.name),
          },
          &ui.child(&target.row),
        );

        if result.is_err() {
          target.row.finish(&StepStatus::Failure);
        } else {
          target.row.state("built");
        }

        // Relaxed is enough: the count only labels the header.
        let seen = done.fetch_add(1, Ordering::Relaxed) + 1;
        overall.state(&format!("{seen}/{}", targets.len()));
        result
      })
      .collect::<Result<Vec<PathBuf>>>()
  })
}

/// The run phase's view of one batch: the UI its rows nest under, the width
/// they pad to, and the shared library directory and compile section a cross
/// target's runner placeholders need. The caller owns the UI so the rows stay
/// on screen for the run and go with it before the report.
struct RunPhase<'a> {
  ui: &'a Ui,
  width: usize,
  lib_dir: Option<&'a Path>,
  compile: Option<&'a Compile>,
}

/// Run each built test, in a pool sized by `--test-threads`. One by default:
/// C test binaries often share ports and files, so parallel runs are opt-in.
/// Returns each test with whether it missed its expected status.
fn run_targets<'a>(
  phase: &RunPhase<'_>,
  targets: &[Target<'a>],
  artifacts: &[PathBuf],
  opts: &TestOpts,
  cwd: &Path,
) -> Result<Vec<(&'a str, bool)>> {
  let pool = rayon::ThreadPoolBuilder::new()
    .num_threads(opts.test_threads.max(1))
    .build()
    .into_diagnostic()?;

  // Created in order, like the build rows, so the list does not reshuffle when
  // the pool starts.
  let rows: Vec<TestRow> = targets
    .iter()
    .map(|target| phase.ui.test_row(target.name, phase.width))
    .collect();

  let results = pool.install(|| {
    targets
      .par_iter()
      .zip(artifacts.par_iter())
      .zip(rows.par_iter())
      .map(|((target, artifact), row)| {
        let run_ui = phase.ui.child(row);
        row.state("running");
        let (outcome, output) = run_ui.run_capture(
          cwd,
          &test_argv(target.test, artifact, cwd, phase.compile),
          &test_env(target.test, phase.lib_dir),
          target.test.timeout.map(Duration::from_secs),
        );

        let failed = !outcome.success(target.test.expected_status.unwrap_or(0));
        row.state(if failed { "failed" } else { "done" });

        if failed {
          // The row carries the name, so the reason sits under it, tagged by
          // the same UI.
          let _ = run_ui.println(Some(&StepStatus::Info), outcome.describe());
        }
        // The test's own output is the test's, pass or fail; the tag says which
        // one produced it when runs overlap.
        for line in output.lines() {
          let _ = run_ui.println(None, line.to_string());
        }

        (target.name, failed)
      })
      .collect::<Vec<_>>()
  });
  Ok(results)
}

/// The summary line, then the recap when something failed. `header` is the run
/// group: it is resolved first, so the summary and recap are plain lines after
/// the group rather than rows inside it. `started` is the moment the build
/// began, so the time covers the build and the run.
fn report(
  ui: &Ui,
  header: &TestRow,
  results: &[(&str, bool)],
  started: Instant,
) -> Result<()> {
  let mut failed: Vec<&str> = results
    .iter()
    .filter(|(_, failed)| *failed)
    .map(|(name, _)| *name)
    .collect();

  // Rows finish in completion order; the summary is deterministic.
  failed.sort_unstable();
  let passed = results.len() - failed.len();
  let secs = ui::elapsed(ui.style(), started.elapsed());

  if failed.is_empty() {
    header.done(&StepStatus::Success);
    ui.println(
      Some(&StepStatus::Success),
      format!("test result: ok. {passed} passed ({secs})"),
    )?;
    return Ok(());
  }

  header.done(&StepStatus::Failure);
  ui.println(
    Some(&StepStatus::Failure),
    format!(
      "test result: FAILED. {passed} passed; {} failed ({secs})",
      failed.len()
    ),
  )?;

  // Its own line: a name on the summary would read as a second row.
  ui.println(None, format!("failed: {}", failed.join(", ")))?;
  Err(miette::miette!("{} test(s) failed", failed.len()))
}

/// Build every selected test, then run them unless `opts.run` is false.
///
/// A build failure aborts before anything runs; afterwards the exit status is
/// an error only when some test missed its expected status.
pub fn test(project: &Project, opts: &TestOpts, style: Style) -> Result<()> {
  let cwd = std::env::current_dir().into_diagnostic()?;
  let resolved = opts.profile.and_then(|name| project.profile(name));
  let mut effective = project.with_profile(resolved.map(|(_, p)| p));

  // Discovery is a manifest-load step on the base project, but `tests` merges
  // through profiles: a profile can add `tests_src` that was never discovered.
  compile::discover_tests(&mut effective, &cwd)?;
  let selected = select_tests(&effective, opts)?;

  let ui = Ui::new(style);
  let overall = ui.test_row("Building tests", 0);
  let started = Instant::now();

  // Shared test helpers from the effective manifest, not the raw one, so a
  // profile can extend them.
  let util = effective.tests.as_ref().and_then(|t| t.util.as_ref());
  let width = selected
    .iter()
    .map(|(name, _)| name.len())
    .max()
    .unwrap_or(0);
  let build_ui = ui.under(&overall);
  let targets: Vec<Target> = selected
    .iter()
    .map(|&(name, test)| {
      let project = test_project(&effective, name, test, opts.profile, util)?;
      Ok(Target {
        name: name.as_str(),
        test,
        project,
        row: build_ui.test_row(name, width),
      })
    })
    .collect::<Result<_>>()?;

  // A cross-built binary only runs here if the test says how to start it.
  // Guessing a host triple would turn a clear failure into a mystery.
  if opts.run
    && let Some(target) =
      effective.compile.as_ref().and_then(|c| c.target.as_deref())
    && targets.iter().any(|t| t.test.runner.is_none())
  {
    return Err(miette::miette!(
      help = "Add a `runner` to the test, or pass `--no-run` to only build",
      "target {target} cannot run on the host; set runner or pass --no-run"
    ));
  }

  overall.state(&format!("0/{}", targets.len()));

  // Every target links the same dependency set. Resolve it once here, under the
  // overall row, so the shared setup is not mistaken for one test's work:
  // `build_deps` builds the parent and writes the dep cache/lock, which must not
  // race with the target builds.
  let mut deps = Vec::new();
  if let Some(probe) = targets.first() {
    let mut dep_cache = fingerprint::FileCache::load(&cwd);
    let setup = ui.child(&overall);
    deps = deps::build_deps(
      &setup,
      &probe.project,
      &cwd,
      &cwd,
      opts.profile,
      &mut dep_cache,
    )?;
    dep_cache.save(&cwd);
  }

  // A failed build leaves nothing to run: the rows and header already say what
  // broke, so stop here rather than reporting a run that never happened.
  let artifacts = build_targets(&ui, &overall, &targets, &deps, opts, &cwd)
    .inspect_err(|_| overall.finish(&StepStatus::Failure))?;

  // The build group is transient: its rows leave with `build_ui` and the header
  // clears, so the run starts on a clean live region instead of stacking under
  // a finished build.
  drop(build_ui);
  overall.done(&StepStatus::Success);

  if !opts.run {
    return Ok(());
  }

  // Where the project's shared library lands; the test binary loads it at run
  // time, which only Windows needs help with. A binary project has none.
  let lib_dir = if effective.is_library() {
    link::library_path(
      &effective,
      &cwd,
      opts.profile.unwrap_or("default"),
      link::output_scoped(&effective, &cwd, &cwd),
    )
    .parent()
    .map(Path::to_path_buf)
  } else {
    None
  };

  let running = ui.test_row("Running tests", 0);
  let run_ui = ui.under(&running);
  let phase = RunPhase {
    ui: &run_ui,
    width,
    lib_dir: lib_dir.as_deref(),
    compile: effective.compile.as_ref(),
  };

  let results = run_targets(&phase, &targets, &artifacts, opts, &cwd)?;
  // The run group is transient too: dropping it removes the rows, and `report`
  // clears the header before printing the summary.
  drop(run_ui);
  report(&ui, &running, &results, started)
}

#[cfg(test)]
mod tests {
  use super::*;

  fn project() -> Project {
    Project::from_str(
      "project {\n  name t\n  language c\n  type binary\n  compile {\n    c_flags -DBASE\n  }\n  profiles {\n    debug {\n      c_flags -DDEBUG\n    }\n  }\n}",
    )
    .unwrap()
  }

  fn ctx<'a>(
    project: &'a Project,
    profile: Option<&'a str>,
    threads: Option<usize>,
  ) -> BuildCtx<'a> {
    BuildCtx {
      project,
      dir: PathBuf::from("."),
      root: PathBuf::from("."),
      profile,
      record_state: true,
      prebuilt_deps: None,
      obj_namespace: None,
      force: false,
      threads,
    }
  }

  #[test]
  fn effective_project_applies_profile_and_threads() {
    let project = project();

    let base = effective_project(&ctx(&project, None, None));
    let compile = base.compile.as_ref().unwrap();
    assert_eq!(compile.c_flags.as_ref().unwrap().list(), vec!["-DBASE"]);
    assert_eq!(compile.threads, None);

    let debug = effective_project(&ctx(&project, Some("debug"), Some(3)));
    let compile = debug.compile.as_ref().unwrap();
    assert_eq!(
      compile.c_flags.as_ref().unwrap().list(),
      vec!["-DBASE", "-DDEBUG"]
    );
    assert_eq!(compile.threads, Some(3));
  }

  #[test]
  fn unknown_profile_keeps_the_base_and_still_takes_threads() {
    let project = project();
    let p = effective_project(&ctx(&project, Some("nope"), Some(2)));
    let compile = p.compile.as_ref().unwrap();
    assert_eq!(compile.c_flags.as_ref().unwrap().list(), vec!["-DBASE"]);
    assert_eq!(compile.threads, Some(2));
  }

  #[test]
  fn state_file_is_scoped_per_target() {
    let dir = Path::new(".conjure/build");
    assert_eq!(
      state_path(dir, None),
      PathBuf::from(".conjure/build/state.kdl")
    );
    assert_eq!(
      state_path(dir, Some("aarch64-unknown-linux-gnu")),
      PathBuf::from(".conjure/build/aarch64-unknown-linux-gnu/state.kdl")
    );
  }

  #[test]
  fn is_current_needs_a_matching_fingerprint_and_an_artifact() {
    let artifact = Path::new("Cargo.toml");
    assert!(is_current(true, false, true, "a", "a", artifact));
    assert!(!is_current(true, false, true, "a", "b", artifact));
    assert!(!is_current(
      true,
      false,
      true,
      "a",
      "a",
      Path::new("no-such-artifact")
    ));
    assert!(!is_current(true, true, true, "a", "a", artifact));
    assert!(!is_current(false, false, true, "a", "a", artifact));
    assert!(!is_current(true, false, false, "a", "a", artifact));
  }
}
