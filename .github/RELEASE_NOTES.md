# v0.6.4

Highlights since 0.6.3.

### clangd database includes pkg-config and profile tests

`conjure compile-commands` now resolves `pkg_config` cflags into every
`compile_commands.json` entry, so pkg-config include directories reach clangd
for the project and for each test target. Tests discovered from a profile's
`tests_src` are also added to the database; previously they ran at build time
but had no entry.

### aarch64-darwin runs on macOS 26

The test and release matrices now use `macos-26` runners for
`aarch64-apple-darwin` instead of `macos-15`, which had become unreliable.
The `x86_64-apple-darwin` leg stays on `macos-15-intel`.

### CI fixes

- Windows MSVC CI installs `pkgconf`, and the pkg-config integration test now
  skips when `pkg-config` is unavailable.

# v0.6.3

Highlights since 0.6.2.

### Complete pkg-config files

`generate_pc` now supports public `cflags`, `libs`, `requires`, and
`conflicts`, plus `url`, private `requires_private`, and explicit
`libs_private`. Include directories come first in `Cflags`, followed by any
explicit `cflags`; the line is emitted even when a project has no include
directories. `Libs` keeps the artifact flags and appends explicit `libs`,
while `Libs.private` keeps non-pkg-config inputs and adds `libs_private` last.

Inferred `compile.pkg_config` and dependency packages remain private. A package
named explicitly in public `requires` is omitted from `Requires.private`, and
mixed pkg-config and non-pkg-config link inputs no longer lose their private
libraries.

Manifest note: `generate_pc.requires` now writes the public `Requires` field.
Use `generate_pc.requires_private` for the previous private-only behavior.

### Profile and test visibility

`conjure profiles` (alias `conjure profile`) lists available profiles and their
direct `extends` chains. `conjure profiles <name>` shows the resolved effective
project for that profile, including compile settings, output layout, tests,
dependencies, and siblings.

`conjure tests` lists effective tests after profile merging and discovery;
`conjure tests -p <profile>` does the same for a profile, and `conjure as
<profile> tests` works without repeating `-p`. Mistyped profile names now
suggest a close match in `profiles`, `as`, `build`, `test`, and
`compile-commands`.

### Fixes

- When `conjure test` rebuilt the parent library, finished compile and link bars
  could remain attached to the progress display and be redrawn after the test
  run. The setup display is now dropped before target compilation and running.

# v0.6.2

Highlights since 0.6.1.

### Tests without a stub library

A `type binary` project can declare tests now. Its test targets compile from
their own sources and no longer need a library or a placeholder translation
unit; a `type library` project still links its library into each test.

### Directory tests and ignored paths

Under `tests_src`, a directory is now one test named after the directory, with
every source below it compiled into that test (`src/tests/01/main.c` is test
`01`); a direct source file is still one test named by its stem. `tests_ignore`
skips paths that discovery would otherwise turn into tests.

# v0.6.1

Highlights since 0.6.0.

### Test output is split by phase

`conjure test` now reports the build and the run as separate groups, so a log
can no longer read as if tests ran while targets were still compiling. On a
terminal each group exists only while its phase runs: the build header and its
rows are cleared before `Running tests` opens, and the run group is cleared
before the summary. Piped or redirected logs keep one line per group and no row
copies, and `test result: ...` plus the `failed:` recap print after the run
group.

### Passing tests show their output

A test's captured stdout and stderr now prints whether it passes or fails,
tagged `target: line`, instead of appearing only on failure. A failing test
still gets its exit status or signal above that output.

### Fixes

- `tests_src` declared in a profile is now discovered. Discovery ran before the
  profile was folded in, so a profile that added `tests_src` built no tests.
- The Nix package lists libgit2 as a build dependency, so the flake build no
  longer relies on it arriving transitively.

# v0.6.0

Highlights since 0.5.0.

### Cross-compilation

Set `compile.target` and Conjure builds for that triple: clang gets
`--target=<triple>`, GCC gets a target-prefixed toolchain, `sysroot` is passed
as `--sysroot=`, and `cc` has to be spelled out instead of guessed. Artifacts,
objects, build state, dependency checkouts, and the dependency cache are scoped
by the triple, so a host and a cross build can share one tree without
overwriting each other. Dependencies receive `CC`, `CFLAGS`, `LDFLAGS`, `AR`,
and `RANLIB` for the target plus the sysroot's pkg-config paths, and a local
dependency is staged into the cache instead of being built in place. A cross
link no longer tries the host linker first, so the `unrecognised emulation mode`
noise is gone.

### Test suites

`tests { tests_src "src/tests" }` discovers one test per source file, and
`tests_util "src/test_utils"` compiles shared helpers into every test instead of
linking them; an explicit `tests` entry still wins. `conjure test` gained
`--no-run`, `--skip <name>`, `--test-threads <n>`, and per-test
`expected_status`. Each target gets its own row under a `Building tests` header,
followed by a sorted `test result: ok | FAILED` summary and a `failed: ...`
recap. A cross-built test runs through `runner "qemu-aarch64" "-L" "{sysroot}"`
with `{bin}`, `{dir}`, `{target}`, and `{sysroot}` substituted, and running one
without a runner is refused instead of executing it on the host.

### Output that survives a pipe

Off a terminal (piped, redirected, or under `CI`, `NO_COLOR`, `TERM=dumb`),
Conjure appends one line per step instead of drawing a progress bar, keeps
glyphs as plain text, and still reports each step's duration in whole units
(`1s`, `2m`, `3h`, `1d`). On a terminal only the dimmed durations are new.

### Manifest errors say what is wrong

A missing required field is named (`missing required field `name``) instead of
surfacing kdl's `invalid type: boolean `false``. Syntax errors in `conjure.kdl`
and `conjure.lock` now name the file, point at the line and column, keep kdl's
message and help, and print the offending line, in `conjure build`, `add`, `rm`,
and `lock` alike.

### Fixes

- `conjure add` could write a manifest it could not read back: adjacent quoted
  values were joined without a space, so the next `conjure rm` failed with a
  parse error. Comment lines are no longer re-spaced either.
- The test summary printed a truncated duration: `12s` came out as `1s`, and
  `2m` as `2ms`.
- Building a dependency no longer invalidates the other target's cache entry,
  because generated paths are skipped when fingerprinting.

### Smaller

- `deps.rs`, `build.rs`, `cli.rs`, and the manifest parser were split into
  focused modules, and the UI style is a value instead of process-wide state.
  No behaviour change.

# v0.5.0

Highlights since 0.4.3.

### Plugin artifact filenames

`output.name` writes a literal filename, without the platform `lib` prefix or
the `<project>/<profile>` nesting, so Erlang NIFs, Python/Ruby/Lua extensions,
and similar plugins can land at the exact path their loader expects. `output`
also merges per profile now, so a profile can change the destination without
repeating the rest of the manifest.

### MSVC shared-library exports

MSVC only exports symbols marked `__declspec(dllexport)`. Opt in with
`compile.export_all #true` on a shared library and Conjure reads the object
symbols with `dumpbin`, writes a `.def`, and passes `/DEF:` to the linker. Other
platforms are unchanged. x64 is verified end to end; x86 symbol decoration is
covered by unit tests.

### Project-level pkg-config

`compile.pkg_config` now accepts package names for the project itself, not just
for dependencies. Their cflags and libraries are resolved alongside dependency
packages and feed both compilation and linking.

### Bare booleans in manifests

Boolean fields accept `true` and `false` as well as `#true`, `#false`, and quoted
strings. `symlink_binaries true` no longer requires the KDL v2 spelling.

### Parallel test builds

`conjure test` builds the parent once, then compiles and links independent test
targets in parallel. Each target gets its own object namespace, and the total
compiler thread count stays within the requested budget.

### Signal termination is a failure

A child killed by a signal has no exit code. It now reports failure instead of
being mistaken for a successful command.

### Faster incremental builds

- Local dependencies are fingerprinted through the persistent file cache instead
  of a fresh cache, so they are not hashed twice.
- Dependency library discovery skips VCS metadata and conjure's cache, stops at
  the first matching library, and keeps libtool's `.libs` directory.
- Compiler arguments shared by every source are built once; object selection is
  a binary search; source scanning avoids an extra stat per entry.
- Include directories are walked only until depfiles exist. After that, only
  headers named by depfiles are hashed.
- After a compile, only the depfile block of the fingerprint is replaced; source
  and local-dependency hashes are reused.
- No-op builds no longer rewrite `fingerprint.kdl` or `deps.kdl`.
- Large files are hashed in 64 KiB chunks instead of being read whole.

### Failed builds keep their output

Compiler, linker, and dependency build output went through the progress display,
which drops it when stderr is not a terminal (piped, redirected, or in CI). A
failed build then showed only the generic "Failed to run ..." error, whose
"check the output above" hint pointed at nothing. Child output now bypasses the
progress display, so the real compiler or linker diagnostic always appears,
terminal or not.

### Smaller

- Reachable `unwrap`/`expect` calls in CLI editing, manifest parsing, linking,
  dependency resolution, and git fetching now return errors.
- Successful non-verbose commands no longer build the joined command string.
- Dependencies were refreshed.

# v0.4.4

Highlights since 0.4.3.

### Failed builds keep their output

Compiler, linker, and dependency build output went through the progress display,
which drops it when stderr is not a terminal (piped, redirected, or in CI). A
failed build then showed only the generic "Failed to run ..." error, whose
"check the output above" hint pointed at nothing. Child output now bypasses the
progress display, so the real compiler or linker diagnostic always appears,
terminal or not.

# v0.4.3

Highlights since 0.4.2.

### Flags containing `=` are no longer dropped

`c_flags`/`ld_flags` entries like `-DFOO=1` or `-fsanitize=address` were parsed
by KDL as node properties and silently removed, so sanitizer flags never reached
the compiler or linker. They are now rejected at parse time with a message
telling you to quote them (`"-fsanitize=address"`), so the drop cannot go
unnoticed.

### Verbose builds

`-v` echoes every compiler, linker, pkg-config, and git command, and `-vv` also
prints the environment each one runs with. Useful for confirming that flags and
search paths actually reach the toolchain.

### Manifests are found from subdirectories

`conjure` walks up from the current directory, up to 10 levels, to find
`conjure.kdl` and runs from that project root, so build, test, add, and the rest
work from anywhere inside the tree. `conjure new` and `conjure init` still act
on the current directory.

# v0.4.2

Highlights since 0.4.1.

### Fix: a single package in `generate_pc { requires ... }`

`generate_pc { requires "zlib" }` now parses. A lone package argument was
previously rejected, since only two or more worked; the untagged `generate_pc`
block flattened a single argument into a scalar that the list field could not
read. The manifest schema and the scaffolded `profiles` comment now describe the
block form as well.

### Smaller

- Parsing tests cover the single-element form of the multi-valued manifest
  fields, so a lone argument cannot silently fail again.


# v0.4.1

Highlights since 0.4.0.

### Useful pkg-config files

Generated `.pc` files now describe the real static link closure. `Libs.private`
gains the project's link flags from `ld_flags` (`-l`, `-L`, raw `-Wl,`,
`-pthread`, and library paths; compiler-only flags like `-O2` are dropped)
alongside its dependency libraries, and declared `pkg_config` packages are
referenced as package names in `Requires.private` instead of flattened `-l`
tokens.

### Configurable `generate_pc`

`generate_pc` accepts a block as well as the `#true`/`#false` shorthand:

```
generate_pc {
  prefix "/opt/foo"
  version "1.2.3"
  description "..."
  requires "zlib"
}
```

`prefix` pins an install location (the default stays relocatable through
`${pcfiledir}`), `version` and `description` override the project's, and
`requires` adds packages to `Requires.private`. A profile's block merges field
by field over the project's.

# v0.4.0

Highlights since 0.3.3.

### Incremental builds
Sources are compiled individually and tracked by content hash plus their header
dependencies (from compiler depfiles), so editing one file only recompiles it,
and editing a header only recompiles the objects that include it. Flags,
profiles, and dependency changes still rebuild everything, as they must.

### Test targets take their own flags
`tests` entries now accept `c_flags`, `ld_flags`, and `include`, merged over the
project's for that target only — so a test can define `-DBUILD_TEST` or add an
include dir without leaking into the library.

### pkg-config files for libraries
A `type library` build now writes `<output.lib>/<profile>/pkgconfig/<artifact>.pc`
(relocatable via `${pcfiledir}`), naming/description/version from the project,
`Cflags` from `compile.include`, and `Libs`/`Libs.private` from the artifact and
its dependencies. Opt out with `generate_pc #false`, globally or per profile.

### Profile inheritance
A profile can inherit from others with `extends "base" "other"`, applied in
order before its own overrides, so platform × build-mode × sanitizer dimensions
don't need one profile per combination. Unknown names and cycles are rejected at
parse time.

### `conjure as` gets real subcommand help
`conjure as <profile> <subcommand>` now presents the same per-subcommand help as
the top-level CLI, and `conjure as <profile>` with no subcommand is a clear
error. Note `--` is no longer accepted before the subcommand: `conjure as
release build`, not `conjure as release -- build`.

### MSVC shared libraries
Shared libraries on MSVC now emit an import library (`/IMPLIB`), and consumers
link it, so a project can link against a shared conjure dependency on MSVC.

### Smaller
- `conjure new` documents the new `tests`/profile fields.
- `conjure build` and `conjure test` accept `-j`/`--threads` (alias `--jobs`) to
  override the manifest's `compile.threads` for that run, including dependency
  builds.
- Unknown fields in `conjure.kdl` are now errors instead of being silently
  ignored, so a misplaced or misspelled section fails loudly.

# v0.3.3

Highlights since 0.3.2.

### Override artifact names per profile and project

`artifact` in a profile overrides the project's final artifact, i.e the name of the library or binary built, so `artifact "my-arti
fact"` in a profile named `debug` will produce `my-artifact`.

This can be scoped globally, so if you want a project called `proj` have all artifacts to be `project`, its simply a single line 
change in artifact field.

# v0.3.0

Highlights since 0.2.0.

### Tests as first-class targets
Declare test binaries in `conjure.kdl`, globally or inside a profile:

`tests { unit { src "src/test/unit.c" } }`

`conjure test` builds each target into a binary that links the project's own library (so the project must be a library under the 
selected profile); `conjure test <name>` builds just one. Test sources stay out of the project's normal build, and `conjure compi
le-commands` now emits entries for them, so clangd resolves tests with the right flags.

### Per-project profile resolution
`conjure build -p <name>` (and `conjure as <name> -- build`) now resolves the profile against each project's own profiles. A sibl
ing that doesn't define it builds with its default and says so, instead of failing the whole run. `--no-siblings` builds only the
 root.

### Smaller
- A single progress display is shared across a build and its in-process conjure dependencies.
- Fixed artifact scoping when a project builds itself (test targets), and `conjure new` now scaffolds a commented `tests {}` sect
ion.
