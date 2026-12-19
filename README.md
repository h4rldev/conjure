# Conjure

A modern build tool and dependency manager for C and C++.

Conjure compiles and links C/C++ projects from a single `conjure.kdl` manifest,
manages their dependencies (local or remote git), and produces artifacts in a
predictable layout. It drives your existing compiler and build tools rather than
replacing them.

## Features

- One manifest (`conjure.kdl`) describing sources, compiler/linker settings,
  dependencies, profiles, and multiple co-built projects.
- Parallel compilation (Rayon) and parallel dependency fetching.
- Incremental builds: each object is tracked by content hash and the headers it
  includes, so only changed sources - and the objects that include a changed
  header - recompile.
- Profiles that can override far more than flags: `type`, `link`, `cc`,
  `linker`, `standard`, `arch`, sources, includes, dependencies, and the
  artifact name, and that can inherit from others with `extends`.
- Exact artifact paths: `output.name` writes a literal, unscoped filename for
  plugin artifacts (NIFs, Python/Ruby/Lua extensions), and `output` can be
  overridden per profile.
- Dependencies from local paths or git remotes (Codeberg, GitHub, Bitbucket, or
  any URL), pinned in a lockfile and cached per project scope.
- Build-system interop: Make, CMake, Autotools, Meson, Ninja, Xmake, Just, a
  free-form command, or Conjure itself (`build conjure`).
- Toolchain support for GCC/Clang and every GCC-cli-compatible compiler
  (including cross compilers, `zig cc`, `tcc`, MinGW-w64), plus MSVC (`cl` /
  `clang-cl`); shared libraries emit import libraries on MSVC.
- Opt-in MSVC auto-export: `compile.export_all` reads object symbols with
  `dumpbin` and generates a `.def`, so a shared library exports its public
  symbols without `__declspec(dllexport)`.
- `compile_commands.json` generation for clangd.
- pkg-config file (`.pc`) generation for libraries, relocatable and on by
  default (`generate_pc #false` to disable), with public/private `Cflags`,
  `Libs`, `Requires`, `Conflicts`, and `URL` metadata.
- pkg-config inputs: `compile.pkg_config` resolves project and dependency
  packages into compiler and linker flags.
- Test targets (`tests { ... }`) built by `conjure test` in parallel; each
  links the project's library, and test sources stay out of the normal build
  (they also get their own clangd entries).
- Cross-compilation: `compile.target` with an optional `sysroot` scopes
  artifacts, state, and dependency checkouts by the triple, and dependency
  builds inherit `CC`, `CFLAGS`, and `LDFLAGS` for the target.
- Target architecture selection (`native`, `x86`, `x64`, `arm64`).

## Installation

From source, with a recent Rust toolchain (edition 2024, Rust 1.95+):

```sh
cargo build --release
# binary at target/release/conjure
```

A Nix dev shell is provided for the build dependencies:

```sh
nix develop -c cargo build --release
```

Released binaries are published on the releases page for Linux (x86_64), macOS (x86_64, arm64), and Windows (MSVC and MinGW-w64, x86_64).

Git access uses the bundled libgit2, so no system git binary is required.

### Usage

```sh
conjure new myproject            # scaffold a new project
conjure init                     # add a manifest to the current directory
conjure add github owner/repo    # add a dependency
conjure rm name                  # remove a dependency from current project manifest
conjure lock                     # pin dependencies (offline re-pin)
conjure update [name]            # re-fetch and re-pin dependencies
conjure build                    # build
conjure build -p release         # build a profile
conjure as release build         # run a command under a profile
conjure profiles                 # list profiles and their inheritance
conjure profiles release         # show effective settings for a profile
conjure tests                    # list available tests
conjure tests -p release         # list tests under a profile
conjure compile-commands         # write compile_commands.json for clangd
conjure test                     # build and run all test targets
conjure test unit                # build and run one test target
conjure build --no-siblings      # skip co-built sibling projects
```

### Output

Steps are drawn as a live region on stderr: spinners with elapsed time, progress
bars for compiles, and one row per test target. A finished step appends a line
where it sat, so a build reads as a log when it is over.

Redirected output, `CI`, `NO_COLOR` or `TERM=dumb` switch to plain mode: no
redraws, no cursor escapes, no colour. Every step still prints, and a step that
runs longer than a second appends its progress instead of redrawing it:

```text
  Compiling 40 sources (2s)
  Compiling 40 sources 12/40 (3s)
✓     Compiling alpha.c (0s)
✓   Compiled 40 sources (14s)
✓ Built .../libcore.so (15s)
```

`--no-progress` forces plain mode on a terminal. Durations use whole units
(`3s`, `2m`, `1h`), and the final lines of a run carry the totals (`test result:
ok. 12 passed (8s)`, `built 3 projects in 21s`).

### A minimal conjure.kdl

```kdl
project {
  name myproject
  language c
  type binary
  link dynamic
  compile {
    standard c11
    c_flags -Wall -Wextra
  }
  dependencies {
    dep {
      remote github "owner/repo"
      build cmake libdep
    }
  }
}
```

See [example/](example/) for a more complete example.

### Tests

Declare test binaries under `tests`, at the top level or inside a profile.
`conjure test` builds and runs them; `--no-run` stops after building. A
`type library` project's tests link its library. A binary project's tests
compile from their own sources, so no library and no test stub are needed.

```kdl
tests {
  tests_src "src/tests"             // one test per source file or directory
  tests_util "src/test_utils"       // compiled into every test, never a test
  tests_ignore "src/tests/support"  // skipped by discovery

  unit { src "src/test/unit.c" }
}

profiles {
  lib {
    type library
    link static
    tests { integration { src "tests/integration.c" } }
  }
}
```

Under `tests_src`, a direct source file is one test named after its stem, and a
directory is one test named after the directory with every source below it
compiled into that test, so `src/tests/01/main.c` is test `01`. An explicit
entry with the same name wins, so `tests_src` can carry the bulk and single
entries the details. Test and util sources are excluded from the project's own
build, and `conjure compile-commands` emits entries for them.

Each target can set its own `c_flags`, `ld_flags`, and `include`, merged over
the project's for that target only.

A test passes when it exits with `expected_status` (default 0). A nonzero exit,
a signal, a timeout, or a failed spawn is a failure, and captured output is
printed for the failing tests only. `timeout` is in seconds and `env` is layered
over the inherited environment. `conjure test` exits 0 only when every test
passes; `--skip <name>` drops a target and `--test-threads` sets run concurrency
(default 1, since test binaries often share ports and files).

A cross-built test needs a `runner`, because the host cannot execute the binary:

```kdl
alpha {
  src "tests/alpha.c"
  runner "qemu-aarch64" "-L" "{sysroot}"  // {bin} {dir} {target} {sysroot}
  args "--fast"
  env { FOO bar }
  expected_status 0
}
```

Without a runner, `conjure test` on a cross target refuses to run and points at
`--no-run`.

### Cross-compilation

Set `compile.target` to a triple and Conjure makes the compiler and the
dependency builds follow it:

```kdl
compile {
  cc clang                     // required with target; no guessing
  target "aarch64-linux-gnu"
  sysroot "/opt/sdk/sysroot"   // optional
}
```

Driver flags come from the triple: clang gets `--target=<triple>`, GCC builds
for its own triple (validated against the prefix, so `aarch64-linux-gnu-gcc` is
required), and `--sysroot=` is added when `sysroot` is set. Artifacts, objects,
build state, and dependency checkouts are scoped by the triple, so two targets
coexist in one tree. Dependency builds inherit `CC`, `CFLAGS`, `LDFLAGS`, and
the sysroot pkg-config paths. `target` and `sysroot` are profile-overridable;
`arch` only selects bitness or the MSVC vcvars slot.

### Siblings

A project can build other conjure projects alongside itself. Each sibling is a
directory with its own `conjure.kdl`, and one `conjure build` builds them in the
same run, resolving the active profile against each project's own profiles (a
sibling that does not define it builds its default and says so):

```kdl
siblings {
  brotli "nifs/brotli"
  json "libs/json"
}
```

`conjure build --no-siblings` builds only the root project.

### pkg-config files

A library writes `<libdir>/pkgconfig/<artifact>.pc`. By default it is
relocatable through `${pcfiledir}`, lists include directories in `Cflags`,
writes `-L${libdir} -l<artifact>` in `Libs`, and infers dependency or
`compile.pkg_config` packages into `Requires.private`. `generate_pc` overrides
the metadata and adds explicit public or private entries field by field:

```kdl
generate_pc {
  prefix "/opt/greet"          // pins libdir to ${prefix}/lib
  url "https://example.invalid/greet"
  cflags "-DHTILS_THREAD_SAFE" // appended after include flags
  requires "dep >= 1.0"        // public Requires
  requires_private "zlib"      // added to inferred Requires.private
  conflicts "olddep < 2"
  libs "-pthread"              // appended to Libs
  libs_private "-lm"           // appended to Libs.private
}
```

List fields merge over profiles in declaration order with exact duplicates
removed; scalars override. Each entry is emitted verbatim, joined by spaces:
Conjure does not shell-split or quote it, so flags containing spaces are not
supported (dependency constraints like `dep >= 1.0` are parsed by pkg-config
itself). `requires_private` is the renamed form of the old private `requires`
option; `requires` is now the public `Requires` field. A package named in
`requires` is omitted from `Requires.private` even if an inferred
`pkg_config` input or `requires_private` also names it. `generate_pc #false`
disables the file, including in a profile layered over base options.

## Runtime dependencies

- A C/C++ compiler: any GCC-cli-compatible compiler, or MSVC cl on Windows.
- pkg-config (optional): resolves pkg_config entries in a manifest.
- The build tool a dependency declares (Make, CMake, etc.), if any.

## Platform support

Linux is the development target: conjure is built and tested there first, and
that is where I work. macOS is unix-like enough, Both run the suite in CI.

Windows runs the suite in CI as well, which is what keeps it from rotting. What
it does not get is equal local iteration: Windows is a wholly different environment
from the one conjure is developed in, so a Windows bug is usually found by CI
after the fact and cannot be debugged by the same back-and-forth that works
elsewhere. Expect some lag on Windows issues for that reason.

If something breaks on Windows, please open an issue with the manifest and the
command that failed. A reproducible report is what makes a fix possible.

## License

This project is licensed under the BSD-3 Clause License - see the [LICENSE](LICENSE) file for details.
