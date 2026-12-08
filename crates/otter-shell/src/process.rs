//! One-shot process execution and process environment helpers:
//! `Process.Run`, `Process.Shell`, `Process.Env`, `Process.Cwd` and
//! `Process.Which`. Native only.
//!
//! `Process.Run` and `Process.Shell` share one execution engine
//! (`execute`) on the shared runtime (`otter_io::runtime::spawn`): the
//! child's stdin is written while its stdout and stderr are read, all
//! concurrently with waiting for it, so a large input and a large output
//! never deadlock on full pipe buffers. A child that exits (or closes its
//! stdin) before reading all its input is not an error: the broken pipe is
//! ignored.
//!
//! **Working directory.** Resolved through the mesh's `FsAccess` with
//! `crate::common::resolve_cwd` (the same rules as `Shell.Open`) on the
//! runtime's blocking pool, never on the engine thread or an async worker:
//! an explicit `cwd` must resolve under it and be a directory; without
//! `cwd`, a confined access (`FsAccess::within`) runs the child in its root,
//! an access that denies files (`FsAccess::denied`) is an error, and the
//! unrestricted default uses the process's working directory. `FsAccess`
//! only chooses the directory: it does not sandbox what the program touches.
//! A cancelled operation never spawns a child: cancellation is checked
//! before and after the directory is resolved.
//!
//! **Waiting.** The stdin feed and the stdout and stderr readers run
//! together until both output pipes close; only then is the child waited
//! for (reaped). A child that backgrounds a process which keeps its stdout
//! or stderr open keeps the shard waiting until the pipes close, `timeout`
//! passes or the wire is cancelled.
//!
//! **Cancellation and timeouts.** On Unix the child leads a process group
//! of its own. Cancelling the wire, the `timeout` expiring, or the output
//! passing `max-output`, sends `SIGKILL` to the whole group (so a shell's
//! pipeline dies with it), then kills and reaps the child itself; on other
//! platforms only the child is killed. The group is signalled only while
//! the child is unreaped: an unreaped leader (even a zombie) keeps its
//! process group id from being reused, so the signal never reaches an
//! unrelated group. A grandchild that left the group (`setsid`) survives.
//! **Terminal.** On Unix children run in their own process group, so a
//! child that opens `/dev/tty` directly (an interactive `sudo` or `ssh`
//! prompt) stops on `SIGTTIN`; use `Shell.Open` for interactive programs
//! that need a terminal.
//!
//! A spawned child is tracked by a `CleanupGuard` until it is reaped,
//! whatever path ends the operation (a dropped future included), so
//! [`crate::wait_for_cleanup`] waits for its teardown.
//!
//! Deviations from the plan this was written against: there is no
//! `Lifetime::Once` in the core, so every shard here is `Stateless` (like
//! `Http.*` and `FS.*`); stdout and stderr are collected whole in memory,
//! bounded together by `max-output`.

#[cfg(not(any(
  target_os = "ios",
  target_os = "tvos",
  target_os = "visionos",
  target_os = "watchos"
)))]
use std::ffi::OsString;
#[cfg(not(any(
  target_os = "ios",
  target_os = "tvos",
  target_os = "visionos",
  target_os = "watchos"
)))]
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
#[cfg(not(any(
  target_os = "ios",
  target_os = "tvos",
  target_os = "visionos",
  target_os = "watchos"
)))]
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
#[cfg(not(any(
  target_os = "ios",
  target_os = "tvos",
  target_os = "visionos",
  target_os = "watchos"
)))]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use crate::common::{CleanupGuard, duration_from_secs, resolve_cwd};
use crate::host::{
  ProcessDecision, ProcessHost, ProcessHostService, ProcessOutput, ProcessRequest,
};
use crate::sandbox::{
  CompiledSandbox, ProcessSandbox, SANDBOX_PARAM, SandboxPolicy, SandboxSpec,
  compose_optional_sandbox, eval_optional_sandbox, precheck_sandbox, resolve_effective_policy,
};

use otter_core::compose::ComposeCtx;
use otter_core::describe::{
  DefaultValue, Forms, InputDesc, OutputDesc, ParamDecl, Params, Requirement, ShardDesc, Targets,
  TypeName,
};
use otter_core::diagnostic::{Diagnostic, Phase};
use otter_core::fs_access::FsAccess;
use otter_core::instance::{InstanceCtx, LeafCtx};
use otter_core::shard::Flow;
use otter_core::shards::Operand;
use otter_core::shards::async_shard::{AsyncShard, async_type};
use otter_core::shards::leaf::{LeafShard, leaf_type};
use otter_core::signature::{Effects, Lifetime};
use otter_core::{
  Args, Composed, Error, Result, Shape, ShardType, Table, Type, TypeDesc, Var, shard_doc,
};
use otter_io::runtime::{CancellationToken, IoTask, runtime, spawn, spawn_blocking};
#[cfg(not(any(
  target_os = "ios",
  target_os = "tvos",
  target_os = "visionos",
  target_os = "watchos"
)))]
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

const STRING: &[TypeName] = &[TypeName::String];
const BOOL: &[TypeName] = &[TypeName::Bool];
const SEQ: &[TypeName] = &[TypeName::Seq];
const TABLE: &[TypeName] = &[TypeName::Table];
const NUMBER: &[TypeName] = &[TypeName::Int, TypeName::Float];
const INT: &[TypeName] = &[TypeName::Int];
const STDIN: &[TypeName] = &[TypeName::String, TypeName::Bytes, TypeName::None];
const OPERAND: Forms = Forms::LITERAL.or(Forms::VARIABLE);

/// How much of stderr a failure message quotes, in characters.
const STDERR_QUOTE: usize = 1024;

/// The default `max-output`: 16 MiB of stdout and stderr together.
const DEFAULT_MAX_OUTPUT: i64 = 16 * 1024 * 1024;

const fn flag(name: &'static str, help: &'static str) -> ParamDecl {
  ParamDecl::new(
    name,
    help,
    Forms::LITERAL,
    BOOL,
    Requirement::Default(DefaultValue::Bool(false)),
  )
}

// --- the parameters Process.Run and Process.Shell share ---

const CWD_PARAM: ParamDecl = ParamDecl::new(
  "cwd",
  shard_doc!(
    "The child's working directory: a String literal or variable, resolved through the mesh's `FsAccess` (relative paths against its root when it confines). Without it, the child runs in `FsAccess`'s root when it confines, fails when it denies files, and otherwise inherits the process's working directory."
  ),
  OPERAND,
  STRING,
  Requirement::Optional,
);

const ENV_PARAM: ParamDecl = ParamDecl::new(
  "env",
  shard_doc!(
    "Environment variables to set for the child, a table of String values by name (`{LANG: \"C\"}`): a literal (checked at compose) or a table variable (checked at activation). Names must be non-empty and contain neither `=` nor NUL."
  ),
  OPERAND,
  TABLE,
  Requirement::Optional,
);

const CLEAR_ENV_PARAM: ParamDecl = flag(
  "clear-env",
  shard_doc!(
    "Start the child with an empty environment (then `env`), instead of this process's environment plus `env`."
  ),
);

const TIMEOUT_PARAM: ParamDecl = ParamDecl::new(
  "timeout",
  shard_doc!(
    "Seconds the child may run (an Int or Float literal, checked at compose, or variable, checked at activation: finite, positive, not so small it rounds to zero and not too large for a deadline); when they pass, the child (and on Unix its whole process group) is killed and reaped and the shard fails. No limit by default."
  ),
  OPERAND,
  NUMBER,
  Requirement::Optional,
);

const MAX_OUTPUT_PARAM: ParamDecl = ParamDecl::new(
  "max-output",
  shard_doc!(
    "The most bytes of stdout and stderr together that are collected (an Int literal, 16 MiB by default; 0 for no limit, negative is an error). When the output passes it, reading stops, the child (and on Unix its whole process group) is killed and reaped, and the shard fails."
  ),
  Forms::LITERAL,
  INT,
  Requirement::Default(DefaultValue::Int(DEFAULT_MAX_OUTPUT)),
);

const FULL_PARAM: ParamDecl = flag(
  "full",
  shard_doc!(
    "Output `{ok: Bool status: Int stderr: String stdout: String}` (Bytes with `bytes: true`) and treat every exit status as a result, not an error. `status` is the exit code; a child killed by a signal on Unix has the negative signal number `-signal` (`-9` for SIGKILL, `-1` for SIGHUP) and `ok` false; `-1` also stands for a status with neither code nor signal."
  ),
);

const BYTES_PARAM: ParamDecl = flag(
  "bytes",
  shard_doc!(
    "Output stdout (and stderr, with `full`) as Bytes instead of a String (where invalid UTF-8 is replaced by U+FFFD)."
  ),
);

const STREAM_PARAM: ParamDecl = flag(
  "stream",
  shard_doc!(
    "Also log each line of stdout and stderr as it arrives (as `Log` does, without a prefix), and a last line without a newline when the stream ends. The output is collected all the same."
  ),
);

static RUN_PARAMS: &[ParamDecl] = &[
  ParamDecl::new(
    "executable",
    shard_doc!(
      "The program to run: a path, or a name looked up in `PATH`. A String literal or variable. No shell is involved: nothing is expanded or split."
    ),
    OPERAND,
    STRING,
    Requirement::Required,
  ),
  ParamDecl::new(
    "args",
    shard_doc!(
      "The program's arguments, a sequence of Strings: a literal (checked at compose) or a variable (checked at activation)."
    ),
    OPERAND,
    SEQ,
    Requirement::Optional,
  ),
  CWD_PARAM,
  ENV_PARAM,
  CLEAR_ENV_PARAM,
  TIMEOUT_PARAM,
  FULL_PARAM,
  BYTES_PARAM,
  STREAM_PARAM,
  MAX_OUTPUT_PARAM,
  SANDBOX_PARAM,
];

static SHELL_PARAMS: &[ParamDecl] = &[
  ParamDecl::new(
    "command",
    shard_doc!(
      "The command line, given to the shell as it is (pipes, redirections and variables are the shell's): a String literal or variable."
    ),
    OPERAND,
    STRING,
    Requirement::Required,
  ),
  ParamDecl::new(
    "shell",
    shard_doc!(
      "The shell to run instead of the platform's (`/bin/sh -c` on Unix; on Windows `%COMSPEC%`, else `cmd.exe`, with `/S /C`): a String literal or variable. Its flags follow its name: `cmd` gets `/C` (on Windows `/S /C` and the command line passed verbatim in quotes, not re-quoted as an argument), `powershell` and `pwsh` get `-NoProfile -Command`, any other (sh, bash, zsh, fish...) gets `-c`."
    ),
    OPERAND,
    STRING,
    Requirement::Optional,
  ),
  CWD_PARAM,
  ENV_PARAM,
  CLEAR_ENV_PARAM,
  TIMEOUT_PARAM,
  FULL_PARAM,
  BYTES_PARAM,
  STREAM_PARAM,
  MAX_OUTPUT_PARAM,
  SANDBOX_PARAM,
];

const OUTPUT_DOC: &str = shard_doc!(
  "String; Bytes with `bytes: true`; with `full: true`, `{ok: Bool status: Int stderr: String stdout: String}` (stderr and stdout Bytes with `bytes: true`)"
);

pub const RUN_DESC: ShardDesc = ShardDesc {
  name: "Process.Run",
  version: 1,
  summary: shard_doc!(
    "Runs a program with arguments, waits for it, and outputs its stdout (or, with `full`, its exit status, stdout and stderr)."
  ),
  help: shard_doc!(
    "The input is the child's stdin: a String or Bytes is written to it and then closed; none gives it no stdin (`/dev/null`). Without `full`, a non-zero exit status, or a child killed by a signal, fails with the status and the start of stderr (up to 1024 characters). The child gets this process's environment, plus `env` (only `env` with `clear-env`). The shard waits until stdout and stderr close and then for the child: a background process that keeps either pipe open keeps it waiting until the pipes close, `timeout` passes or the wire is cancelled. Cancelling the wire, `timeout` passing, or the output passing `max-output`, kills the child and, on Unix, every process in its process group, and reaps it."
  ),
  params: Params::Declared(RUN_PARAMS),
  input: InputDesc::Types(STDIN),
  output: OutputDesc::Dynamic(OUTPUT_DOC),
  targets: Targets::NativeOnly,
  aliases: &[],
  effects: Effects::IO_WAIT,
  lifetime: Lifetime::Stateless,
};

pub const SHELL_DESC: ShardDesc = ShardDesc {
  name: "Process.Shell",
  version: 1,
  summary: shard_doc!(
    "Runs a command line in a shell, waits for it, and outputs its stdout (or, with `full`, its exit status, stdout and stderr)."
  ),
  help: shard_doc!(
    "Runs `/bin/sh -c command` on Unix and `%COMSPEC% /S /C \"command\"` (default `cmd.exe`) on Windows, the command line passed to cmd verbatim, or the given `shell`. The input is the shell's stdin: a String or Bytes is written to it and then closed; none gives it no stdin. Without `full`, a non-zero exit status, or a shell killed by a signal, fails with the status and the start of stderr (up to 1024 characters). The shard waits until stdout and stderr close and then for the shell: a background command (`cmd &`) that keeps either pipe open keeps it waiting until the pipes close, `timeout` passes or the wire is cancelled. Cancelling the wire, `timeout` passing, or the output passing `max-output`, kills the shell and, on Unix, its whole process group (the commands of a pipeline included), and reaps it. The command line is the shell's to interpret: never build it from untrusted text; use `Process.Run` with `args` instead."
  ),
  params: Params::Declared(SHELL_PARAMS),
  input: InputDesc::Types(STDIN),
  output: OutputDesc::Dynamic(OUTPUT_DOC),
  targets: Targets::NativeOnly,
  aliases: &[],
  effects: Effects::IO_WAIT,
  lifetime: Lifetime::Stateless,
};

fn diagnostic(
  shard: &'static str,
  code: &'static str,
  message: String,
  param: &str,
  args: &Args,
) -> Error {
  Error::Diagnostic(Box::new(
    Diagnostic::new(Phase::Compose, "compose-error", code, message)
      .shard(shard)
      .param(param, Some(args.param_index(param))),
  ))
}

fn invalid(shard: &'static str, message: String, param: &str, args: &Args) -> Error {
  diagnostic(shard, "invalid-argument-value", message, param, args)
}

/// Why `name` cannot name an environment variable, if it cannot.
fn env_name_problem(name: &str) -> Option<String> {
  if name.is_empty() {
    Some("an environment variable name must not be empty".into())
  } else if name.contains('=') || name.contains('\0') {
    Some(format!(
      "invalid environment variable name {name:?}: it must contain neither `=` nor NUL"
    ))
  } else {
    None
  }
}

/// An `env` table as name-value pairs, checked.
fn env_pairs(value: &Var) -> std::result::Result<Vec<(String, String)>, String> {
  let Some(table) = value.as_table() else {
    return Err(format!("env must be a table, got {}", value.type_of()));
  };
  let mut pairs = Vec::with_capacity(table.len());
  for (name, value) in table.iter() {
    if let Some(problem) = env_name_problem(name) {
      return Err(problem);
    }
    let Some(text) = value.as_str() else {
      return Err(format!(
        "env value {name} must be a String, got {}",
        value.type_of()
      ));
    };
    if text.contains('\0') {
      return Err(format!("env value {name} must not contain NUL"));
    }
    pairs.push((name.to_string(), text.to_string()));
  }
  Ok(pairs)
}

/// An `args` sequence as Strings, checked.
fn arg_list(value: &Var) -> std::result::Result<Vec<String>, String> {
  let Some(items) = value.as_seq() else {
    return Err(format!("args must be a sequence, got {}", value.type_of()));
  };
  items
    .iter()
    .enumerate()
    .map(|(i, item)| match item.as_str() {
      Some(text) if text.contains('\0') => Err(format!("argument {i} must not contain NUL")),
      Some(text) => Ok(text.to_string()),
      None => Err(format!(
        "argument {i} must be a String, got {}",
        item.type_of()
      )),
    })
    .collect()
}

/// A timeout value in seconds as a duration, checked.
fn timeout_of(value: &Var) -> std::result::Result<Duration, String> {
  let secs = match value {
    Var::Int(secs) => *secs as f64,
    Var::Float(secs) => *secs,
    other => {
      return Err(format!(
        "timeout must be an Int or a Float, got {}",
        other.type_of()
      ));
    }
  };
  duration_from_secs(secs, false, "timeout").map_err(|e| format!("{e} (got {secs})"))
}

/// What the child's output becomes.
#[derive(Clone, Copy)]
struct Reply {
  bytes: bool,
  /// The shape of the `full` table (`ok`, `status`, `stderr`, `stdout`).
  full: Option<Shape>,
  stream: bool,
}

/// The parameters both shards share, composed.
pub struct Common {
  cwd: Option<Operand>,
  env: Option<Operand>,
  clear_env: bool,
  timeout: Option<Operand>,
  /// The most bytes of stdout and stderr together; 0 for no limit.
  max_output: usize,
  reply: Reply,
  sandbox: Option<CompiledSandbox>,
}

/// Composes the shared parameters; returns them and the output type.
fn compose_common(
  shard: &'static str,
  args: &Args,
  ctx: &mut ComposeCtx<'_>,
) -> Result<(Common, Type)> {
  let cwd = Operand::compose_optional_arg(args, "cwd", shard, ctx)?.map(|(op, _)| op);
  let env = match Operand::compose_optional_arg(args, "env", shard, ctx)? {
    None => None,
    Some((Operand::Const(value), _)) => {
      env_pairs(&value).map_err(|m| invalid(shard, m, "env", args))?;
      Some(Operand::Const(value))
    }
    Some((op, ty)) => {
      // Every value must be able to hold a String; the values themselves
      // are checked at activation.
      let strings = ty.as_table().is_some_and(|t| {
        t.keys
          .iter()
          .map(|(_, ty)| *ty)
          .chain(t.rest)
          .all(|ty| ty.accepts(Type::string()))
      });
      if !strings {
        return Err(diagnostic(
          shard,
          "wrong-variable-type",
          format!("env must be a table of Strings, got {ty}"),
          "env",
          args,
        ));
      }
      Some(op)
    }
  };
  let timeout = match Operand::compose_optional_arg(args, "timeout", shard, ctx)? {
    Some((Operand::Const(value), _)) => {
      timeout_of(&value).map_err(|m| invalid(shard, m, "timeout", args))?;
      Some(Operand::Const(value))
    }
    other => other.map(|(op, _)| op),
  };
  let max_output = args.int("max-output").unwrap_or(DEFAULT_MAX_OUTPUT);
  if max_output < 0 {
    return Err(invalid(
      shard,
      format!("max-output must not be negative (0 for no limit), got {max_output}"),
      "max-output",
      args,
    ));
  }
  let max_output = usize::try_from(max_output).unwrap_or(usize::MAX);
  let clear_env = args.bool("clear-env").expect("decoded clear-env");
  let bytes = args.bool("bytes").expect("decoded bytes");
  let stream = args.bool("stream").expect("decoded stream");
  let body = if bytes { Type::bytes() } else { Type::string() };
  let (output, full) = if args.bool("full").expect("decoded full") {
    let output = Type::fixed_table([
      ("ok", Type::bool()),
      ("status", Type::int()),
      ("stderr", body),
      ("stdout", body),
    ]);
    let shape = output
      .as_table()
      .and_then(|t| t.shape)
      .expect("a fixed table has a shape");
    debug_assert_eq!(
      shape.keys().iter().map(|k| &**k).collect::<Vec<_>>(),
      ["ok", "status", "stderr", "stdout"]
    );
    (output, Some(shape))
  } else {
    (body, None)
  };
  let sandbox = compose_optional_sandbox(args, shard, ctx)?;
  Ok((
    Common {
      cwd,
      env,
      clear_env,
      timeout,
      max_output,
      reply: Reply {
        bytes,
        full,
        stream,
      },
      sandbox,
    },
    output,
  ))
}

/// Everything one execution needs, owned (read on the engine thread).
struct Spec {
  shard: &'static str,
  program: String,
  args: Vec<String>,
  /// A last argument passed verbatim, without the platform's argument
  /// quoting (`cmd.exe`'s `"command"` on Windows; only set there).
  raw_tail: Option<String>,
  cwd: Option<String>,
  env: Vec<(String, String)>,
  clear_env: bool,
  timeout: Option<Duration>,
  max_output: usize,
  reply: Reply,
  stdin: Option<Vec<u8>>,
  access: Arc<FsAccess>,
  root_sandbox: Option<SandboxPolicy>,
  shard_sandbox: Option<SandboxSpec>,
  host: Option<Arc<dyn ProcessHost>>,
}

/// Reads the shared parameters at activation into a [`Spec`].
fn spec(
  shard: &'static str,
  common: &Common,
  ctx: &mut impl LeafCtx,
  input: &Var,
  program: String,
  args: Vec<String>,
) -> Result<Spec> {
  let fail = |message: String| Error::Activation(format!("{shard}: {message}"));
  let stdin = match input {
    Var::None => None,
    Var::String(text) => Some(text.as_bytes().to_vec()),
    Var::Bytes(bytes) => Some(bytes.to_vec()),
    other => {
      return Err(fail(format!(
        "the input must be a String, Bytes or none, got {}",
        other.type_of()
      )));
    }
  };
  let cwd = match &common.cwd {
    None => None,
    Some(op) => match &op.get(ctx) {
      Var::String(cwd) => Some(cwd.to_string()),
      other => {
        return Err(fail(format!(
          "cwd must be a String, got {}",
          other.type_of()
        )));
      }
    },
  };
  let env = match &common.env {
    None => Vec::new(),
    Some(op) => env_pairs(&op.get(ctx)).map_err(fail)?,
  };
  let timeout = match &common.timeout {
    None => None,
    Some(op) => Some(timeout_of(&op.get(ctx)).map_err(fail)?),
  };
  let root_sandbox = ProcessSandbox::of(ctx.services()).and_then(|svc| svc.policy());
  let shard_sandbox = eval_optional_sandbox(common.sandbox.as_ref(), ctx, shard)?;
  precheck_sandbox(root_sandbox.as_ref(), shard_sandbox.as_ref(), shard)?;
  let host = ProcessHostService::of(ctx.services());
  Ok(Spec {
    shard,
    program,
    args,
    raw_tail: None,
    cwd,
    env,
    clear_env: common.clear_env,
    timeout,
    max_output: common.max_output,
    reply: common.reply,
    stdin,
    access: FsAccess::of(ctx.services()),
    root_sandbox,
    shard_sandbox,
    host,
  })
}

fn string_operand(
  shard: &'static str,
  param: &str,
  op: &Operand,
  ctx: &impl LeafCtx,
) -> Result<String> {
  match &op.get(ctx) {
    Var::String(text) if text.contains('\0') => Err(Error::Activation(format!(
      "{shard}: {param} must not contain NUL"
    ))),
    Var::String(text) => Ok(text.to_string()),
    other => Err(Error::Activation(format!(
      "{shard}: {param} must be a String, got {}",
      other.type_of()
    ))),
  }
}

// --- Process.Run ---

pub struct RunCompiled {
  executable: Operand,
  args: Option<Operand>,
  common: Common,
}

/// `Process.Run(executable [args] [cwd] [env] [clear-env] [timeout] [full]
/// [bytes] [stream])`.
pub struct Run;

impl AsyncShard for Run {
  type Compiled = RunCompiled;
  type Op = IoTask;
  const DESC: ShardDesc = RUN_DESC;

  fn compose(args: &Args, ctx: &mut ComposeCtx<'_>) -> Result<Composed<RunCompiled>> {
    let shard = Self::DESC.name;
    let (executable, _) = Operand::compose_arg(args, "executable", shard, ctx)?;
    if let Operand::Const(Var::String(text)) = &executable
      && text.is_empty()
    {
      return Err(invalid(
        shard,
        "executable must not be empty".into(),
        "executable",
        args,
      ));
    }
    let arg_op = match Operand::compose_optional_arg(args, "args", shard, ctx)? {
      None => None,
      Some((Operand::Const(value), _)) => {
        arg_list(&value).map_err(|m| invalid(shard, m, "args", args))?;
        Some(Operand::Const(value))
      }
      Some((op, ty)) => {
        let strings = match ty.desc() {
          TypeDesc::Seq(item) => item.accepts(Type::string()),
          _ => false,
        };
        if !strings {
          return Err(diagnostic(
            shard,
            "wrong-variable-type",
            format!("args must be a sequence of Strings, got {ty}"),
            "args",
            args,
          ));
        }
        Some(op)
      }
    };
    let (common, output) = compose_common(shard, args, ctx)?;
    Ok(Composed {
      compiled: RunCompiled {
        executable,
        args: arg_op,
        common,
      },
      output,
    })
  }

  fn start(c: &RunCompiled, ctx: &mut impl LeafCtx, input: &Var) -> Result<IoTask> {
    let shard = Self::DESC.name;
    let program = string_operand(shard, "executable", &c.executable, ctx)?;
    if program.is_empty() {
      return Err(Error::Activation(format!(
        "{shard}: executable must not be empty"
      )));
    }
    let args = match &c.args {
      None => Vec::new(),
      Some(op) => arg_list(&op.get(ctx)).map_err(|m| Error::Activation(format!("{shard}: {m}")))?,
    };
    let spec = spec(shard, &c.common, ctx, input, program, args)?;
    // Registered before the spawn so there is no window between the
    // operation existing and its guard; it travels into the task.
    let guard = CleanupGuard::enter();
    Ok(spawn(move |cancel| execute(spec, cancel, guard)))
  }
}

// --- Process.Shell ---

pub struct ShellCompiled {
  command: Operand,
  shell: Option<Operand>,
  common: Common,
}

/// `Process.Shell(command [shell] [cwd] [env] [clear-env] [timeout] [full]
/// [bytes] [stream])`.
pub struct Shell;

/// The platform's shell: `/bin/sh` on Unix; on Windows `%COMSPEC%`, else
/// `cmd.exe` (as `Shell.Open` picks it).
fn default_shell() -> String {
  #[cfg(windows)]
  {
    std::env::var_os("COMSPEC")
      .filter(|s| !s.is_empty())
      .map(|s| s.to_string_lossy().into_owned())
      .unwrap_or_else(|| "cmd.exe".to_string())
  }
  #[cfg(not(windows))]
  {
    "/bin/sh".to_string()
  }
}

/// The lowercase name of `shell`: its last path component (either
/// separator), without `.exe`.
fn shell_base(shell: &str) -> String {
  let base = shell.rsplit(['/', '\\']).next().unwrap_or(shell);
  let base = base.to_ascii_lowercase();
  match base.strip_suffix(".exe") {
    Some(stripped) => stripped.to_string(),
    None => base,
  }
}

/// The flags that make `shell` run one command line, by its name: the last
/// path component (either separator), case-insensitive, without `.exe`.
/// (On Windows, `Process.Shell` runs `cmd` as `/S /C "command"` with the
/// command passed verbatim; see `shell_argv`.)
pub fn shell_flags(shell: &str) -> &'static [&'static str] {
  match shell_base(shell).as_str() {
    "cmd" => &["/C"],
    "powershell" | "pwsh" => &["-NoProfile", "-Command"],
    _ => &["-c"],
  }
}

/// The arguments for `shell` to run `command`, and a last argument to pass
/// verbatim. On Windows, `cmd.exe` does not parse its command line the way
/// the MSVC runtime quotes arguments (`\"` is not an escape for it), so
/// quoting the command as an ordinary argument would mangle its quotes and
/// pipes: it gets `/S /C` and then `"command"` as raw text, and `/S` makes
/// cmd strip exactly those outer quotes and run the rest as written.
fn shell_argv(shell: &str, command: String) -> (Vec<String>, Option<String>) {
  if cfg!(windows) && shell_base(shell) == "cmd" {
    return (
      vec!["/S".to_string(), "/C".to_string()],
      Some(format!("\"{command}\"")),
    );
  }
  let mut args: Vec<String> = shell_flags(shell).iter().map(|f| f.to_string()).collect();
  args.push(command);
  (args, None)
}

impl AsyncShard for Shell {
  type Compiled = ShellCompiled;
  type Op = IoTask;
  const DESC: ShardDesc = SHELL_DESC;

  fn compose(args: &Args, ctx: &mut ComposeCtx<'_>) -> Result<Composed<ShellCompiled>> {
    let shard = Self::DESC.name;
    let (command, _) = Operand::compose_arg(args, "command", shard, ctx)?;
    let shell = Operand::compose_optional_arg(args, "shell", shard, ctx)?.map(|(op, _)| op);
    if let Some(Operand::Const(Var::String(text))) = &shell
      && text.is_empty()
    {
      return Err(invalid(
        shard,
        "shell must not be empty".into(),
        "shell",
        args,
      ));
    }
    let (common, output) = compose_common(shard, args, ctx)?;
    Ok(Composed {
      compiled: ShellCompiled {
        command,
        shell,
        common,
      },
      output,
    })
  }

  fn start(c: &ShellCompiled, ctx: &mut impl LeafCtx, input: &Var) -> Result<IoTask> {
    let shard = Self::DESC.name;
    let command = string_operand(shard, "command", &c.command, ctx)?;
    let program = match &c.shell {
      None => default_shell(),
      Some(op) => {
        let shell = string_operand(shard, "shell", op, ctx)?;
        if shell.is_empty() {
          return Err(Error::Activation(format!(
            "{shard}: shell must not be empty"
          )));
        }
        shell
      }
    };
    let (args, raw_tail) = shell_argv(&program, command);
    let mut spec = spec(shard, &c.common, ctx, input, program, args)?;
    spec.raw_tail = raw_tail;
    // Registered before the spawn so there is no window between the
    // operation existing and its guard; it travels into the task.
    let guard = CleanupGuard::enter();
    Ok(spawn(move |cancel| execute(spec, cancel, guard)))
  }
}

// --- the execution engine ---

fn emit(line: &[u8]) {
  let line = line.strip_suffix(b"\r").unwrap_or(line);
  otter_core::log::emit(String::from_utf8_lossy(line).into_owned());
}

fn emit_all_lines(bytes: &[u8]) {
  let mut start = 0usize;
  for (i, &b) in bytes.iter().enumerate() {
    if b == b'\n' {
      emit(&bytes[start..i]);
      start = i + 1;
    }
  }
  if start < bytes.len() {
    emit(&bytes[start..]);
  }
}

/// Why reading or writing the child's pipes stopped early.
#[cfg(not(any(
  target_os = "ios",
  target_os = "tvos",
  target_os = "visionos",
  target_os = "watchos"
)))]
enum Stop {
  Io(std::io::Error),
  /// stdout and stderr together passed `max-output`.
  TooMuch,
}

/// The bytes stdout and stderr may still bring, shared by both readers.
#[cfg(not(any(
  target_os = "ios",
  target_os = "tvos",
  target_os = "visionos",
  target_os = "watchos"
)))]
struct Budget {
  /// 0 for no limit.
  limit: usize,
  used: AtomicUsize,
}

#[cfg(not(any(
  target_os = "ios",
  target_os = "tvos",
  target_os = "visionos",
  target_os = "watchos"
)))]
impl Budget {
  /// Counts `n` more bytes: false once the total passes the limit.
  fn take(&self, n: usize) -> bool {
    let used = self.used.fetch_add(n, Ordering::Relaxed).saturating_add(n);
    self.limit == 0 || used <= self.limit
  }
}

/// Reads a pipe to its end; with `stream`, logs each line as it completes
/// (and a last line without a newline at the end). Stops with
/// [`Stop::TooMuch`] once both pipes together passed `budget`.
#[cfg(not(any(
  target_os = "ios",
  target_os = "tvos",
  target_os = "visionos",
  target_os = "watchos"
)))]
async fn collect<R: AsyncRead + Unpin>(
  pipe: Option<R>,
  stream: bool,
  budget: &Budget,
) -> std::result::Result<Vec<u8>, Stop> {
  let Some(mut pipe) = pipe else {
    return Ok(Vec::new());
  };
  let mut out = Vec::new();
  let mut buf = vec![0u8; 16 * 1024];
  // Where the current line starts, and how far it was searched for `\n`.
  let (mut line, mut searched) = (0usize, 0usize);
  loop {
    let n = pipe.read(&mut buf).await.map_err(Stop::Io)?;
    if n == 0 {
      break;
    }
    if !budget.take(n) {
      return Err(Stop::TooMuch);
    }
    out.extend_from_slice(&buf[..n]);
    if stream {
      while let Some(at) = out[searched..].iter().position(|b| *b == b'\n') {
        let end = searched + at;
        emit(&out[line..end]);
        line = end + 1;
        searched = line;
      }
      searched = out.len();
    }
  }
  if stream && line < out.len() {
    emit(&out[line..]);
  }
  Ok(out)
}

/// Writes all of `data` to the child's stdin and closes it. A child that
/// stopped reading (a broken pipe) is not an error.
#[cfg(not(any(
  target_os = "ios",
  target_os = "tvos",
  target_os = "visionos",
  target_os = "watchos"
)))]
async fn feed(
  pipe: Option<tokio::process::ChildStdin>,
  data: Option<Vec<u8>>,
) -> std::io::Result<()> {
  let (Some(mut pipe), Some(data)) = (pipe, data) else {
    return Ok(());
  };
  let written = async {
    pipe.write_all(&data).await?;
    pipe.shutdown().await
  }
  .await;
  match written {
    Err(e) if e.kind() != ErrorKind::BrokenPipe => Err(e),
    // Dropping the pipe closes it: the child sees the end of its input.
    _ => Ok(()),
  }
}

/// A spawned child until it is reaped. Signals its process group only
/// while it is unreaped (so the group id cannot have been reused), holds a
/// [`CleanupGuard`] until it is reaped, and when dropped unreaped (the
/// future dropped mid-flight, a panic) kills the group and the child and
/// reaps it on the runtime, releasing the guard only then.
#[cfg(not(any(
  target_os = "ios",
  target_os = "tvos",
  target_os = "visionos",
  target_os = "watchos"
)))]
struct Running {
  child: Option<tokio::process::Child>,
  /// The process group id (Unix: the child leads its own group).
  #[cfg_attr(not(unix), allow(dead_code))]
  pid: Option<u32>,
  reaped: bool,
  cleanup: Option<CleanupGuard>,
}

#[cfg(not(any(
  target_os = "ios",
  target_os = "tvos",
  target_os = "visionos",
  target_os = "watchos"
)))]
impl Running {
  fn new(child: tokio::process::Child, cleanup: CleanupGuard) -> Running {
    Running {
      pid: child.id(),
      child: Some(child),
      reaped: false,
      cleanup: Some(cleanup),
    }
  }

  fn child(&mut self) -> &mut tokio::process::Child {
    self.child.as_mut().expect("the child is held until drop")
  }

  /// `SIGKILL` to the child's process group (Unix), only while unreaped.
  fn kill_group(&self) {
    #[cfg(unix)]
    if !self.reaped
      && let Some(pid) = self.pid
      && pid > 0
      && let Ok(pgid) = libc::pid_t::try_from(pid)
    {
      // SAFETY: `kill` takes no pointers and has no memory effects; a
      // negative pid names a process group. The child was spawned with
      // `process_group(0)`, so its group id is its pid, and while the child
      // is unreaped (checked above; even a zombie) that id cannot be reused
      // by another process or group. A group whose members all left fails
      // with ESRCH, which is ignored.
      unsafe {
        libc::kill(-pgid, libc::SIGKILL);
      }
    }
  }

  /// Waits for the child to end and reaps it.
  async fn wait(&mut self) -> std::io::Result<ExitStatus> {
    match self.child().wait().await {
      Ok(status) => {
        self.reaped = true;
        Ok(status)
      }
      Err(e) => {
        // ECHILD: someone else reaped it, so its pgid may be reused.
        #[cfg(unix)]
        if e.raw_os_error() == Some(libc::ECHILD) {
          self.reaped = true;
        }
        Err(e)
      }
    }
  }

  /// Kills the child's process group (Unix) and the child, and reaps it.
  async fn kill_and_reap(&mut self) {
    if self.reaped {
      return;
    }
    self.kill_group();
    let child = self.child();
    // A no-op error once it exited; the wait reaps it.
    let _ = child.start_kill();
    if child.wait().await.is_ok() {
      self.reaped = true;
    }
  }
}

#[cfg(not(any(
  target_os = "ios",
  target_os = "tvos",
  target_os = "visionos",
  target_os = "watchos"
)))]
impl Drop for Running {
  fn drop(&mut self) {
    let cleanup = self.cleanup.take();
    let Some(mut child) = self.child.take() else {
      return;
    };
    if self.reaped {
      return;
    }
    self.kill_group();
    let _ = child.start_kill();
    // Reap it off this thread, keeping the cleanup guard until it is gone.
    // On a runtime that is shutting down the task is dropped at once: the
    // child (already killed, `kill_on_drop`) goes to Tokio's orphan reaper.
    runtime().spawn(async move {
      let _ = child.wait().await;
      drop(cleanup);
    });
  }
}

/// The exit status as a number: on Unix `-signal` for a child killed by a
/// signal, else the code; `-1` when neither is known.
#[cfg(not(any(
  target_os = "ios",
  target_os = "tvos",
  target_os = "visionos",
  target_os = "watchos"
)))]
fn status_code(status: &ExitStatus) -> i64 {
  #[cfg(unix)]
  {
    use std::os::unix::process::ExitStatusExt;
    if let Some(signal) = status.signal() {
      return -i64::from(signal);
    }
  }
  status.code().map_or(-1, i64::from)
}

/// How a failed child ended, for an error message. The signal is checked
/// first, so SIGHUP (`-1` as a status) is not mistaken for "no status".
#[cfg(not(any(
  target_os = "ios",
  target_os = "tvos",
  target_os = "visionos",
  target_os = "watchos"
)))]
fn describe_status(status: &ExitStatus) -> String {
  #[cfg(unix)]
  {
    use std::os::unix::process::ExitStatusExt;
    if let Some(signal) = status.signal() {
      return format!("was killed by signal {signal}");
    }
  }
  match status.code() {
    Some(code) => format!("exited with status {code}"),
    None => "ended without an exit status".to_string(),
  }
}

fn quote(stderr: &[u8]) -> String {
  let text = String::from_utf8_lossy(stderr);
  let text = text.trim_end();
  if text.chars().count() > STDERR_QUOTE {
    format!("{}...", text.chars().take(STDERR_QUOTE).collect::<String>())
  } else {
    text.to_string()
  }
}

fn format_reply(
  reply: Reply,
  ok: bool,
  code: i64,
  stdout: Vec<u8>,
  stderr: Vec<u8>,
  how: impl FnOnce() -> String,
  fail: &dyn Fn(String) -> String,
) -> std::result::Result<Var, String> {
  let body = |data: Vec<u8>| {
    if reply.bytes {
      Var::from_bytes(Arc::from(data))
    } else {
      Var::from_string(Arc::from(String::from_utf8_lossy(&data)))
    }
  };
  if let Some(shape) = reply.full {
    // In the shape's (sorted) key order: ok, status, stderr, stdout.
    return Ok(Var::from_table(Table::with_shape(
      shape,
      [Var::Bool(ok), Var::Int(code), body(stderr), body(stdout)],
    )));
  }
  if ok {
    return Ok(body(stdout));
  }
  let quoted = quote(&stderr);
  Err(if quoted.is_empty() {
    fail(how())
  } else {
    fail(format!("{}: {quoted}", how()))
  })
}

fn finish_handled(
  spec: &Spec,
  output: ProcessOutput,
  fail: &dyn Fn(String) -> String,
) -> std::result::Result<Var, String> {
  if spec.max_output > 0
    && output.stdout.len().saturating_add(output.stderr.len()) > spec.max_output
  {
    return Err(fail(format!(
      "output exceeded max-output limit ({} bytes)",
      spec.max_output
    )));
  }
  if spec.reply.stream {
    emit_all_lines(&output.stdout);
    emit_all_lines(&output.stderr);
  }
  let status = output.status;
  format_reply(
    spec.reply,
    output.ok,
    status,
    output.stdout,
    output.stderr,
    || {
      if status < 0 {
        format!("was killed by signal {}", -status)
      } else {
        format!("exited with status {status}")
      }
    },
    fail,
  )
}

#[cfg(not(any(
  target_os = "ios",
  target_os = "tvos",
  target_os = "visionos",
  target_os = "watchos"
)))]
enum Ended<T> {
  Done(T),
  Cancelled,
  TimedOut,
}

/// Runs one child to its end (or until cancelled, timed out or over
/// `max-output`) on the shared runtime.
async fn execute(
  mut spec: Spec,
  cancel: CancellationToken,
  cleanup: CleanupGuard,
) -> std::result::Result<Var, String> {
  let shard = spec.shard;
  let program = spec.program.clone();
  let fail = |message: String| format!("{shard}: {program}: {message}");
  let cancelled = || fail("cancelled".into());

  // The working directory (and any sandbox paths) touch the filesystem:
  // resolve them on the blocking pool, racing cancellation, and never spawn
  // once cancelled.
  if cancel.is_cancelled() {
    return Err(cancelled());
  }
  let resolving = {
    let access = spec.access.clone();
    let cwd = spec.cwd.take();
    let root_sandbox = spec.root_sandbox.take();
    let shard_sandbox = spec.shard_sandbox.take();
    runtime().spawn_blocking(move || {
      let dir = resolve_cwd(&access, cwd.as_deref())?;
      // Zero-overhead fast path: when neither root nor shard requests a
      // sandbox, skip policy resolution completely.
      let sandbox = if root_sandbox.is_none() && shard_sandbox.is_none() {
        None
      } else {
        resolve_effective_policy(root_sandbox.as_ref(), shard_sandbox.as_ref(), &access, &dir)?
      };
      Ok::<_, String>((dir, sandbox))
    })
  };
  let (mut dir, mut effective_sandbox) = tokio::select! {
    biased;
    _ = cancel.cancelled() => return Err(cancelled()),
    resolved = resolving => resolved
      .map_err(|e| fail(format!("resolving the working directory failed: {e}")))?
      .map_err(&fail)?,
  };
  if cancel.is_cancelled() {
    return Err(cancelled());
  }

  // Optional host execution hook (`ProcessHost` service).
  if let Some(host) = spec.host.take() {
    let request = ProcessRequest {
      shard,
      program: spec.program.clone(),
      args: spec.args.clone(),
      raw_tail: spec.raw_tail.clone(),
      cwd: dir.clone(),
      env: spec.env.clone(),
      clear_env: spec.clear_env,
      stdin: spec.stdin.clone(),
      timeout: spec.timeout,
      max_output: spec.max_output,
      stream: spec.reply.stream,
      sandbox: effective_sandbox.clone(),
    };
    let decision = tokio::select! {
      biased;
      _ = cancel.cancelled() => return Err(cancelled()),
      res = host.prepare_process(&request, cancel.clone()) => res.map_err(&fail)?,
    };
    if cancel.is_cancelled() {
      return Err(cancelled());
    }
    match decision {
      ProcessDecision::Allow => {}
      ProcessDecision::Rewrite {
        program: new_program,
        args: new_args,
        raw_tail: new_raw_tail,
        env: new_env,
        cwd: new_cwd,
        apply_builtin_sandbox,
      } => {
        spec.program = new_program;
        spec.args = new_args;
        spec.raw_tail = new_raw_tail;
        if let Some(env) = new_env {
          spec.env = env;
        }
        if let Some(cwd) = new_cwd {
          dir = cwd;
        }
        if !apply_builtin_sandbox {
          effective_sandbox = None;
        }
      }
      ProcessDecision::Handled(output) => {
        drop(cleanup);
        return finish_handled(&spec, output, &fail);
      }
      ProcessDecision::Deny(reason) => {
        return Err(fail(reason));
      }
    }
  }

  execute_local(spec, dir, effective_sandbox, cancel, cleanup, &program).await
}

#[cfg(any(
  target_os = "ios",
  target_os = "tvos",
  target_os = "visionos",
  target_os = "watchos"
))]
async fn execute_local(
  spec: Spec,
  _dir: PathBuf,
  _sandbox: Option<SandboxPolicy>,
  _cancel: CancellationToken,
  _cleanup: CleanupGuard,
  display_program: &str,
) -> std::result::Result<Var, String> {
  Err(format!(
    "{}: {display_program}: local process spawning is not supported on this platform; register a ProcessHost service",
    spec.shard
  ))
}

#[cfg(not(any(
  target_os = "ios",
  target_os = "tvos",
  target_os = "visionos",
  target_os = "watchos"
)))]
async fn execute_local(
  mut spec: Spec,
  dir: PathBuf,
  effective_sandbox: Option<SandboxPolicy>,
  cancel: CancellationToken,
  cleanup: CleanupGuard,
  display_program: &str,
) -> std::result::Result<Var, String> {
  let shard = spec.shard;
  let fail = |message: String| format!("{shard}: {display_program}: {message}");
  let cancelled = || fail("cancelled".into());

  #[cfg(target_os = "linux")]
  let _landlock_ruleset: Option<std::os::fd::OwnedFd> = match effective_sandbox {
    None => None,
    Some(policy) => {
      let building =
        runtime().spawn_blocking(move || crate::sandbox::linux::build_landlock_ruleset(&policy));
      let ruleset = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(cancelled()),
        res = building => res
          .map_err(|e| fail(format!("preparing Linux Landlock sandbox failed: {e}")))?
          .map_err(&fail)?,
      };
      if cancel.is_cancelled() {
        return Err(cancelled());
      }
      Some(ruleset)
    }
  };

  #[cfg(target_os = "macos")]
  if let Some(policy) = effective_sandbox {
    let (wrapped_prog, wrapped_args) =
      crate::sandbox::wrap_seatbelt(&policy, &spec.program, &spec.args).map_err(&fail)?;
    spec.program = wrapped_prog;
    spec.args = wrapped_args;
    spec.raw_tail = None;
  }

  #[cfg(not(any(target_os = "linux", target_os = "macos")))]
  if effective_sandbox.is_some() {
    return Err(fail(
      "OS process sandboxing is not supported on this platform".into(),
    ));
  }

  let mut cmd = tokio::process::Command::new(&spec.program);
  cmd.args(spec.args.iter().map(OsString::from));
  if let Some(tail) = &spec.raw_tail {
    #[cfg(windows)]
    cmd.raw_arg(tail);
    #[cfg(not(windows))]
    cmd.arg(tail);
  }
  if spec.clear_env {
    cmd.env_clear();
  }
  cmd.envs(spec.env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
  cmd.current_dir(&dir);
  cmd.stdin(if spec.stdin.is_some() {
    Stdio::piped()
  } else {
    Stdio::null()
  });
  cmd.stdout(Stdio::piped());
  cmd.stderr(Stdio::piped());
  // A backstop: whatever path drops the child kills it.
  cmd.kill_on_drop(true);
  #[cfg(unix)]
  cmd.process_group(0);

  #[cfg(target_os = "linux")]
  if let Some(ref ruleset) = _landlock_ruleset {
    use std::os::fd::AsRawFd;
    let raw_fd = ruleset.as_raw_fd();
    // SAFETY: `apply_landlock_pre_exec` performs only async-signal-safe raw
    // syscalls (`prctl(PR_SET_NO_NEW_PRIVS)` + `landlock_restrict_self`).
    // `_landlock_ruleset` stays open across `cmd.spawn()` and is marked
    // `FD_CLOEXEC`, so it closes automatically in the child on `exec`.
    unsafe {
      cmd.pre_exec(move || crate::sandbox::linux::apply_landlock_pre_exec(raw_fd));
    }
  }

  // `cleanup` was entered before the task was spawned and is held until the
  // child is reaped, on every path (early returns drop it).
  let mut child = cmd
    .spawn()
    .map_err(|e| fail(format!("failed to start: {e}")))?;
  #[cfg(target_os = "linux")]
  drop(_landlock_ruleset);

  let stdin = child.stdin.take();
  let stdout = child.stdout.take();
  let stderr = child.stderr.take();
  let mut running = Running::new(child, cleanup);
  let stream = spec.reply.stream;
  let input = spec.stdin.take();
  let budget = Budget {
    limit: spec.max_output,
    used: AtomicUsize::new(0),
  };

  let timeout = spec.timeout;
  let deadline = async move {
    match timeout {
      Some(timeout) => tokio::time::sleep(timeout).await,
      None => std::future::pending().await,
    }
  };
  tokio::pin!(deadline);

  // The pipes first, all at once so neither side waits on a full pipe. The
  // child is not waited for (reaped) here: an unreaped child keeps its
  // process group id, so a timeout or cancellation while a background
  // process holds the pipes open still signals the right group.
  let piped = {
    let io = async {
      let (_, out, err) = tokio::try_join!(
        async { feed(stdin, input).await.map_err(Stop::Io) },
        collect(stdout, stream, &budget),
        collect(stderr, stream, &budget),
      )?;
      Ok::<_, Stop>((out, err))
    };
    tokio::select! {
      result = io => Ended::Done(result),
      _ = cancel.cancelled() => Ended::Cancelled,
      _ = &mut deadline => Ended::TimedOut,
    }
  };
  let piped = match piped {
    Ended::Done(Ok(output)) => Ended::Done(output),
    Ended::Done(Err(Stop::Io(e))) => {
      running.kill_and_reap().await;
      return Err(fail(format!("I/O error: {e}")));
    }
    Ended::Done(Err(Stop::TooMuch)) => {
      running.kill_and_reap().await;
      return Err(fail(format!(
        "output exceeded max-output limit ({} bytes; killed)",
        spec.max_output
      )));
    }
    Ended::Cancelled => Ended::Cancelled,
    Ended::TimedOut => Ended::TimedOut,
  };
  // Then the child, once both pipes closed.
  let ended = match piped {
    Ended::Done((out, err)) => tokio::select! {
      status = running.wait() => Ended::Done((status, out, err)),
      _ = cancel.cancelled() => Ended::Cancelled,
      _ = &mut deadline => Ended::TimedOut,
    },
    Ended::Cancelled => Ended::Cancelled,
    Ended::TimedOut => Ended::TimedOut,
  };
  let (status, stdout, stderr) = match ended {
    Ended::Done((Ok(status), out, err)) => (status, out, err),
    Ended::Done((Err(e), _, _)) => {
      running.kill_and_reap().await;
      return Err(fail(format!("waiting for the child failed: {e}")));
    }
    Ended::Cancelled => {
      running.kill_and_reap().await;
      return Err(cancelled());
    }
    Ended::TimedOut => {
      running.kill_and_reap().await;
      let secs = timeout.unwrap_or_default().as_secs_f64();
      return Err(fail(format!("timed out after {secs} s (killed)")));
    }
  };
  // Reaped: the cleanup guard goes with it.
  drop(running);

  let code = status_code(&status);
  format_reply(
    spec.reply,
    status.success(),
    code,
    stdout,
    stderr,
    || describe_status(&status),
    &fail,
  )
}

// --- Process.Env ---

static ENV_PARAMS: &[ParamDecl] = &[
  ParamDecl::new(
    "name",
    shard_doc!("The variable's name: a String literal or variable, non-empty, without `=` or NUL."),
    OPERAND,
    STRING,
    Requirement::Required,
  ),
  ParamDecl::new(
    "default",
    shard_doc!(
      "What to output when the variable is not set: a String literal or variable. With it the output is always a String."
    ),
    OPERAND,
    STRING,
    Requirement::Optional,
  ),
];

pub const ENV_DESC: ShardDesc = ShardDesc {
  name: "Process.Env",
  version: 1,
  summary: shard_doc!(
    "Outputs the value of one of this process's environment variables, or none (or `default`) when it is not set."
  ),
  help: shard_doc!(
    "Reads the variable at each activation. A value that is not valid UTF-8 is converted lossily (U+FFFD for each invalid sequence), never reported as missing. The input is ignored."
  ),
  params: Params::Declared(ENV_PARAMS),
  input: InputDesc::Ignored,
  output: OutputDesc::Dynamic(shard_doc!("String | None; String when `default` is given")),
  targets: Targets::NativeOnly,
  aliases: &[],
  effects: Effects::IO,
  lifetime: Lifetime::Stateless,
};

pub struct EnvCompiled {
  name: Operand,
  default: Option<Operand>,
}

/// `Process.Env(name [default])`.
pub struct Env;

impl LeafShard for Env {
  type Compiled = EnvCompiled;
  type State = ();
  const DESC: ShardDesc = ENV_DESC;

  fn compose(args: &Args, ctx: &mut ComposeCtx<'_>) -> Result<Composed<EnvCompiled>> {
    let shard = Self::DESC.name;
    let (name, _) = Operand::compose_arg(args, "name", shard, ctx)?;
    if let Operand::Const(Var::String(text)) = &name
      && let Some(problem) = env_name_problem(text)
    {
      return Err(invalid(shard, problem, "name", args));
    }
    let default = Operand::compose_optional_arg(args, "default", shard, ctx)?.map(|(op, _)| op);
    let output = if default.is_some() {
      Type::string()
    } else {
      Type::union([Type::string(), Type::none()])
    };
    Ok(Composed {
      compiled: EnvCompiled { name, default },
      output,
    })
  }

  fn instantiate(_: &EnvCompiled, _: &mut InstanceCtx) -> Result<()> {
    Ok(())
  }

  fn activate(c: &EnvCompiled, _: &mut (), ctx: &mut impl LeafCtx, _: &Var) -> Result<Flow> {
    let shard = Self::DESC.name;
    let name = c.name.get(ctx);
    let Some(name) = name.as_str() else {
      return Err(Error::Activation(format!(
        "{shard}: name must be a String, got {}",
        name.type_of()
      )));
    };
    if let Some(problem) = env_name_problem(name) {
      return Err(Error::Activation(format!("{shard}: {problem}")));
    }
    Ok(Flow::Next(match std::env::var_os(name) {
      Some(value) => Var::from_string(Arc::from(value.to_string_lossy())),
      None => match &c.default {
        Some(default) => match default.get(ctx) {
          value @ Var::String(_) => value,
          other => {
            return Err(Error::Activation(format!(
              "{shard}: default must be a String, got {}",
              other.type_of()
            )));
          }
        },
        None => Var::None,
      },
    }))
  }
}

// --- Process.Cwd ---

pub const CWD_DESC: ShardDesc = ShardDesc {
  name: "Process.Cwd",
  version: 1,
  summary: shard_doc!(
    "Outputs the working directory processes run in: the mesh's `FsAccess` root when it confines, else this process's working directory."
  ),
  help: shard_doc!(
    "Fails when the mesh's `FsAccess` denies files. Paths that are not valid UTF-8 are converted lossily. The input is ignored."
  ),
  params: Params::Declared(&[]),
  input: InputDesc::Ignored,
  output: OutputDesc::Fixed(TypeName::String),
  targets: Targets::NativeOnly,
  aliases: &[],
  effects: Effects::IO,
  lifetime: Lifetime::Stateless,
};

/// `Process.Cwd`.
pub struct Cwd;

impl LeafShard for Cwd {
  type Compiled = ();
  type State = ();
  const DESC: ShardDesc = CWD_DESC;

  fn compose(_: &Args, _: &mut ComposeCtx<'_>) -> Result<Composed<()>> {
    Ok(Composed {
      compiled: (),
      output: Type::string(),
    })
  }

  fn instantiate(_: &(), _: &mut InstanceCtx) -> Result<()> {
    Ok(())
  }

  fn activate(_: &(), _: &mut (), ctx: &mut impl LeafCtx, _: &Var) -> Result<Flow> {
    let shard = Self::DESC.name;
    let access = FsAccess::of(ctx.services());
    // The directory `resolve_cwd` gives a child without `cwd`: a confined
    // access's root (what `resolve(".")` gives under it, known without
    // touching the filesystem), an error when files are denied, else the
    // process's working directory.
    if let Some(root) = access.root() {
      return Ok(Flow::Next(Var::string(&root.to_string_lossy())));
    }
    // Unrestricted or denied: `resolve` answers without touching the
    // filesystem.
    access
      .resolve(Path::new("."), false)
      .map_err(|e| Error::Activation(format!("{shard}: {e}")))?;
    let dir = std::env::current_dir().map_err(|e| Error::Activation(format!("{shard}: {e}")))?;
    Ok(Flow::Next(Var::string(&dir.to_string_lossy())))
  }
}

// --- Process.Which ---

static WHICH_PARAMS: &[ParamDecl] = &[ParamDecl::new(
  "name",
  shard_doc!(
    "The program: a bare name looked up in the host's `PATH`, or a path (with a separator) resolved through the mesh's `FsAccess`. A String literal or variable."
  ),
  OPERAND,
  STRING,
  Requirement::Required,
)];

pub const WHICH_DESC: ShardDesc = ShardDesc {
  name: "Process.Which",
  version: 1,
  summary: shard_doc!(
    "Outputs the path of the executable `Process.Run` would find for a name, or none."
  ),
  help: shard_doc!(
    "A name without a path separator is looked up in each directory of this process's `PATH` in turn, as the OS finds a program for `Process.Run`: absolute `PATH` directories are searched wherever they are, while relative ones (and, on Unix, an empty entry, meaning `.`) resolve against the directory a child would run in (`Process.Cwd`) and are skipped when the mesh's `FsAccess` does not allow them. A path (with `/`, or `\\` on Windows) resolves through `FsAccess` (relative against its root when it confines; `..` cannot leave it) and fails when it does not allow it. On Windows a name without one of the `PATHEXT` extensions is tried with each of them (and not as it is); with one, only as it is. An executable is a regular file (on Unix with an execute bit set). Fails when `FsAccess` denies files; an empty name outputs none. `FsAccess` governs only which paths are looked at: it does not sandbox the programs found. The input is ignored."
  ),
  params: Params::Declared(WHICH_PARAMS),
  input: InputDesc::Ignored,
  output: OutputDesc::Dynamic(shard_doc!("String | None")),
  targets: Targets::NativeOnly,
  aliases: &[],
  effects: Effects::IO_WAIT,
  lifetime: Lifetime::Stateless,
};

/// `Process.Which(name)`.
pub struct Which;

fn is_executable(path: &Path) -> bool {
  let Ok(meta) = std::fs::metadata(path) else {
    return false;
  };
  if !meta.is_file() {
    return false;
  }
  #[cfg(unix)]
  {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o111 != 0
  }
  #[cfg(not(unix))]
  true
}

/// The file names `name` may be found as: the name itself; on Windows,
/// when it has none of the `PATHEXT` extensions, the name with each of
/// them instead (as `where` does; an extensionless file is not runnable).
fn candidates(name: &str) -> Vec<String> {
  if !cfg!(windows) {
    return vec![name.to_string()];
  }
  let exts = std::env::var("PATHEXT")
    .ok()
    .filter(|e| !e.is_empty())
    .unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".into());
  let exts: Vec<&str> = exts.split(';').filter(|e| !e.is_empty()).collect();
  let lower = name.to_ascii_lowercase();
  if exts
    .iter()
    .any(|ext| lower.ends_with(&ext.to_ascii_lowercase()))
  {
    return vec![name.to_string()];
  }
  exts.iter().map(|ext| format!("{name}{ext}")).collect()
}

/// Whether `name` is a path rather than a bare name: it has `/` (or, on
/// Windows, `\`, the platform's separator).
fn has_separator(name: &str) -> bool {
  name.contains('/') || name.contains(std::path::MAIN_SEPARATOR)
}

/// Where `name` is found, under `access` (touches the filesystem: run it on
/// the blocking pool). Fails when `access` denies files, or when a path
/// `name` resolves outside it; a bare name is searched in this process's
/// `PATH` (relative and empty entries against the directory a child would
/// run in, under `access`).
pub fn which(name: &str, access: &FsAccess) -> std::result::Result<Option<PathBuf>, String> {
  access
    .resolve(Path::new("."), false)
    .map_err(|e| e.to_string())?;
  if name.is_empty() {
    return Ok(None);
  }
  if has_separator(name) {
    for candidate in candidates(name) {
      let path = access
        .resolve(Path::new(&candidate), false)
        .map_err(|e| format!("{candidate}: {e}"))?;
      if is_executable(&path) {
        return Ok(Some(path));
      }
    }
    return Ok(None);
  }
  let Some(paths) = std::env::var_os("PATH") else {
    return Ok(None);
  };
  for dir in std::env::split_paths(&paths) {
    let dir = if !dir.as_os_str().is_empty() {
      dir
    } else if cfg!(unix) {
      // POSIX: an empty entry is the current directory.
      PathBuf::from(".")
    } else {
      continue;
    };
    for candidate in candidates(name) {
      let path = dir.join(&candidate);
      let path = if path.is_relative() {
        // Against the child's directory: the root when confined (and
        // skipped when outside it), else this process's.
        match access.resolve(&path, false) {
          Ok(path) if path.is_relative() => match std::env::current_dir() {
            Ok(here) => here.join(path),
            Err(_) => continue,
          },
          Ok(path) => path,
          Err(_) => continue,
        }
      } else {
        path
      };
      if is_executable(&path) {
        return Ok(Some(path));
      }
    }
  }
  Ok(None)
}

impl AsyncShard for Which {
  type Compiled = Operand;
  type Op = IoTask;
  const DESC: ShardDesc = WHICH_DESC;

  fn compose(args: &Args, ctx: &mut ComposeCtx<'_>) -> Result<Composed<Operand>> {
    let (name, _) = Operand::compose_arg(args, "name", Self::DESC.name, ctx)?;
    Ok(Composed {
      compiled: name,
      output: Type::union([Type::string(), Type::none()]),
    })
  }

  fn start(name: &Operand, ctx: &mut impl LeafCtx, _: &Var) -> Result<IoTask> {
    let shard = Self::DESC.name;
    let name = string_operand(shard, "name", name, ctx)?;
    let access = FsAccess::of(ctx.services());
    Ok(spawn_blocking(move |_| {
      Ok(
        match which(&name, &access).map_err(|e| format!("{shard}: {e}"))? {
          Some(path) => Var::string(&path.to_string_lossy()),
          None => Var::None,
        },
      )
    }))
  }
}

pub static RUN: ShardType = async_type::<Run>();
pub static SHELL: ShardType = async_type::<Shell>();
pub static ENV: ShardType = leaf_type::<Env>();
pub static CWD: ShardType = leaf_type::<Cwd>();
pub static WHICH: ShardType = async_type::<Which>();

pub static CATALOG: &[&ShardType] = &[&RUN, &SHELL, &ENV, &CWD, &WHICH, &crate::sandbox::SANDBOX];
