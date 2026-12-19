//! Read-only inspection output for `conjure profiles` and `conjure tests`.

use super::{
  compile,
  proj_parse::{
    Arch, Compile, Dependency, Flags, GeneratePc, Language, Linkage, Profile,
    Project, ProjectType, Remote, Test, Transport,
  },
};

use miette::Result;
use std::path::Path;

/***********************************************************************/

fn language_name(language: &Language) -> &'static str {
  match language {
    Language::C => "c",
    Language::Cpp => "c++",
  }
}

fn type_name(ty: ProjectType) -> &'static str {
  match ty {
    ProjectType::Binary => "binary",
    ProjectType::Library => "library",
  }
}

fn link_name(link: Linkage) -> &'static str {
  match link {
    Linkage::Dynamic => "dynamic",
    Linkage::Static => "static",
  }
}

fn arch_name(arch: Arch) -> &'static str {
  match arch {
    Arch::Native => "native",
    Arch::X86 => "x86",
    Arch::X86_64 => "x86_64",
    Arch::Arm64 => "arm64",
  }
}

fn flag_list(flags: Option<&Flags>) -> Vec<String> {
  flags.map(Flags::list).unwrap_or_default()
}

fn print_flags(label: &str, values: Vec<String>) {
  if !values.is_empty() {
    println!("  {label}: {}", values.join(" "));
  }
}

fn print_list(label: &str, values: Option<&Vec<String>>) {
  if let Some(values) = values.filter(|v| !v.is_empty()) {
    println!("  {label}: {}", values.join(" "));
  }
}

fn print_compile(compile: &Compile) {
  println!("compile:");
  println!("  src: {}", compile.src_roots().join(" "));
  print_flags("include", flag_list(compile.include.as_ref()));
  print_flags("c_flags", flag_list(compile.c_flags.as_ref()));
  print_flags("ld_flags", flag_list(compile.ld_flags.as_ref()));
  print_list("pkg_config", compile.pkg_config.as_ref());
  if let Some(v) = &compile.cc {
    println!("  cc: {v}");
  }

  if let Some(v) = &compile.linker {
    println!("  linker: {v}");
  }

  if let Some(v) = &compile.standard {
    println!("  standard: {v}");
  }

  if let Some(v) = compile.threads {
    println!("  threads: {v}");
  }

  if let Some(v) = compile.arch {
    println!("  arch: {}", arch_name(v));
  }

  if let Some(v) = &compile.target {
    println!("  target: {v}");
  }

  if let Some(v) = &compile.sysroot {
    println!("  sysroot: {v}");
  }

  if let Some(v) = compile.export_all {
    println!("  export_all: {v}");
  }
}

fn print_generate_pc(pc: Option<&GeneratePc>) {
  let enabled = pc.is_none_or(GeneratePc::enabled);
  println!("generate_pc: {}", if enabled { "on" } else { "off" });
  let Some(options) = pc.and_then(GeneratePc::options) else {
    return;
  };

  if let Some(v) = &options.prefix {
    println!("  prefix: {v}");
  }

  if let Some(v) = &options.version {
    println!("  version: {v}");
  }

  if let Some(v) = &options.description {
    println!("  description: {v}");
  }

  if let Some(v) = &options.url {
    println!("  url: {v}");
  }

  for (label, values) in [
    ("cflags", &options.cflags),
    ("requires", &options.requires),
    ("requires_private", &options.requires_private),
    ("conflicts", &options.conflicts),
    ("libs", &options.libs),
    ("libs_private", &options.libs_private),
  ] {
    print_list(label, values.as_ref());
  }
}

fn dependency_summary(dep: &Dependency) -> String {
  let mut line = match (&dep.local, &dep.remote) {
    (Some(local), _) => format!("local {local}"),
    (None, Some(remote)) => match remote {
      Remote::Codeberg(path) => format!("codeberg {path}"),
      Remote::GitHub(path) => format!("github {path}"),
      Remote::BitBucket(path) => format!("bitbucket {path}"),
      Remote::Git(path) => format!("git {path}"),
    },
    (None, None) => "unset".to_string(),
  };

  let mut extras = Vec::new();
  if let Some(transport) = dep.transport {
    extras.push(format!(
      "transport={}",
      match transport {
        Transport::Ssh => "ssh",
        Transport::Https => "https",
      }
    ));
  }

  if let Some(build) = &dep.build {
    extras.push(format!("build={build}"));
  }

  if let Some(r) = &dep.r#ref {
    extras.push(format!("ref={r}"));
  }

  if let Some(pkgs) = dep.pkg_config.as_ref().filter(|v| !v.is_empty()) {
    extras.push(format!("pkg_config={}", pkgs.join(" ")));
  }

  if let Some(include) = dep.include.as_ref().filter(|v| !v.is_empty()) {
    extras.push(format!("include={}", include.join(" ")));
  }

  if let Some(src) = dep.src.as_ref().filter(|v| !v.is_empty()) {
    extras.push(format!("src={}", src.join(" ")));
  }

  let args = flag_list(dep.args.as_ref());
  if !args.is_empty() {
    extras.push(format!("args={}", args.join(" ")));
  }

  if let Some(env) = dep.env.as_ref().filter(|e| !e.is_empty()) {
    let mut pairs: Vec<String> =
      env.iter().map(|(k, v)| format!("{k}={v}")).collect();
    pairs.sort();
    extras.push(format!("env={}", pairs.join(" ")));
  }

  if !extras.is_empty() {
    line.push_str(&format!(" ({})", extras.join(", ")));
  }

  line
}

pub fn list_profiles(project: &Project) {
  let Some(profiles) = project.profiles.as_ref().filter(|p| !p.is_empty())
  else {
    println!("no profiles in conjure.kdl");
    return;
  };

  let mut names: Vec<&str> = profiles.keys().map(String::as_str).collect();
  names.sort_unstable();
  for name in names {
    let profile = &profiles[name];
    match profile.extends.as_ref().filter(|e| !e.is_empty()) {
      Some(parents) => {
        println!("{name}  extends {}", parents.join(", "));
      }
      None => println!("{name}"),
    }
  }
}

pub fn profile_overview(
  project: &Project,
  name: &str,
  profile: &Profile,
  root: &Path,
) -> Result<()> {
  let mut effective = project.with_profile(Some(profile));
  compile::discover_tests(&mut effective, root)?;

  println!("profile: {name}");
  if let Some(parents) = profile.extends.as_ref().filter(|e| !e.is_empty()) {
    println!("inherits: {}", parents.join(", "));
  }

  println!(
    "project: {} ({}, {}, {})",
    effective.name,
    language_name(&effective.language),
    type_name(effective.ty),
    link_name(effective.link)
  );

  println!("artifact: {}", effective.artifact_name());
  if let Some(v) = &effective.version {
    println!("version: {v}");
  }

  if let Some(v) = &effective.license {
    println!("license: {v}");
  }

  if let Some(authors) = effective.authors.as_ref().filter(|a| !a.is_empty()) {
    println!("authors: {}", authors.join(", "));
  }

  if let Some(v) = &effective.description {
    println!("description: {v}");
  }

  if effective.is_library() {
    print_generate_pc(effective.generate_pc.as_ref());
  }

  if let Some(output) = &effective.output {
    let mut parts = Vec::new();
    if let Some(v) = &output.bin {
      parts.push(format!("bin={v}"));
    }

    if let Some(v) = &output.lib {
      parts.push(format!("lib={v}"));
    }

    if let Some(v) = &output.name {
      parts.push(format!("name={v}"));
    }

    if let Some(v) = output.symlink_binaries {
      parts.push(format!("symlink_binaries={v}"));
    }

    if !parts.is_empty() {
      println!("output: {}", parts.join(" "));
    }
  }

  print_compile(&effective.compile.clone().unwrap_or_default());

  if let Some(deps) = effective.dependencies.as_ref().filter(|d| !d.is_empty())
  {
    println!("dependencies:");
    let mut names: Vec<&str> = deps.keys().map(String::as_str).collect();
    names.sort_unstable();
    for dep_name in names {
      println!("  {dep_name}: {}", dependency_summary(&deps[dep_name]));
    }
  }

  if let Some(tests) = effective.tests.as_ref() {
    let mut names: Vec<&str> = tests.iter().map(|(n, _)| n.as_str()).collect();
    names.sort_unstable();
    if !names.is_empty() {
      println!("tests: {}", names.join(" "));
    }
  }

  if let Some(siblings) = effective.siblings.as_ref().filter(|s| !s.is_empty())
  {
    println!("siblings:");
    let mut names: Vec<&str> = siblings.keys().map(String::as_str).collect();
    names.sort_unstable();
    for sibling in names {
      println!("  {sibling}: {}", siblings[sibling].path);
    }
  }

  Ok(())
}

fn print_test(name: &str, test: &Test) {
  println!("  {name}:");
  for (label, values) in [
    ("src", flag_list(test.src.as_ref())),
    ("include", flag_list(test.include.as_ref())),
    ("c_flags", flag_list(test.c_flags.as_ref())),
    ("ld_flags", flag_list(test.ld_flags.as_ref())),
    ("runner", flag_list(test.runner.as_ref())),
    ("args", flag_list(test.args.as_ref())),
  ] {
    if !values.is_empty() {
      println!("    {label}: {}", values.join(" "));
    }
  }

  if let Some(env) = test.env.as_ref().filter(|e| !e.is_empty()) {
    let mut pairs: Vec<String> =
      env.iter().map(|(k, v)| format!("{k}={v}")).collect();
    pairs.sort();
    println!("    env: {}", pairs.join(" "));
  }

  if let Some(timeout) = test.timeout {
    println!("    timeout: {timeout}s");
  }

  if let Some(status) = test.expected_status {
    println!("    expected_status: {status}");
  }
}

pub fn list_tests(
  project: &Project,
  profile: Option<(&str, &Profile)>,
  root: &Path,
) -> Result<()> {
  let mut effective = project.with_profile(profile.map(|(_, p)| p));
  compile::discover_tests(&mut effective, root)?;

  match profile {
    Some((name, _)) => println!("tests (profile {name}):"),
    None => println!("tests:"),
  }

  let Some(tests) = effective.tests.as_ref() else {
    println!("  no tests");
    return Ok(());
  };

  print_flags("tests_src", flag_list(tests.src.as_ref()));
  print_flags("tests_util", flag_list(tests.util.as_ref()));
  print_flags("tests_ignore", flag_list(tests.ignore.as_ref()));

  let mut entries: Vec<(&String, &Test)> = tests.iter().collect();
  entries.sort_by(|a, b| a.0.cmp(b.0));
  if entries.is_empty() {
    println!("  no tests");
    return Ok(());
  }

  for (name, test) in entries {
    print_test(name, test);
  }

  Ok(())
}
