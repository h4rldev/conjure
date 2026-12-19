//! Build output monitor.
//!
//! Despite the name, this draws nothing itself: it wraps indicatif's
//! [`MultiProgress`] to present one coherent view of a build - transient
//! spinners/bars for work in progress and persistent status lines for
//! milestones (artifacts built, cache reuse, link fallbacks). Child-process
//! stdout/stderr are forwarded line-by-line through the progress manager so tool
//! output interleaves with our lines instead of tearing the display.
//!
//! [`Ui::println`] suspends the bars and writes straight to stderr on purpose:
//! indicatif only flushes its own `println` lines while a bar is actively
//! drawing, so a status printed from a quiet phase - or after the last bar has
//! finished - would be silently dropped.

/***********************************************************************/

use indicatif::{
  MultiProgress, ProgressBar, ProgressDrawTarget, ProgressStyle,
};
use miette::{IntoDiagnostic, Result};
use owo_colors::OwoColorize;
use std::{
  borrow::Cow,
  ffi::{OsStr, OsString},
  io::{BufRead, BufReader, IsTerminal, Read, Write},
  path::Path,
  process::{Command, ExitStatus, Stdio},
  sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU8, Ordering},
  },
  time::{Duration, Instant},
};

/***********************************************************************/

const SPIN_CHARS: &str = "⠉⠙⠘⠰⢠⣠⣀⣄⡄⠆⠃⠋";

/// Per-test cap on captured output. A runaway test must not fill memory, so
/// the head is kept and the cut is marked.
const CAPTURE_CAP: usize = 1 << 20;

/// How often plain mode appends a progress line. Bars redraw faster than a log
/// can be read, so the append path is deliberately slower.
const PLAIN_TICK: Duration = Duration::from_secs(1);

static VERBOSE: AtomicU8 = AtomicU8::new(0);

/// How output is rendered: whether to colour, and whether to append one line
/// per step instead of drawing a live region.
///
/// Detected once from the terminal, the environment and `--no-progress`, then
/// carried on the [`Ui`] so [`mark`] and [`elapsed`] stay pure and two styles
/// can coexist in one process: the test suite does exactly that.
#[derive(Clone, Copy, Debug)]
pub struct Style {
  pub color: bool,
  pub plain: bool,
}

impl Style {
  /// Detect from the terminal and environment; `progress` is `--no-progress`
  /// inverted.
  pub fn detect(progress: bool) -> Self {
    let term = std::io::stderr().is_terminal();
    let plain_env = plain_env();

    Self {
      color: term && !plain_env,
      plain: !progress || plain_env || !term,
    }
  }
}

pub fn set_verbose(level: u8) {
  VERBOSE.store(level, Ordering::Relaxed);
}

/// Leading glyph for a status line, or the message unchanged when `status` is
/// `None` (e.g. forwarded tool output).
pub enum StepStatus {
  Success,
  Failure,
  Info,
}

/// One test's row in the build display: a name padded to the batch width with a
/// state word to the right of it.
///
/// The state is a separate word rather than part of the name so updates never
/// reflow the list, and the width is passed in because only the caller knows it.
/// Without a terminal there is no live region to collapse, so [`TestRow::finish`]
/// prints the line instead of finishing a bar.
pub struct TestRow {
  indent: String,
  name: String,
  width: usize,
  pb: ProgressBar,
  style: Style,
}

impl TestRow {
  /// Replace the state word next to the name (`queued`, `building`, `2/4`).
  pub fn state(&self, state: &str) {
    let state = match state {
      _ if self.style.plain => state.to_string(),
      "built" | "done" => state.green().to_string(),
      "queued" | "building" | "running" => state.dimmed().to_string(),
      "failed" => state.red().to_string(),
      other => other.to_string(),
    };

    self.pb.set_message(format!(
      "{}{:width$} {state}",
      self.indent,
      self.name,
      width = self.width
    ));
  }

  /// Resolve the row to a permanent line.
  pub fn finish(&self, status: &StepStatus) {
    let name = format!("{}{}", self.indent, self.name);
    let name = if self.style.plain {
      name
    } else {
      name.bold().to_string()
    };

    let line = mark(
      self.style,
      Some(status),
      &format!("{name} ({})", elapsed(self.style, self.pb.elapsed())),
    );

    if !self.style.plain {
      let style = ProgressStyle::default_spinner().template("{msg}").unwrap();
      self.pb.set_style(style);
      self.pb.finish_with_message(line);
    } else {
      eprintln!("{line}");
    }
  }

  /// Resolve a transient row: cleared on a terminal, printed in plain mode
  /// where nothing is ever redrawn.
  pub fn done(&self, status: &StepStatus) {
    if !self.style.plain {
      self.pb.finish_and_clear();
      return;
    }

    let name = format!("{}{}", self.indent, self.name);
    let line = mark(
      self.style,
      Some(status),
      &format!("{name} ({})", elapsed(self.style, self.pb.elapsed())),
    );

    eprintln!("{line}");
  }
}

/// How a child process ended.
///
/// A signal and a timeout are not exit codes: collapsing them to `1` would let
/// a crash pass for an ordinary failure and hide which one happened.
#[derive(Default)]
pub struct RunOutcome {
  pub code: Option<i32>,
  /// Unix only: Windows reports a killed process by its exit code.
  pub signal: Option<i32>,
  pub timed_out: bool,
  /// Why the process could not be started, for runs that report failure
  /// through the outcome instead of `Result`.
  pub spawn_error: Option<String>,
}

impl RunOutcome {
  fn from_status(status: ExitStatus) -> Self {
    #[cfg(unix)]
    {
      use std::os::unix::process::ExitStatusExt;
      Self {
        code: status.code(),
        signal: status.signal(),
        ..Self::default()
      }
    }

    #[cfg(not(unix))]
    {
      Self {
        code: status.code(),
        ..Self::default()
      }
    }
  }

  /// Whether the child exited with `expected` and nothing else went wrong.
  pub fn success(&self, expected: i32) -> bool {
    !self.timed_out
      && self.spawn_error.is_none()
      && self.signal.is_none()
      && self.code == Some(expected)
  }

  /// The failure in words, for errors and test rows.
  pub fn describe(&self) -> String {
    if let Some(err) = &self.spawn_error {
      return format!("could not start: {err}");
    }

    if self.timed_out {
      return "timed out".to_string();
    }

    if let Some(signal) = self.signal {
      return format!("killed by signal {signal}");
    }

    match self.code {
      Some(code) => format!("exit status {code}"),
      None => "no exit status".to_string(),
    }
  }
}

/// A build's progress display and child-process runner.
///
/// One `Ui` owns a single [`MultiProgress`]; every spinner/bar created through
/// it shares the same live region. Clone of the underlying `MultiProgress` is
/// used to forward subprocess output from worker threads.
pub struct Ui {
  mp: MultiProgress,
  verbose: u8,
  /// This UI is the one that hid the cursor, so it restores it on drop.
  cursor: bool,
  /// How this UI renders; shared with its children.
  style: Style,
  /// Prefix for this UI's lines and forwarded child output; see [`Ui::child`]
  label: Option<String>,
  /// A bar to draw this UI's bars under. `None` for ordinary builds.
  anchor: Option<ProgressBar>,
  /// How many levels below the root this UI sits, for indentation.
  depth: usize,
  /// Bars inserted under `anchor`, oldest first: the last is where the next one
  /// goes, and all of them are removed when this UI drops so finished steps do
  /// not outlive their row.
  bars: Mutex<Vec<ProgressBar>>,
}

impl Ui {
  fn joined<S: AsRef<OsStr>>(args: &[S]) -> String {
    args
      .iter()
      .map(|a| a.as_ref().to_string_lossy())
      .collect::<Vec<_>>()
      .join(" ")
  }

  /// Prefix a line with this UI's label, if it has one.
  fn tagged(&self, msg: String) -> String {
    match &self.label {
      Some(label) => format!("{label}: {msg}"),
      None => msg,
    }
  }

  /// Indentation for this UI's depth.
  fn indent(&self) -> String {
    "  ".repeat(self.depth)
  }

  fn attach(&self, pb: ProgressBar) -> ProgressBar {
    // Nothing would ever be drawn, so do not join a region that does not
    // exist; `finish` prints the step's line instead.
    if self.style.plain {
      return ProgressBar::hidden();
    }

    let Some(anchor) = &self.anchor else {
      return self.mp.add(pb);
    };

    // Creation order, not "always right under the row": a test's compile pool
    // creates its per-file spinners concurrently, and each must land below the
    // one before it.
    let mut bars = self.bars.lock().unwrap_or_else(|e| e.into_inner());
    let pb = self.mp.insert_after(bars.last().unwrap_or(anchor), pb);
    bars.push(pb.clone());
    pb
  }

  /// Build the command for `args` in `dir`, printing it in verbose mode.
  ///
  /// `env` is layered on top of the inherited environment. It exists for the
  /// MSVC toolchain, whose `cl`/`link.exe` need `PATH`/`INCLUDE`/`LIB` captured
  /// from `vcvars`; gnu and external dep builds pass an empty slice.
  ///
  /// Both streams are piped: the caller decides whether to forward or capture.
  fn command<S: AsRef<OsStr>>(
    &self,
    dir: &Path,
    args: &[S],
    env: &[(OsString, OsString)],
  ) -> Result<Command> {
    if self.verbose > 0 {
      self.println(
        None,
        format!("(cd {} && {})", dir.display(), Self::joined(args)),
      )?;

      if self.verbose > 1 {
        for (k, v) in env {
          self.println(
            None,
            format!("  {}={}", k.to_string_lossy(), v.to_string_lossy()),
          )?;
        }
      }
    }

    let mut command = Command::new(&args[0]);
    command
      .args(&args[1..])
      .current_dir(dir)
      .env("CLICOLOR_FORCE", "1")
      .env("FORCE_COLOR", "1")
      .env("CMAKE_COLOR_MAKEFILE", "ON")
      .envs(env.iter().cloned())
      .stdout(Stdio::piped())
      .stderr(Stdio::piped());

    Ok(command)
  }

  /// Run to completion, forwarding both streams as lines arrive, and report
  /// how it ended. The outcome keeps a signal distinct from an exit code.
  fn run<S: AsRef<OsStr>>(
    &self,
    dir: &Path,
    args: &[S],
    env: &[(OsString, OsString)],
  ) -> Result<RunOutcome> {
    let mut child = self
      .command(dir, args, env)?
      .spawn()
      .into_diagnostic()
      .map_err(|e| {
        miette::miette!(
          help = "Is it in path?",
          "Failed to run `{}`: {e}",
          Self::joined(args)
        )
      })?;

    // Drain both pipes on separate threads so a chatty child can't deadlock on
    // a full pipe buffer while we wait for it to exit.
    let mp = self.mp.clone();
    let tag = self.label.clone();
    let forward = move |stream: Box<dyn Read + Send>, mp: MultiProgress| {
      let tag = tag.clone();
      std::thread::spawn(move || {
        let reader = BufReader::new(stream);
        for line in reader.lines().map_while(Result::ok) {
          let line = match &tag {
            Some(tag) => format!("{tag}: {line}"),
            None => line,
          };

          mp.suspend(|| eprintln!("{line}"));
        }
      })
    };

    let t1 = forward(Box::new(child.stdout.take().unwrap()), mp.clone());
    let t2 = forward(Box::new(child.stderr.take().unwrap()), mp.clone());

    let status = child.wait().into_diagnostic()?;
    t1.join().expect("Failed to join stdout thread");
    t2.join().expect("Failed to join stderr thread");

    Ok(RunOutcome::from_status(status))
  }

  /// Run to completion with both streams captured, killing the child once
  /// `timeout` elapses.
  ///
  /// Spawn and wait failures come back in the outcome rather than as `Err`, so
  /// a single bad test fails its own row instead of aborting the run. Killing
  /// the child does not take its grandchildren with it: they are not in a
  /// process group, so a wrapper's own children may survive.
  pub fn run_capture<S: AsRef<OsStr>>(
    &self,
    dir: &Path,
    args: &[S],
    env: &[(OsString, OsString)],
    timeout: Option<Duration>,
  ) -> (RunOutcome, String) {
    let mut child = match self
      .command(dir, args, env)
      .map(|mut command| command.spawn())
      .map_err(|e| e.to_string())
      .and_then(|spawned| spawned.map_err(|e| e.to_string()))
    {
      Ok(child) => child,
      Err(e) => {
        let outcome = RunOutcome {
          spawn_error: Some(e),
          ..Default::default()
        };

        return (outcome, String::new());
      }
    };

    let captured = Arc::new(Mutex::new(Vec::new()));
    let truncated = Arc::new(AtomicBool::new(false));
    let drain = |stream: Box<dyn Read + Send>| {
      let captured = captured.clone();
      let truncated = truncated.clone();
      std::thread::spawn(move || {
        let mut reader = stream;
        let mut chunk = [0u8; 8192];
        while let Ok(read) = reader.read(&mut chunk) {
          if read == 0 {
            break;
          }

          // Keep draining past the cap so the child never blocks on a full
          // pipe; only the head of the output is kept.
          let mut out = captured.lock().unwrap_or_else(|e| e.into_inner());
          let room = CAPTURE_CAP.saturating_sub(out.len());
          if read > room {
            truncated.store(true, Ordering::Relaxed);
          }

          out.extend_from_slice(&chunk[..read.min(room)]);
        }
      })
    };

    let t1 = drain(Box::new(child.stdout.take().unwrap()));
    let t2 = drain(Box::new(child.stderr.take().unwrap()));

    let started = Instant::now();
    let mut timed_out = false;
    let mut wait_error = None;
    let status = loop {
      match child.try_wait() {
        Ok(Some(status)) => break Some(status),
        Ok(None) => {}
        Err(e) => {
          wait_error = Some(format!("could not wait for the child: {e}"));
          let _ = child.kill();
          let _ = child.wait();
          break None;
        }
      }

      if timeout.is_some_and(|limit| started.elapsed() >= limit) {
        let _ = child.kill();
        timed_out = true;
        break child.wait().ok();
      }

      std::thread::sleep(Duration::from_millis(10));
    };

    t1.join().expect("Failed to join stdout thread");
    t2.join().expect("Failed to join stderr thread");

    let mut outcome = match (status, wait_error) {
      (Some(status), _) => RunOutcome::from_status(status),
      (None, Some(e)) => RunOutcome {
        spawn_error: Some(e),
        ..Default::default()
      },

      (None, None) => RunOutcome {
        spawn_error: Some("could not reap the child".into()),
        ..Default::default()
      },
    };

    outcome.timed_out = timed_out;
    let mut output = {
      let out = captured.lock().unwrap_or_else(|e| e.into_inner());
      String::from_utf8_lossy(&out).into_owned()
    };

    if truncated.load(Ordering::Relaxed) {
      output
        .push_str(&format!("\n[output truncated at {CAPTURE_CAP} bytes]\n"));
    }

    (outcome, output)
  }

  /// Create a UI and hide the cursor until this value is dropped. Presenting an
  /// upright cursor over a live progress region looks broken, hence the escape
  /// sequences rather than a framework feature.
  ///
  /// A plain style hides the whole live region: bars draw nothing, so redirected
  /// logs get no redraw control codes.
  pub fn new(style: Style) -> Self {
    if !style.plain {
      eprint!("\x1b[?25l");
      let _ = std::io::stdout().flush();
    }

    Self {
      mp: if style.plain {
        MultiProgress::with_draw_target(ProgressDrawTarget::hidden())
      } else {
        MultiProgress::new()
      },
      verbose: VERBOSE.load(Ordering::Relaxed),
      cursor: !style.plain,
      style,
      label: None,
      anchor: None,
      depth: 0,
      bars: Mutex::new(Vec::new()),
    }
  }

  /// The style this UI renders with, for the free functions that need it.
  pub fn style(&self) -> Style {
    self.style
  }

  /// A UI whose bars are inserted under `pb`, one level deeper.
  ///
  /// Only ['Ui::new'] owns the cursor, so this never touches it, and it starts
  /// with an empty `bars` list: whatever it draws is removed when it drops,
  /// which is what keeps one step's lines from outliving its parent row.
  pub fn below(&self, pb: &ProgressBar) -> Ui {
    Self {
      mp: self.mp.clone(),
      verbose: self.verbose,
      cursor: false,
      style: self.style,
      label: self.label.clone(),
      anchor: Some(pb.clone()),
      depth: self.depth + 1,
      bars: Mutex::new(Vec::new()),
    }
  }

  pub fn spinner(&self, msg: impl Into<Cow<'static, str>>) -> ProgressBar {
    let pb = self.attach(ProgressBar::new_spinner());

    pb.enable_steady_tick(Duration::from_millis(100));
    pb.set_style(
      ProgressStyle::default_spinner()
        .template("{spinner:.green} {msg} ({elapsed:.dim})")
        .unwrap()
        .tick_chars(SPIN_CHARS),
    );

    pb.set_message(format!("{}{}", self.indent(), msg.into()));
    pb
  }

  /// A determinate progress bar. `len == 0` yields an indeterminate bar, so
  /// callers that don't know the total up front can still show activity.
  pub fn bar(
    &self,
    len: u64,
    msg: impl Into<Cow<'static, str>>,
    suffix: &str,
  ) -> ProgressBar {
    let pb = if len == 0 {
      self.attach(ProgressBar::no_length())
    } else {
      self.attach(ProgressBar::new(len))
    };

    pb.enable_steady_tick(Duration::from_millis(100));
    pb.set_style(
      ProgressStyle::with_template(&format!(
        "{{spinner:.green}} {{msg}} [{{bar:40.cyan/blue}}] {{pos}}/{{len}} {suffix} ({{elapsed:.dim}})"
      ))
      .unwrap()
      .progress_chars("=> ").tick_chars(SPIN_CHARS),
    );

    pb.set_message(format!("{}{}", self.indent(), msg.into()));
    pb
  }

  /// A bar for one of several concurrent clones. The label is padded to a fixed
  /// width (based on the longest name in the batch) and the bar is a fixed
  /// width, so every row's `[` lands in the same column and no row wraps into
  /// the next.
  pub fn fetch_bar(
    &self,
    name: &str,
    name_w: usize,
    suffix: &str,
  ) -> ProgressBar {
    let width = 10 + name_w;
    let pb = self.attach(ProgressBar::no_length());
    pb.set_style(
      ProgressStyle::with_template(&format!(
        "{{spinner:.green}} {{msg}} [{{bar:38.cyan/blue}}] {{pos}}/{{len}} {suffix} ({{elapsed:.dim}})"
      ))
      .unwrap()
      .progress_chars("=> ")
      .tick_chars(SPIN_CHARS),
    );

    pb.enable_steady_tick(Duration::from_millis(100));
    pb.set_message(format!(
      "{}{:<width$}",
      self.indent(),
      format!("Fetching {name}")
    ));

    pb
  }

  /// Replace a live spinner with a permanent one-line status for `header`.
  pub fn finish(&self, pb: &ProgressBar, status: &StepStatus, header: &str) {
    let line = mark(
      self.style,
      Some(status),
      &format!("{}{header}", self.indent()),
    );

    let line = format!("{line} ({})", elapsed(self.style, pb.elapsed()));

    // In plain mode the bar is hidden, so this line is the step's only trace.
    if self.style.plain {
      eprintln!("{line}");
      return;
    }

    pb.set_style(ProgressStyle::default_spinner().template("{msg}").unwrap());
    pb.finish_with_message(line);
  }

  /// Resolve a transient step: cleared on a terminal, printed in plain mode
  /// where nothing is ever redrawn.
  pub fn done(&self, pb: &ProgressBar, header: &str) {
    if !self.style.plain {
      pb.finish_and_clear();
    } else {
      let line = mark(
        self.style,
        Some(&StepStatus::Success),
        &format!("{}{header}", self.indent()),
      );
      eprintln!("{line} ({})", elapsed(self.style, pb.elapsed()));
    }
  }

  /// Print a persistent, status-prefixed line.
  ///
  /// Suspends the live bars and writes to stderr directly. See the module doc
  /// for why this bypasses [`MultiProgress::println`].
  pub fn println(
    &self,
    status: Option<&StepStatus>,
    msg: impl Into<Cow<'static, str>>,
  ) -> Result<()> {
    let line = mark(self.style, status, &self.tagged(msg.into().into_owned()));
    self.mp.suspend(|| eprintln!("{line}"));
    Ok(())
  }

  /// Like [`Self::exec`] but reports success/failure instead of erroring, so a
  /// caller can fall back (e.g. a raw link that fails -> the compiler driver).
  pub fn try_exec_env<S: AsRef<OsStr>>(
    &self,
    dir: &Path,
    args: &[S],
    env: &[(OsString, OsString)],
  ) -> Result<RunOutcome> {
    self.run(dir, args, env)
  }

  pub fn exec_env<S: AsRef<OsStr>>(
    &self,
    dir: &Path,
    args: &[S],
    env: &[(OsString, OsString)],
  ) -> Result<()> {
    let outcome = self.run(dir, args, env)?;
    if outcome.success(0) {
      return Ok(());
    }

    let joined = Self::joined(args);
    let inner = miette::miette!(
      help = "Check the output above for more information",
      "`{joined}` failed in {} with {}",
      dir.display(),
      outcome.describe()
    );

    Err(inner.wrap_err(format!("Failed to run `{joined}`")))
  }

  /// Run a command under a spinner that resolves to a success/failure line.
  pub fn run_step_env<S: AsRef<OsStr>>(
    &self,
    header: String,
    dir: &Path,
    args: &[S],
    env: &[(OsString, OsString)],
  ) -> Result<()> {
    let pb = self.spinner(header.clone());
    let result = self.exec_env(dir, args, env);
    let status = if result.is_ok() {
      StepStatus::Success
    } else {
      StepStatus::Failure
    };

    self.finish(&pb, &status, &header);
    result
  }

  /// Run a dependency's sequence of build commands under a single spinner. The
  /// commands share one header because a dep build is one logical step even when
  /// it is several invocations (configure then make, etc.).
  pub fn run_dep<S: AsRef<OsStr>>(
    &self,
    header: String,
    commands: &[(&Path, &[S])],
    env: &[(OsString, OsString)],
  ) -> Result<()> {
    let pb = self.spinner(header.clone());
    let result = commands
      .iter()
      .try_for_each(|(dir, args)| self.exec_env(dir, args, env));

    let status = if result.is_ok() {
      StepStatus::Success
    } else {
      StepStatus::Failure
    };

    self.finish(&pb, &status, &header);
    result
  }

  /// Run `op` under a spinner. For work that isn't a subprocess (locking,
  /// network-independent steps) but still wants a progress line.
  pub fn wrap<T>(
    &self,
    header: String,
    op: impl FnOnce() -> Result<T>,
  ) -> Result<T> {
    let pb = self.spinner(header.clone());
    let result = op();

    let status = if result.is_ok() {
      StepStatus::Success
    } else {
      StepStatus::Failure
    };

    self.finish(&pb, &status, &header);
    result
  }

  /// Create a row for one test, named `name` and padded to `width`.
  pub fn test_row(&self, name: &str, width: usize) -> TestRow {
    let row = TestRow {
      indent: self.indent(),
      name: name.to_string(),
      width,
      pb: self.spinner(name.to_string()),
      style: self.style,
    };

    row.state("queued");
    row
  }

  /// A UI whose bars nest under `row`, without the label [`Ui::child`] adds.
  pub fn under(&self, row: &TestRow) -> Ui {
    self.below(&row.pb)
  }

  pub fn child(&self, row: &TestRow) -> Ui {
    let mut ui = self.under(row);
    ui.label = Some(row.name.clone());
    ui
  }
}

impl Drop for Ui {
  /// Restore the cursor hidden by [`Ui::new`].
  fn drop(&mut self) {
    if self.cursor {
      eprint!("\x1b[?25h");
      let _ = std::io::stdout().flush();
    }

    for pb in &*self.bars.lock().unwrap_or_else(|e| e.into_inner()) {
      self.mp.remove(pb);
    }
  }
}

/// Whether the environment asks for plain output regardless of the terminal.
fn plain_env() -> bool {
  std::env::var_os("CI").is_some()
    || std::env::var_os("NO_COLOR").is_some()
    || std::env::var("TERM").is_ok_and(|term| term == "dumb")
}

/// Plain mode: append a bar's current state instead of redrawing it, at most
/// once per [`PLAIN_TICK`]. A bar with a terminal redraws itself, so callers do
/// not need to know which mode they are in; a plain [`Ui`] hands out hidden
/// bars, which is exactly the test for "this bar can only be appended".
pub fn tick(pb: &ProgressBar, style: Style) {
  if !pb.is_hidden() || !plain_tick() {
    return;
  }

  let msg = pb.message();
  let secs = elapsed(style, pb.elapsed());
  match pb.length() {
    Some(len) if len > 0 => {
      eprintln!("{msg} {}/{len} ({secs})", pb.position())
    }
    _ => eprintln!("{msg} ({secs})"),
  }
}

/// A duration for a status line, in the largest whole unit that fits and dimmed
/// when `style` wants colour so it stays secondary.
pub fn elapsed(style: Style, d: Duration) -> String {
  let s = d.as_secs();
  let text = match s {
    s if s >= 86_400 => format!("{}d", s / 86_400),
    s if s >= 3_600 => format!("{}h", s / 3_600),
    s if s >= 60 => format!("{}m", s / 60),
    s => format!("{s}s"),
  };

  if style.color {
    text.dimmed().to_string()
  } else {
    text
  }
}

/// Whether a plain-mode progress line is due, consuming the slot when it is.
fn plain_tick() -> bool {
  static LAST: Mutex<Option<Instant>> = Mutex::new(None);
  let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
  let now = Instant::now();
  if last.is_some_and(|t| now.duration_since(t) < PLAIN_TICK) {
    return false;
  }

  *last = Some(now);
  true
}

pub fn mark(style: Style, status: Option<&StepStatus>, msg: &str) -> String {
  let Some(status) = status else {
    return msg.to_string();
  };

  let glyph = match status {
    StepStatus::Success => "✓",
    StepStatus::Failure => "✗",
    StepStatus::Info => "ℹ",
  };

  if !style.color {
    return format!("{glyph} {msg}");
  }

  match status {
    StepStatus::Success => format!("{} {msg}", glyph.green().bold()),
    StepStatus::Failure => format!("{} {msg}", glyph.red().bold()),
    StepStatus::Info => format!("{} {msg}", glyph.cyan().bold()),
  }
}

#[cfg(test)]
mod tests {
  use super::{ProgressBar, Style, TestRow, Ui};

  const PLAIN: Style = Style {
    color: false,
    plain: true,
  };
  use std::path::Path;

  #[test]
  #[cfg(unix)]
  fn signal_killed_child_is_a_failure() {
    let ui = Ui::new(PLAIN);
    let result =
      ui.exec_env(Path::new("."), &["sh", "-c", "kill -TERM $$"], &[]);
    assert!(result.is_err());
  }

  #[test]
  #[cfg(unix)]
  fn run_capture_reports_exit_code_and_output() {
    let ui = Ui::new(PLAIN);
    let (outcome, output) = ui.run_capture(
      Path::new("."),
      &["sh", "-c", "echo out; echo err >&2"],
      &[],
      None,
    );

    assert_eq!(outcome.code, Some(0));
    assert!(outcome.success(0));
    assert!(output.contains("out") && output.contains("err"));
  }

  #[test]
  #[cfg(unix)]
  fn run_capture_calls_a_signal_a_signal() {
    let ui = Ui::new(PLAIN);
    let (outcome, _) =
      ui.run_capture(Path::new("."), &["sh", "-c", "kill -SEGV $$"], &[], None);

    assert_eq!(outcome.signal, Some(11));
    assert!(!outcome.success(0));
    assert_eq!(outcome.describe(), "killed by signal 11");
  }

  #[test]
  #[cfg(unix)]
  fn run_capture_kills_a_timed_out_child() {
    let ui = Ui::new(PLAIN);
    let (outcome, _) = ui.run_capture(
      Path::new("."),
      &["sh", "-c", "sleep 5"],
      &[],
      Some(std::time::Duration::from_millis(50)),
    );

    assert!(outcome.timed_out);
    assert!(!outcome.success(0));
  }

  #[test]
  fn row_pads_the_name_before_the_state() {
    let row = TestRow {
      indent: "  ".into(),
      name: "unit".into(),
      width: 6,
      pb: ProgressBar::hidden(),
      style: PLAIN,
    };

    row.state("building");
    assert_eq!(row.pb.message(), "  unit   building");
  }

  #[test]
  fn child_nests_under_its_row() {
    let ui = Ui::new(PLAIN);
    let row = ui.test_row("unit", 4);
    let child = ui.child(&row);

    assert_eq!(child.depth, 1);
    assert_eq!(child.label.as_deref(), Some("unit"));
    // The row is appended to the root, not owned by it; the child's steps are
    // owned, so its drop removes exactly them.
    assert!(ui.bars.lock().unwrap().is_empty());

    let pb = child.spinner("Compiling unit.c");
    assert_eq!(pb.message(), "  Compiling unit.c");
    // Headless, `attach` never joins the region, so the child owns no bars.
    assert_eq!(child.style.plain, ui.style.plain);
  }
}
